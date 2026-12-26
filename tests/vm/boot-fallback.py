# systemd-boot with `configurationLimit = 2`: NixOS lists only the newest two generations, and makes the
# newest one the default when the system it should start is not among them.
# ruff: noqa: F821
def menu():
    """The systems that the boot menu lists."""
    return {
        init_system(options)
        for options in sh("grep -h ^options /boot/loader/entries/nixos-*").splitlines()
    }


def gc_roots():
    """What belay keeps from garbage collection for the staged system, by name."""
    roots = sh("nix-store --gc --print-roots")
    link = r'^"?/nix/var/nix/gcroots/(belay-[^" ]+)"? -> (\S+)$'
    return dict(re.findall(link, roots, re.MULTILINE))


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

with subtest(
    "an untried kernel in an older generation gets its entry beside the old system"
):
    confirmed, crash = candidates["config-shim"], candidates["crash"]
    for generation in sh(f"ls -d {PROFILE}-*-link").split():
        if link(generation) == crash:
            number = generation.removeprefix(f"{PROFILE}-").removesuffix("-link")
    machine.succeed(f"nix-env -p {PROFILE} --switch-generation {number}")
    assert profile() == crash, profile()
    trial(crash)
    assert armed_entry() and staged()["armed"], staged()
    assert boot_default() == confirmed and profile() == crash
    assert menu() == {confirmed, crash}, menu()

with subtest("garbage collection keeps the staged system and the one to fall back to"):
    assert gc_roots() == {"belay-staged": crash, "belay-default": confirmed}, gc_roots()

with subtest("a failed boot trial falls back to the system confirmed since the boot"):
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
    assert staged() is None and gc_roots() == {}, gc_roots()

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

with subtest("an installer that makes another system the default ends with exit 4"):
    misled = candidates["misled"]
    code, report = call(misled, "start", "--confirm", "self", "--wait")
    assert code == 4 and "by default, not" in report["trial"]["message"], (code, report)
    assert boot_default() != misled, boot_default()
    code, output = machine.execute(f"{running()}/bin/belay-host restart 2>&1")
    assert code != 0 and "deploy it again" in output, (code, output)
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
    for collected in (False, True):
        # Two newer generations push the old system off the menu that its own installer writes.
        for name in ("crash", "rejected"):
            machine.succeed(f"nix-env -p {PROFILE} --set {candidates[name]}")
        if collected:
            # As `nix-collect-garbage -d` does: no generation holds the old system any more.
            machine.succeed(f"nix-env -p {PROFILE} --delete-generations old")
        code, output = machine.execute(
            f"{rejected}/bin/switch-to-configuration switch 2>&1"
        )
        assert code == 4 and "rolled back to" in output, (code, output)
        assert running() == old and profile() == old, (collected, running(), profile())
        assert boot_default() == old, "a rejected system is the boot default"
        assert status()["trial"]["rollback"]["clean"], status()

with subtest("boot counting always has a tested system to go back to"):
    counted, counted_too = candidates["counted"], candidates["counted-too"]
    tested = booted()
    for new in (counted, counted_too):
        report = trial(new)
        assert report["boot"]["protection"] == "counting", report
        assert boot_default() == new and staged()["armed"], staged()
    assert menu() == {tested, counted_too}, menu()
    assert gc_roots() == {"belay-staged": counted_too, "belay-default": tested}
