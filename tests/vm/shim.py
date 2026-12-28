# The NixOS test driver defines `machine`, `subtest` and `values`; switch-common.py runs first.
# ruff: noqa: F821
import json
import re
import shlex

DIRECT = "switch-to-configuration-direct"
STAGED = "/var/lib/belay/staged.json"


def set_profile(system):
    """What colmena, wire, clan and nixos-rebuild do before they run `switch`."""
    machine.succeed(f"nix-env -p {PROFILE} --set {system}")


def stc(system, action, env="", program="switch-to-configuration"):
    """Runs a system's switch-to-configuration; returns its status and output (stdout + stderr)."""
    return machine.execute(f"{env} {system}/bin/{program} {action} 2>&1")


def trials():
    return machine.succeed(
        "find /run/belay -mindepth 1 -maxdepth 1 -type d -printf '%f\\n' | sort"
    ).split()


def state(trial_id):
    return json.loads(machine.succeed(f"cat /run/belay/{trial_id}/state.json"))


def last_trial():
    output = machine.succeed(f"{base}/bin/belay-host status --json")
    return json.loads(output)["trial"]


def specialisation(name):
    return machine.succeed(
        f"readlink -f /run/current-system/specialisation/{name}"
    ).strip()


machine.start()
machine.wait_for_unit("multi-user.target")
machine.wait_for_unit("app-stand-in.service")
# A switch is refused while the boot check runs.
machine.wait_for_unit("belay-boot-check.service")
base = current()
good = specialisation("good")
unhealthy = specialisation("unhealthy")
broken = specialisation("broken")
activation_fails = specialisation("activation-fails")
inhibited = specialisation("inhibited")
init_interface = specialisation("init-interface")
steady = specialisation("steady")
remote = specialisation("remote")
set_profile(base)

with subtest("the module moves the real program to switch-to-configuration-direct"):
    for system in (base, good):
        machine.succeed(f"test -x {system}/bin/{DIRECT}")
        machine.succeed(
            f"grep -q 'belay-host.* shim' {system}/bin/switch-to-configuration"
        )

with subtest(
    "dry-activate, check and boot behave exactly as switch-to-configuration-direct"
):
    for system, action in [
        (good, "dry-activate"),
        (good, "check"),
        (inhibited, "check"),
        (base, "boot"),
        (base, "no-such-action"),
    ]:
        shimmed = stc(system, action)
        direct = stc(system, action, program=DIRECT)
        assert shimmed == direct, (system, action, shimmed, direct)
    assert stc(inhibited, "check")[0] == 1
    assert trials() == [], trials()
    assert current() == base and profile() == base

with subtest("a boot of another system replaces an earlier staged one"):
    planted = {
        "system": steady,
        "target": steady,
        "default": base,
        "previous": base,
        "protection": "oneshot",
        "loader": "other",
        "armed": True,
        "staged_at": 1,
    }
    machine.succeed(f"echo {shlex.quote(json.dumps(planted))} >{STAGED}")
    set_profile(good)
    # Another engine that is about to start a trial or to keep a system holds the lock.
    machine.succeed(
        "systemd-run --quiet --collect --setenv=PATH=/run/current-system/sw/bin "
        "flock /run/belay/lock sleep 5"
    )
    machine.wait_until_fails("flock --nonblock /run/belay/lock true")
    status, output = stc(good, "boot")
    assert status == 0 and "waiting for another belay-host" in output, (status, output)
    machine.fail(f"test -e {STAGED}")
    assert current() == base and profile() == good, (current(), profile())
    set_profile(base)
    status, output = stc(base, "boot")
    assert status == 0 and current() == base, (status, output)
    assert trials() == [], trials()

with subtest(
    "a tool-style switch to a healthy system is kept and becomes the boot default"
):
    set_profile(good)
    status, output = stc(good, "switch")
    assert status == 0, (status, output)
    assert current() == good and profile() == good, (current(), profile())
    # The worker's journal is relayed: the activation's own output reaches the caller.
    assert "activating the configuration" in output, output
    trial = last_trial()
    assert trial["phase"] == "confirmed" and trial["new"] == good, trial
    assert trial["goal"] == "switch" and trial["confirm"] == "self", trial
    no_pending()
    machine.succeed("grep -qx good /etc/belay-variant")

with subtest("a tool-style switch to an unhealthy system is rolled back with exit 4"):
    set_profile(unhealthy)
    status, output = stc(unhealthy, "switch")
    assert status == 4, (status, output)
    assert "belay-test-missing.service" in output, output
    assert current() == good and profile() == good, (current(), profile())
    trial = last_trial()
    assert trial["phase"] == "rolled-back" and trial["rollback"]["clean"], trial
    wait_until_settled()

with subtest(
    "a failed activation that was rolled back returns the activation's own code"
):
    set_profile(activation_fails)
    status, output = stc(activation_fails, "switch")
    assert status == 2, (status, output)
    assert current() == good and profile() == good, (current(), profile())
    wait_until_settled()

with subtest(
    "a test of an unhealthy system is rolled back and never made the boot default"
):
    status, output = stc(unhealthy, "test")
    assert status == 4, (status, output)
    assert current() == good and profile() == good, (current(), profile())
    trial = last_trial()
    assert trial["goal"] == "test" and trial["phase"] == "rolled-back", trial
    wait_until_settled()

with subtest("a healthy test is kept but never made the boot default"):
    status, output = stc(base, "test")
    assert status == 0, (status, output)
    assert current() == base and profile() == good, (current(), profile())
    trial = last_trial()
    assert trial["goal"] == "test" and trial["phase"] == "confirmed", trial
    no_pending()

with subtest("a system that was only tested gets no generation from a rollback to it"):
    status, output = stc(steady, "test")
    assert status == 0 and current() == steady, (status, output)
    set_profile(unhealthy)
    # Its parent has a generation, which would do for it.
    machine.succeed(f"nix-env -p {PROFILE} --delete-generations old")
    status, output = stc(unhealthy, "switch")
    assert status == 4 and current() == steady, (status, output, current())
    assert profile() == unhealthy, "the rollback kept a system that was only tested"
    assert not last_trial()["rollback"]["clean"], last_trial()
    wait_until_settled()
    set_profile(base)
    status, output = stc(base, "switch")
    assert status == 0 and current() == base, (status, output)

with subtest("a specialisation is tried through the parent the profile points at"):
    status, output = stc(f"{base}/specialisation/good", "switch")
    assert status == 0, (status, output)
    assert current() == good and profile() == base, (current(), profile())
    trial = last_trial()
    assert trial["new"] == good and trial["phase"] == "confirmed", trial
    recorded = state(trial["id"])
    assert recorded["specialisation"] == "good" and recorded["parent"] == base, recorded
    status, output = stc(base, "switch")
    assert status == 0 and current() == base, (status, output)

with subtest("an inhibitor change is refused with exit 1, and nothing changes"):
    before = trials()
    status, output = stc(inhibited, "switch")
    assert status == 1, (status, output)
    assert "There are changes to critical components" in output, output
    assert current() == base and profile() == base, (current(), profile())
    assert trials() == before, trials()
    no_pending()

with subtest("NIXOS_NO_CHECK=1 passes through to the trial"):
    set_profile(inhibited)
    status, output = stc(inhibited, "switch", env="NIXOS_NO_CHECK=1")
    assert status == 0, (status, output)
    assert current() == inhibited and profile() == inhibited, (current(), profile())
    assert ["NIXOS_NO_CHECK", "1"] in state(last_trial()["id"])["environment"]
    set_profile(base)
    status, output = stc(base, "switch", env="NIXOS_NO_CHECK=1")
    assert status == 0 and current() == base, (status, output)

with subtest(
    "an init-interface change activates nothing, is kept for the next boot, and exits 100"
):
    before = trials()
    set_profile(init_interface)
    status, output = stc(init_interface, "switch")
    assert status == 100, (status, output)
    assert "next boot" in output, output
    assert current() == base, current()
    assert profile() == init_interface, profile()
    assert trials() == before, trials()
    set_profile(base)
    status, output = stc(base, "boot")
    assert status == 0, (status, output)

with subtest("a caller unit killed mid-trial leaves a trial that still settles"):
    set_profile(steady)
    machine.succeed(
        "systemd-run --quiet --wait --collect --service-type=exec --unit=tool-caller "
        f"{steady}/bin/switch-to-configuration switch >/run/tool-caller.log 2>&1 &"
    )
    machine.wait_until_succeeds(
        # `status` exits 75 while the trial runs, and the driver's shell sets pipefail.
        f'({steady}/bin/belay-host status --json || true) | grep -q \'"phase":"checking"\'',
        timeout=60,
    )
    machine.succeed("systemctl stop tool-caller.service")
    machine.fail("systemctl is-active tool-caller.service")
    status, output = machine.execute(f"{steady}/bin/belay-host status --wait --json")
    assert status == 0 and json.loads(output)["trial"]["phase"] == "confirmed", (
        status,
        output,
    )
    assert current() == steady and profile() == steady, (current(), profile())
    no_pending()

with subtest(
    "clan's order, boot then switch, rolled back restores profile and boot default"
):
    set_profile(broken)
    status, output = stc(broken, "boot")
    assert status == 0, (status, output)
    status, output = stc(broken, "switch")
    assert status == 4, (status, output)
    assert current() == steady and profile() == steady, (current(), profile())
    wait_until_settled()

with subtest(
    "remote confirm: the call returns at awaiting-confirm and rolls back without it"
):
    set_profile(remote)
    status, output = stc(remote, "switch")
    assert status == 0, (status, output)
    assert current() == remote, current()
    assert "ssh -o ControlMaster=no -o ControlPath=none machine sudo " in output, output
    # A second call, of any kind that changes the system, is refused while the trial is pending.
    for action in ("switch", "test", "boot"):
        status, output = stc(good, action)
        assert status == 1 and "pending" in output, (action, status, output)
    assert current() == remote and profile() == remote, (current(), profile())
    bring_timer_near(3)
    wait_for_running(steady, timeout=30)
    wait_until_settled()
    assert profile() == steady, profile()

with subtest("remote confirm: the printed command run over a new connection keeps it"):
    machine.wait_for_unit("sshd.service")
    machine.succeed(
        "mkdir -p -m 700 /root/.ssh",
        "ssh-keygen -q -t rsa -b 4096 -N '' -f /root/.ssh/id_rsa",
        "cat /root/.ssh/id_rsa.pub >>/root/.ssh/authorized_keys",
    )
    set_profile(remote)
    status, output = stc(remote, "switch")
    assert status == 0, (status, output)
    command = re.search(r"^\s*(ssh -o ControlMaster=no .*)$", output, re.MULTILINE)
    assert command, output
    command = command.group(1).replace(
        "ssh ", "ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null ", 1
    )
    status, confirmed = machine.execute(command)
    assert status == 0, (status, confirmed)
    trial = last_trial()
    assert trial["phase"] == "confirmed" and trial["confirm"] == "remote", trial
    assert current() == remote and profile() == remote, (current(), profile())
    no_pending()

with subtest("switch-to-configuration-direct bypasses belay"):
    before = trials()
    status, output = stc(good, "test", program=DIRECT)
    assert status == 0 and current() == good, (status, output)
    assert trials() == before, trials()
    status, output = stc(remote, "test", program=DIRECT)
    assert status == 0 and current() == remote, (status, output)

with subtest("nixos-rebuild switch and test go through the shim"):
    status, output = machine.execute(f"nixos-rebuild switch --store-path {good} 2>&1")
    assert status == 0, (status, output)
    assert current() == good and profile() == good, (current(), profile())
    trial = last_trial()
    assert trial["new"] == good and trial["phase"] == "confirmed", trial
    status, output = machine.execute(
        f"nixos-rebuild test --store-path {unhealthy} 2>&1"
    )
    assert status != 0, (status, output)
    assert current() == good and profile() == good, (current(), profile())
    trial = last_trial()
    assert trial["new"] == unhealthy and trial["phase"] == "rolled-back", trial
    wait_until_settled()

with subtest(
    "a run without systemd's runtime directory goes to switch-to-configuration-direct"
):
    before = trials()
    # Hides /run/systemd/system, as in a chroot or an installer; `test` of the running system
    # then activates it again directly instead of reporting it unchanged.
    status, output = machine.execute(
        "unshare --mount sh -c 'mount -t tmpfs none /run/systemd && "
        f"{good}/bin/switch-to-configuration test' 2>&1"
    )
    assert "activating the configuration" in output, (status, output)
    assert trials() == before, trials()

with subtest(
    "deploy-rs: its wrapped profile is kept without a generation of belay's, "
    "and restored on a rollback"
):
    wrappers = values["deployRs"]

    def deploy_rs(wrapper):
        """What deploy-rs's `activate` does: point the profile at the wrapper, run its script."""
        set_profile(wrapper)
        return machine.execute(
            f"cd {wrapper} && PROFILE={wrapper} {wrapper}/deploy-rs-activate 2>&1"
        )

    def generation():
        link = machine.succeed(f"readlink {PROFILE}").strip()
        return int(link.removeprefix("system-").removesuffix("-link"))

    status, output = deploy_rs(wrappers["good"])
    assert status == 0, (status, output)
    assert current() == good and profile() == wrappers["good"], (current(), profile())
    old_generation = generation()

    status, output = deploy_rs(wrappers["steady"])
    assert status == 0, (status, output)
    assert current() == steady and profile() == wrappers["steady"], (
        current(),
        profile(),
    )
    # deploy-rs's magic rollback steps back one generation, which must be the old wrapper.
    assert generation() == old_generation + 1, (old_generation, generation())
    no_pending()

    status, output = deploy_rs(wrappers["unhealthy"])
    assert status == 4, (status, output)
    assert current() == steady and profile() == wrappers["steady"], (
        current(),
        profile(),
    )
    wait_until_settled()
