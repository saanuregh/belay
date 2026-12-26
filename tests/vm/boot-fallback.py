# systemd-boot with `configurationLimit = 2`: NixOS lists only the newest two generations, and makes the
# newest one the default when the system it should start is not among them.
# ruff: noqa: F821
with subtest("systems with the booted kernel are kept as the boot default at once"):
    machine.start(allow_reboot=True)
    wait_for_boot_check()
    base = booted()
    for name in ("config", "config-shim"):
        trial(candidates[name])
    assert booted() == base and boot_default() == candidates["config-shim"]

with subtest("an older generation that a tool goes back to becomes the boot default"):
    # An untested system is the newest generation, and the menu has no room for the oldest one.
    machine.succeed(
        f"nix-env -p {PROFILE} --set {candidates['crash']}",
        f"nix-env -p {PROFILE} --switch-generation 1",
    )
    assert profile() == base, profile()
    trial(base)
    assert boot_default() == base, boot_default()
    trial(candidates["config-shim"])

with subtest("a failed boot trial falls back to the system confirmed since the boot"):
    confirmed = candidates["config-shim"]
    assert booted() == base and boot_default() == confirmed
    bad = candidates["bad"]
    report = trial(bad)
    assert boot_default() == confirmed, boot_default()
    assert armed_entry() and staged()["armed"], staged()
    start_restart()
    await_reboot()
    assert booted() == bad
    await_reboot()
    assert booted() == confirmed
    wait_for_boot_check()

with subtest("an untested default is replaced by the booted system, listed or not"):
    # Two kernel changes made the default without belay, which push the booted system off the menu.
    for name in ("crash", "shimmed"):
        machine.succeed(f"nix-env -p {PROFILE} --set {candidates[name]}")
        machine.succeed(f"{candidates[name]}/bin/switch-to-configuration-direct boot")
    assert boot_default() == candidates["shimmed"]
    good = candidates["good"]
    trial(good)
    assert boot_default() == confirmed, "an untested system is the boot default"
    assert armed_entry() and staged()["armed"], staged()
    restart()
    assert booted() == good
    wait_for_boot_check()
    assert boot_default() == good and profile() == good and staged() is None

with subtest("a default that cannot be made a tested system ends with exit 4"):
    crash, shimmed = candidates["crash"], candidates["shimmed"]
    machine.succeed(f"nix-env -p {PROFILE} --set {crash}")
    machine.succeed(f"{crash}/bin/switch-to-configuration-direct boot")
    machine.succeed("mount -o remount,ro /boot")
    code, report = call(shimmed, "start", "--confirm", "self", "--wait")
    assert code == 4 and "do not restart" in report["trial"]["message"], (code, report)
    assert status()["boot_default"] == crash, status()
    before = boot_id()
    code, output = machine.execute(f"{running()}/bin/belay-host restart 2>&1")
    assert code != 0 and "deploy it again" in output, (code, output)
    assert boot_id() == before
    machine.succeed("mount -o remount,rw /boot")
    trial(shimmed)
    assert boot_default() == good and armed_entry() and staged()["armed"], staged()

with subtest("a check that hangs does not outlive the boot check's timeout"):
    hang = candidates["hang"]
    trial(hang)
    start_restart()
    await_reboot()
    assert booted() == hang
    await_reboot()
    assert booted() == good
    report = wait_for_boot_check()
    assert any(hang in warning for warning in report["boot"]["warnings"]), report

with subtest("a tool's switch that is rolled back leaves the old system in the menu"):
    old, rejected = running(), candidates["rejected"]
    assert boot_default() == old, boot_default()
    # Two newer generations push the old system off the menu that its own installer writes.
    for name in ("crash", "rejected"):
        machine.succeed(f"nix-env -p {PROFILE} --set {candidates[name]}")
    code, output = machine.execute(
        f"{rejected}/bin/switch-to-configuration switch 2>&1"
    )
    assert code == 4 and "rolled back to" in output, (code, output)
    assert running() == old and profile() == old, (running(), profile())
    assert boot_default() == old, "a rejected system is the boot default"
    assert status()["trial"]["rollback"]["clean"], status()
