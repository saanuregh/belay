# One-time boot protection (systemd-boot and Limine `LoaderEntryOneShot`, GRUB `grub-reboot`):
# a confirmed kernel change is staged, the boot default stays old, and the next boot of any kind
# tries the new system once.
# ruff: noqa: F821
import shlex

base = None

with subtest("auto resolves to the loader's one-time entry"):
    machine.start(allow_reboot=True)
    report = wait_for_boot_check()
    base = booted()
    assert report["boot"]["protection"] == values["protection"], report
    assert report["boot"].get("resolved_from") == "auto", report
    assert report["boot"].get("staged") is None, report

# GRUB reads the kernels from the store here; `boot-space-grub` has a `/boot` of its own.
if values["loader"] != "grub":
    with subtest("a boot partition without room refuses before any change"):
        new = candidates["initrd"]
        before = (running(), profile(), boot_default())
        machine.execute("dd if=/dev/zero of=/boot/belay-test-fill bs=1M; sync")
        machine.succeed("truncate -s -1M /boot/belay-test-fill && sync")
        for goal in ("switch", "boot"):
            code, report = call(new, "start", "--confirm", "self", "--goal", goal)
            refusal = report.get("refusal") or {}
            assert code == 3 and refusal.get("reason") == "boot-space", (code, report)
            assert "MiB" in refusal["output"] and report.get("trial") is None, report
        machine.fail(f"{new}/bin/switch-to-configuration boot")
        after = (running(), profile(), boot_default())
        assert after == before and staged() is None, (after, staged())
        # Only the configuration differs, so its files are there already.
        config = candidates["config"]
        code, report = call(config, "start", "--confirm", "remote", "--goal", "boot")
        assert code == 0 and staged()["system"] == config, (code, report)
        machine.succeed("rm /boot/belay-test-fill && sync")

with subtest("goal boot stages a configuration-only change and owes a restart"):
    config = candidates["config"]
    code, report = call(
        config, "start", "--confirm", "remote", "--goal", "boot", stderr=LOST
    )
    assert code == 0 and report["result"] == "ok", (code, report)
    assert running() == base, "--goal boot activated the new system"
    assert boot_default() == base, (
        "--goal boot made a system that never ran the default"
    )
    assert staged()["system"] == config and staged()["armed"], staged()
    assert armed_entry(), "no one-time entry armed"
    report = status()
    assert report["boot_default"] == base, report
    assert report["restart"]["needed"], report
    assert {"kind": "not-activated"} in report["restart"]["reasons"], report

with subtest("the shim's boot of another system replaces the earlier stage"):
    config_shim = candidates["config-shim"]
    machine.succeed(f"cp {PLAN} /root/plan-before")
    machine.succeed(f"nix-env -p {PROFILE} --set {config_shim}")
    machine.succeed(f"{config_shim}/bin/switch-to-configuration boot")
    assert staged()["system"] == config_shim, staged()
    assert boot_default() == base, (
        "the shim's boot made a system that never ran the default"
    )
    assert armed_entry(), "no one-time entry armed"
    # As an install that was cut short after its record leaves it, or another tool's.
    machine.succeed(f"mv /root/plan-before {PLAN}")
    restart()
    assert booted() == config_shim, "the next boot did not try the latest stage"
    report = wait_for_boot_check()
    assert report["boot"]["proof"] == [], "it reports the plan of an earlier system"
    assert boot_default() == config_shim and staged() is None, staged()
    base = booted()

with subtest(
    "a kernel change is staged: the default stays old and the one-time entry is armed"
):
    good = candidates["good"]
    report = trial(good)
    assert profile() == good
    assert boot_default() == base, "the boot default moved to the new system"
    assert armed_entry(), "no one-time entry armed"
    assert staged()["system"] == good, staged()
    report = status()
    assert report["boot"]["staged"] == good and report["boot"]["armed"], report
    assert report["boot_default"] == base, report
    assert report["restart"]["needed"], report
    assert {"kind": "kernel-params"} in report["restart"]["reasons"], report

with subtest("the boot check judges each boot once"):
    verdict = sh(f"cat {BOOT_CHECK}")
    for planted in (verdict, json.dumps({"state": "failed", "checks": []})):
        machine.succeed(f"echo {shlex.quote(planted)} >{BOOT_CHECK}")
        machine.execute("systemctl restart belay-boot-check.service")
        assert sh(f"cat {BOOT_CHECK}") == planted, (
            "a second boot check changed the verdict"
        )
        assert armed_entry(), "a second boot check cleared the one-time entry"
        assert staged()["armed"], staged()
    machine.succeed(f"echo {shlex.quote(verdict)} >{BOOT_CHECK}")
    machine.succeed("systemctl restart belay-boot-check.service")

with subtest("a tool's switch to the running staged system changes nothing"):
    code, output = machine.execute(f"{good}/bin/switch-to-configuration switch 2>&1")
    assert code == 0, (code, output)
    assert boot_default() == base, "the switch made the untried kernel the default"
    assert armed_entry(), "the switch cleared the one-time entry"
    assert staged()["system"] == good and staged()["armed"], staged()

with subtest("a trial rolled back to a staged system keeps its stage"):
    rolled = candidates["rolled"]

    def roll_back_to_untried(old):
        """A tool's switch that is rolled back to `old`, which never booted."""
        before = staged()
        machine.succeed(f"nix-env -p {PROFILE} --set {rolled}")
        code, report = call(rolled, "start", "--confirm", "remote")
        assert code == 0 and report["trial"]["old"] == old, (code, report)
        code, report = call(rolled, "status", "--wait")
        assert code == 0 and report["trial"]["phase"] == "awaiting-confirm", report
        code, report = call(rolled, "rollback")
        assert code == 1 and report["trial"]["rollback"]["clean"], (code, report)
        assert running() == old and profile() == old, (running(), profile())
        assert boot_default() == base, "the rollback made an untried kernel the default"
        assert armed_entry(), "the rollback cleared the one-time entry"
        assert staged() == before and before["armed"], staged()

    roll_back_to_untried(good)

with subtest("a trial rolled back to a system staged no more leaves the loader alone"):
    other = candidates["shimmed"]
    machine.succeed(f"nix-env -p {PROFILE} --set {other}")
    machine.succeed(f"{other}/bin/switch-to-configuration boot")
    assert staged()["system"] == other and running() == good, staged()
    roll_back_to_untried(good)

with subtest("a default whose generation is gone stays the default"):
    # What `nix-collect-garbage -d` does: the profile keeps only its current generation.
    machine.succeed(f"nix-env -p {PROFILE} --delete-generations old")
    trial(other)
    assert boot_default() == base, "an untried kernel is the default"
    assert armed_entry() and staged()["armed"], staged()
    trial(good)
    assert staged()["system"] == good and boot_default() == base, staged()

with subtest(
    "restart boots the staged system once and its passing boot check commits it"
):
    printed = restart()
    assert printed["boot"]["proof"], printed
    assert booted() == good
    report = wait_for_boot_check()
    assert staged() is None, staged()
    assert boot_default() == good, (
        "the passing boot check did not make the new system the default"
    )
    assert armed_entry() is None
    assert report["boot_default"] == good and not report["restart"]["needed"], report
    assert report["boot"].get("staged") is None, report

with subtest("a failing boot check reboots once into the last confirmed system"):
    # Confirmed since the boot, and nothing a restart would change: the default without having booted.
    confirmed = candidates["good-config"]
    trial(confirmed)
    assert booted() == good and boot_default() == confirmed
    bad = candidates["bad"]
    trial(bad)
    assert boot_default() == confirmed, "staging moved the default to an older system"
    start_restart()
    await_reboot()
    assert booted() == bad
    # The check fails until bootCheck.timeout, then the engine reboots once.
    await_reboot()
    assert booted() == confirmed, "the fallback did not boot the old default"
    report = wait_for_boot_check()
    assert staged() is None, staged()
    assert armed_entry() is None
    assert boot_default() == confirmed
    assert report["boot_default"] == confirmed, report
    assert any(bad in warning for warning in report["boot"]["warnings"]), report
    settled = boot_id()
    time.sleep(5)
    assert boot_id() == settled, "rebooted more than once"

with subtest("a power cut while staged tries the new system once"):
    crash = candidates["crash"]
    trial(crash)
    assert armed_entry()
    machine.crash()
    machine.start(allow_reboot=True)
    assert booted() == crash, "the power cut did not try the staged system"
    wait_for_boot_check()
    assert armed_entry() is None
    assert boot_default() == crash
    assert staged() is None

with subtest("the shim's boot stages a kernel change as a confirm does"):
    shimmed = candidates["shimmed"]
    before = boot_default()
    machine.succeed(f"nix-env -p {PROFILE} --set {shimmed}")
    machine.succeed(f"{shimmed}/bin/switch-to-configuration boot")
    assert staged()["system"] == shimmed, staged()
    assert boot_default() == before, "the shim's boot moved the default"
    assert armed_entry()
    restart()
    assert booted() == shimmed
    wait_for_boot_check()
    assert boot_default() == shimmed and staged() is None

with subtest("a kernel that another tool installed is not protected"):

    def install_without_belay(system):
        """What `nixos-rebuild switch` does without the shim."""
        machine.succeed(f"nix-env -p {PROFILE} --set {system}")
        machine.succeed(f"{system}/bin/switch-to-configuration-direct switch")
        assert running() == system and boot_default() == system

    other = candidates["hang"]
    install_without_belay(other)
    code, report = call(other, "start", "--confirm", "remote")
    assert code == 0 and report["result"] == "unchanged", (code, report)
    assert report["restart"]["needed"], report
    assert report["boot"]["protection"] == "none", report
    assert report["boot"]["resolved_from"] == "auto", report
    [warning] = report["boot"]["warnings"]
    assert "not protected yet" in warning and other in warning, warning
    # Nor is that said of a trial, whose confirm stages the system.
    code, report = call(rolled, "start", "--confirm", "remote")
    assert code == 0, (code, report)
    code, report = call(rolled, "status", "--wait")
    assert report["trial"]["phase"] == "awaiting-confirm", report
    assert report["boot"]["protection"] == values["protection"], report
    code, report = call(rolled, "rollback")
    assert code == 1 and running() == other, (code, report)
    # The kernel that booted needs no protection.
    for system in (candidates["shimmed-config"], shimmed):
        install_without_belay(system)
        report = status()
        assert report["boot"]["protection"] == values["protection"], report
        assert report["boot"]["warnings"] == [], report

with subtest(
    "an arming failure stages without the one-time entry, and restart refuses it"
):
    unarmed = candidates["unarmed"]
    before = boot_default()
    machine.succeed(values["break_arming"])
    trial(unarmed)
    assert boot_default() == before, "a failed arm made the untried kernel the default"
    assert staged()["system"] == unarmed and not staged()["armed"], staged()
    report = status()
    assert report["boot"]["staged"] == unarmed and not report["boot"]["armed"], report
    assert any("arm" in warning for warning in report["boot"]["warnings"]), report
    assert report["boot_default"] == before and report["restart"]["needed"], report
    code, refused = call(running(), "restart")
    assert code == 3, (code, refused)
    machine.succeed(values["mend_arming"])

with subtest("goal boot stages a kernel change without activating it"):
    unarmed = candidates["unarmed"]
    restart()
    assert booted() == unarmed
    wait_for_boot_check()
    goal = candidates["goal"]
    code, report = call(goal, "start", "--confirm", "remote", "--goal", "boot")
    assert code == 0 and report["result"] == "ok", (code, report)
    assert "trial" not in report, report
    assert running() == unarmed, "--goal boot activated the new system"
    assert staged()["system"] == goal, staged()
    assert boot_default() == unarmed, "--goal boot moved the default"
    assert armed_entry(), "no one-time entry armed"
    assert report["boot"]["staged"] == goal and report["boot"]["armed"], report

with subtest(
    "a rollback that fails while a system is staged reboots once into the old system"
):
    before = boot_id()
    machine.succeed("mkdir -p /run/belay-test && touch /run/belay-test/fail-activation")
    code, report = call(candidates["good"], "start", "--confirm", "remote")
    assert code == 0 and report["result"] == "started", (code, report)
    await_reboot()
    assert boot_id() != before
    assert booted() == unarmed, "the rollback's reboot did not start the old system"
    wait_for_boot_check()
    assert armed_entry() is None, "the rollback's reboot left the one-time entry armed"
    settled = boot_id()
    time.sleep(5)
    assert boot_id() == settled, "rebooted more than once"

with subtest(
    "an init interface change exits 100 without activating, and goal boot stages it"
):
    interface = candidates["interface"]
    before = boot_default()
    machine.succeed(f"nix-env -p {PROFILE} --set {interface}")
    code, output = machine.execute(
        f"{interface}/bin/switch-to-configuration switch 2>&1"
    )
    assert code == 100, (code, output)
    assert running() == unarmed, "the switch activated the new init interface"
    assert boot_default() == before, "the switch made the untried system the default"
    assert staged()["system"] == interface and armed_entry(), staged()
    code, report = call(interface, "start", "--confirm", "remote")
    assert code == 100 and report["result"] == "needs-reboot", (code, report)
    assert running() == unarmed
    code, report = call(interface, "start", "--confirm", "remote", "--goal", "boot")
    assert code == 0 and report["boot"]["staged"] == interface, (code, report)
    assert boot_default() == unarmed and armed_entry()
    restart()
    assert booted() == interface
    wait_for_boot_check()
    assert boot_default() == interface and staged() is None
