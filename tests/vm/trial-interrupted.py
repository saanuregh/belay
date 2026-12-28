# Refused hooks, races, reboots and restarts around a trial. trial-common.py runs first.
# ruff: noqa: F821
keep_good()

with subtest("a beforeTrial hook that fails refuses the trial"):
    machine.sleep(1)
    machine.succeed("touch /run/belay-test/fail-hook")
    status, report = call(base, "start", "--confirm", "self", "--wait")
    assert status == 3 and report["result"] == "refused", (status, report)
    assert report["refusal"]["reason"] == "before-trial-hook", report
    assert "snapshot failed" in report["refusal"]["output"], report
    assert current() == good, current()
    wait_until_settled()
    machine.succeed("rm /run/belay-test/fail-hook")

with subtest("a slow beforeTrial hook does not use up the activation timeout"):
    machine.sleep(1)
    before = current()
    start(slow_hook, "--confirm", "remote")
    settle(slow_hook, 0, "awaiting-confirm")
    status, report = call(slow_hook, "rollback")
    assert status == 1 and current() == before, (status, report)
    assert report["trial"]["rollback"]["cause"] == "request", report
    wait_until_settled()

with subtest("a failure before anything changed is refused, not a host in need"):
    # The lock cannot be opened.
    machine.succeed(
        "test $(stat -c %a /run/belay/lock) = 600",
        "rm /run/belay/lock",
        "mkdir /run/belay/lock",
    )
    status, output = machine.execute(
        f"{belay(base, 'start', '--confirm', 'self')} 2>&1"
    )
    machine.succeed("rmdir /run/belay/lock")
    assert status == 3 and "/run/belay/lock" in output, (status, output)
    no_pending()

with subtest("a confirm that was killed ends every wait and can be finished"):
    machine.sleep(1)
    trial = start(base, "--confirm", "remote")
    settle(base, 0, "awaiting-confirm")
    machine.succeed("touch /run/belay-test/hold-confirm")
    confirm = belay(base, "confirm", "--id", trial["id"])
    machine.succeed(f"systemd-run --quiet --collect --unit=planted-confirm {confirm}")
    hook = f"belay-hook-afterConfirm-note-{trial['id']}.service"
    machine.wait_until_succeeds(
        f"systemctl show -P ActiveState {hook} | grep -qx activating", timeout=60
    )
    status, report = call(base, "status")
    assert status == 75 and report["trial"]["phase"] == "confirming", (status, report)
    machine.succeed(f"systemctl kill --signal=KILL belay-confirm-{trial['id']}.service")
    report = settle(base, 4, "confirmed")
    assert f"confirm --id {trial['id']}" in report["trial"]["message"], report
    # `belay deploy` asks without --wait.
    status, report = call(base, "status")
    assert status == 0 and report["trial"]["confirm_exit"] == 4, (status, report)
    machine.succeed("rm /run/belay-test/hold-confirm")
    wait_until_settled()
    status, report = call(base, "confirm", "--id", trial["id"])
    assert status == 0 and report["trial"]["confirm_exit"] == 0, (status, report)
    assert current() == base and profile() == base, (current(), profile())
    no_pending()


def call_in_time(system, *arguments):
    """`call`, but it fails when the engine waits for ever."""
    status, output = machine.execute(f"timeout 90 {belay(system, *arguments)}")
    assert status != 124, f"{arguments} did not return"
    return status, json.loads(output)


def small_run_belay():
    """A small file system in place of /run/belay, which a test can fill or make read-only."""
    machine.sleep(1)
    machine.succeed("mount -t tmpfs -o size=256k,mode=755 none /run/belay")


def end_small_run_belay():
    no_pending()
    machine.succeed("umount /run/belay", "systemctl reset-failed 'belay-*'")
    assert current() == base and profile() == base, (current(), profile())


with subtest("a refusal that cannot be recorded ends every wait"):
    small_run_belay()
    machine.succeed("touch /run/belay-test/fail-hook /run/belay-test/fill")
    status, report = call_in_time(good, "start", "--confirm", "self", "--wait")
    assert status == 4 and report["trial"]["phase"] == "rolled-back", (status, report)
    assert "without a record" in report["trial"]["message"], report
    status, report = call_in_time(good, "rollback")
    assert status == 4, (status, report)
    machine.succeed("rm /run/belay-test/fail-hook /run/belay-test/fill")
    end_small_run_belay()

with subtest("a rollback makes room for its record"):
    small_run_belay()
    start(good, "--confirm", "remote")
    settle(good, 0, "awaiting-confirm")
    machine.succeed("cat /dev/zero >/run/belay/fill || true")
    status, report = call_in_time(good, "rollback")
    assert status == 1 and report["trial"]["rollback"]["clean"], (status, report)
    end_small_run_belay()

with subtest("a rollback that can write nothing settles the trial"):
    small_run_belay()
    start(good, "--confirm", "remote")
    settle(good, 0, "awaiting-confirm")
    machine.wait_until_succeeds("mount -o remount,ro /run/belay")
    # Nor can it warn about that, which must not come before the rollback.
    machine.execute(f"timeout 90 {belay(good, 'rollback')} 2>/dev/full")
    assert current() == base, current()
    status, report = call_in_time(good, "rollback")
    assert status == 4 and report["trial"]["phase"] == "rolled-back", (status, report)
    assert report["trial"]["rollback"]["clean"] is False, report
    status, report = call_in_time(good, "status", "--wait")
    assert status == 4, (status, report)
    end_small_run_belay()

with subtest("a worker that started though systemd-run failed is rolled back"):
    # The engine of `slow` with a systemd-run that loses the reply once the activation runs.
    systemd_run = machine.succeed("readlink -f $(command -v systemd-run)").strip()
    machine.succeed(
        "mkdir /root/lost",
        f"sed 's|^exec |PATH=/root/lost:$PATH\\n&|' {slow}/bin/belay-host >/root/lost/belay-host",
        f"printf '#!/bin/sh\\n{systemd_run} \"$@\"\\nsleep 8\\nexit 1\\n' >/root/lost/systemd-run",
        "chmod +x /root/lost/*",
    )
    for stderr in ("", " 2>/dev/full"):
        # The second time it cannot say that it rolls back.
        machine.sleep(1)
        status, output = machine.execute(
            f"/root/lost/belay-host start --confirm remote --json{stderr}"
        )
        assert status == 0 and json.loads(output)["result"] == "started", (
            status,
            output,
        )
        report = settle(slow, 1, "rolled-back")
        assert report["trial"]["rollback"]["clean"], report
        # The cause would name the timer, had that done it.
        assert "cause" not in report["trial"]["rollback"], report
        assert current() == base, current()
        wait_until_settled()
    # A worker that certainly did not start leaves nothing to roll back.
    machine.succeed("printf '#!/bin/sh\\nexit 1\\n' >/root/lost/systemd-run")
    status, output = machine.execute("/root/lost/belay-host start --confirm remote")
    assert status == 3, (status, output)
    no_pending()
    machine.succeed('test -z "$(find /run/belay -mindepth 1 -type d)"')

with subtest("a start that died before its rollback was armed ends every wait"):
    # A systemctl that kills the engine when it starts the activation timer.
    systemctl = machine.succeed("readlink -f $(command -v systemctl)").strip()
    machine.succeed(
        "rm /root/lost/systemd-run",
        "printf '#!/bin/sh\\ncase $* in start*activation.timer) kill -9 $PPID; exit 1;; esac\\n"
        f'exec {systemctl} "$@"\\n\' >/root/lost/systemctl',
        "chmod +x /root/lost/systemctl",
    )
    status, output = machine.execute("/root/lost/belay-host start --confirm remote")
    assert status == 137, (status, output)
    # While the lock is held, the trial may still be armed.
    status, output = machine.execute(f"flock /run/belay/lock {belay(base, 'status')}")
    assert status == 75, (status, output)
    status, report = call_in_time(base, "status", "--wait")
    assert status == 4 and report["trial"]["phase"] == "rolled-back", (status, report)
    # The old system still runs, and a rollback can make sure of it.
    status, report = call_in_time(base, "rollback")
    assert status == 1 and report["trial"]["rollback"]["clean"], (status, report)
    assert current() == base, current()
    no_pending()

with subtest("a rollback to a specialisation points the profile back at its parent"):
    machine.succeed(f"{slow_hook}/bin/switch-to-configuration test")
    machine.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {unhealthy}")
    status, report = call(unhealthy, "start", "--confirm", "self", "--wait")
    assert status == 1 and report["trial"]["rollback"]["clean"], (status, report)
    assert current() == slow_hook and profile() == base, (current(), profile())
    wait_until_settled()
    machine.succeed(f"{base}/bin/switch-to-configuration test")

with subtest("an isolate ends the worker, which rolls back at once"):
    machine.sleep(1)
    trial = start(good, "--confirm", "remote", "--timeout", "600")
    settle(good, 0, "awaiting-confirm")
    machine.succeed("systemctl isolate multi-user.target")
    machine.fail(f"systemctl is-active belay-trial-{trial['id']}.service")
    wait_for_running(base, timeout=60)
    wait_until_settled()
    status, report = call(base, "status")
    assert report["trial"]["phase"] == "rolled-back", (status, report)
    assert profile() == base, profile()


def kill_worker(trial):
    machine.succeed(f"systemctl kill --signal=KILL belay-trial-{trial['id']}.service")


def rolled_back_after_death(trial):
    """The rollback ran long before a timer of 600 s, is clean, and says why."""
    wait_for_running(base, timeout=60)
    status, report = call_in_time(base, "status", "--wait")
    assert status == 1 and report["trial"]["id"] == trial["id"], (status, report)
    assert report["trial"]["rollback"]["clean"], report
    assert "the process that ran the trial died" in report["trial"]["message"], report
    assert report["trial"]["rollback"]["cause"] == "worker-died", report
    wait_until_settled()
    assert profile() == base, profile()


with subtest("a worker killed while the trial waits is rolled back at once"):
    machine.sleep(1)
    trial = start(good, "--confirm", "remote", "--timeout", "600")
    settle(good, 0, "awaiting-confirm")
    kill_worker(trial)
    rolled_back_after_death(trial)

with subtest("a worker killed during the activation is rolled back at once"):
    machine.sleep(1)
    trial = start(slow_patient, "--confirm", "remote")
    machine.wait_until_succeeds(
        "systemctl show -P ActiveState slow-start.service | grep -qx activating",
        timeout=60,
    )
    kill_worker(trial)
    rolled_back_after_death(trial)
    machine.fail("systemctl is-active slow-start.service")

with subtest("a rollback that is killed still says that the worker died"):
    machine.sleep(1)
    trial = start(good, "--confirm", "remote", "--timeout", "600")
    settle(good, 0, "awaiting-confirm")
    # Holds the rollback up until it is killed, and keeps it from restarting the machine.
    machine.succeed(
        "systemd-run --quiet --unit=planted-lock --setenv=PATH=/run/current-system/sw/bin "
        "flock /run/nixos/switch-to-configuration.lock sleep 600",
        f"touch /run/belay/{trial['id']}/rebooted",
    )
    machine.wait_until_fails(
        "flock --nonblock /run/nixos/switch-to-configuration.lock true"
    )
    kill_worker(trial)
    rollback = f"belay-rollback-{trial['id']}.service"
    machine.wait_until_succeeds(
        f"journalctl --unit={rollback} --output=cat | grep -q 'Could not acquire lock'"
    )
    machine.succeed(f"systemctl kill --signal=KILL {rollback}")
    status, report = call_in_time(good, "status", "--wait")
    assert status == 4 and not report["trial"]["rollback"]["clean"], (status, report)
    assert report["trial"]["rollback"]["cause"] == "worker-died", report
    machine.succeed("systemctl stop planted-lock.service")
    wait_until_settled()
    machine.succeed(f"{base}/bin/switch-to-configuration test")

with subtest("the next trial is kept"):
    status, report = call(good, "start", "--confirm", "self", "--wait")
    assert status == 0 and current() == good, (status, report)

with subtest("confirm racing a fired timer: exactly one wins"):
    machine.sleep(1)
    trial = start(base, "--confirm", "remote")
    settle(base, 0, "awaiting-confirm")
    confirm = belay(base, "confirm", "--id", trial["id"])
    machine.succeed(
        f"(systemctl start belay-rollback-{trial['id']}.service; true) & "
        f"(set +e; {confirm} >/run/race-confirm.json; echo $? >/run/race-confirm.status) & wait"
    )
    wait_until_settled()
    status, report = call(base, "status")
    confirmed = report["trial"]["decision"] == "confirmed"
    rolled_back = machine.execute(f"test -e /run/belay/{trial['id']}/rollback")[0] == 0
    assert confirmed != rolled_back, report
    confirm_status = int(machine.succeed("cat /run/race-confirm.status"))
    if confirmed:
        assert confirm_status == 0 and current() == base and profile() == base, report
        # The rollback unit found the decision and skipped its run without failing.
        machine.succeed(f"test ! -e /run/belay/{trial['id']}/rollback-started")
        machine.fail(f"systemctl is-failed belay-rollback-{trial['id']}.service")
    else:
        assert confirm_status == 1 and current() == good and profile() == good, report
    machine.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {current()}")

with subtest(
    "a rollback whose activation reports a failed unit is not clean and does not reboot"
):
    machine.sleep(1)
    before = current()
    boot = boot_id()
    machine.succeed("touch /run/belay-test/fail-probe")
    trial = start(probe, "--confirm", "remote")
    settle(probe, 0, "awaiting-confirm")
    status, report = call(probe, "rollback")
    assert status == 4, (status, report)
    assert (
        report["trial"]["rollback"]["clean"] is False
        and report["trial"]["rollback"]["exit"] == 4
    ), report
    assert "rollback-probe.service" in report["trial"]["rollback"]["failed_units"], (
        report
    )
    assert current() == before, current()
    machine.sleep(5)
    assert boot_id() == boot
    machine.succeed("test ! -e /run/belay/" + trial["id"] + "/rebooted")
    machine.succeed("rm /run/belay-test/fail-probe")
    machine.succeed("systemctl restart rollback-probe.service")

with subtest("a rollback that fails reboots once into the old default"):
    machine.sleep(1)
    machine.succeed(f"{base}/bin/switch-to-configuration test")
    machine.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {base}")
    boot = boot_id()
    machine.succeed("touch /run/belay-test/fail-activation")
    start(broken, "--confirm", "self")
    reboot_and_wait()
    assert boot_id() != boot
    assert current() == base, current()
    machine.succeed("test ! -e /run/belay-test/fail-activation")
    no_pending()

with subtest("a restart is noticed, and then the system and its health decide"):
    status, report = call(base, "status")
    before = report["boot_id"]
    machine.succeed("systemd-run --quiet --on-active=3 systemctl reboot")
    reboot_and_wait()
    status, report = call(base, "status")
    assert status == 0 and report["boot_id"] != before, (status, report)
    assert report["running"] == base, report
    machine.succeed("echo 1 >/run/recheck-failures")
    status, report = call(base, "check")
    assert status == 75, (status, report)
    assert recheck_state() == "inactive", recheck_state()
    status, report = call(base, "check")
    assert status == 0, (status, report)

with subtest("a reboot during a trial rolls nothing back and leaves no GC roots"):
    trial = start(good, "--confirm", "remote")
    settle(good, 0, "awaiting-confirm")
    machine.succeed("nix-store --gc --print-roots | grep -q /run/belay/")
    machine.succeed("systemd-run --quiet --on-active=3 systemctl reboot")
    reboot_and_wait()
    assert current() == base, current()
    # The shutdown ends the worker, which must neither start a rollback nor hold up the reboot.
    machine.succeed(f"journalctl -b -1 -u belay-trial-{trial['id']} | grep -q .")
    machine.fail("journalctl -b -1 | grep 'rolling back trial " + trial["id"] + "'")
    machine.fail("nix-store --gc --print-roots | grep -q /run/belay/")
    no_pending()

with subtest("goal boot of a configuration-only change commits it and owes a restart"):
    status, report = call(good, "start", "--confirm", "remote", "--goal", "boot")
    assert status == 0 and report["result"] == "ok", (status, report)
    assert current() == base and profile() == good, (current(), profile())
    assert report["restart"]["needed"] is True, report
    assert {"kind": "not-activated"} in reasons(report), report
    machine.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {base}")
