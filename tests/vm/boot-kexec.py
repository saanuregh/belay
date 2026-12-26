# kexec protection: a confirmed kernel change touches neither the system profile nor /boot; the
# restart kexecs into the new system, whose passing boot check commits it, and a failing one cold
# reboots into the untouched old default.
# ruff: noqa: F821

# systemd refreshes the loader's random seed at every boot.
BOOT_TREE = (
    "find /boot -type f ! -name random-seed -print0 | sort -z | xargs -0 sha256sum"
)

with subtest("kexec is used when chosen"):
    machine.start(allow_reboot=True)
    report = wait_for_boot_check()
    base = booted()
    assert report["boot"]["protection"] == "kexec", report

with subtest("a kernel change touches neither the profile nor /boot"):
    good = candidates["good"]
    tree = sh(BOOT_TREE)
    trial(good)
    assert profile() == base, "the profile moved before the boot check"
    assert sh(BOOT_TREE) == tree, "/boot changed before the boot check"
    assert staged()["system"] == good, staged()
    report = status()
    assert report["boot"]["staged"] == good, report
    assert report["boot_default"] == base, report
    assert report["restart"]["needed"], report

with subtest("restart kexecs into it and the passing boot check commits it"):
    printed = restart()
    assert any("kexec" in line for line in printed["boot"]["proof"]), printed
    assert booted() == good
    wait_for_boot_check()
    assert profile() == good
    assert systemd_boot_default() == good
    assert staged() is None

with subtest("a failing boot check cold reboots into the untouched old default"):
    # Confirmed since the boot, so the default is not the booted system.
    confirmed = candidates["good-config"]
    trial(confirmed)
    assert booted() == good and systemd_boot_default() == confirmed
    bad = candidates["bad"]
    tree = sh(BOOT_TREE)
    trial(bad)
    start_restart()
    await_reboot()
    assert booted() == bad
    assert profile() == confirmed and sh(BOOT_TREE) == tree
    await_reboot()
    assert booted() == confirmed, "the fallback did not boot the old default"
    report = wait_for_boot_check()
    assert profile() == confirmed
    assert systemd_boot_default() == confirmed
    assert any(bad in warning for warning in report["boot"]["warnings"]), report
    assert staged() is None

with subtest(
    "a tool's switch stages with the loader's own default, and restart kexecs"
):
    shimmed = candidates["shimmed"]
    machine.succeed(f"nix-env -p {PROFILE} --set {shimmed}")
    machine.succeed(f"{shimmed}/bin/switch-to-configuration switch")
    assert staged()["system"] == shimmed, staged()
    assert staged()["default"] == systemd_boot_default() == confirmed, staged()
    report = status()
    assert report["boot_default"] == confirmed, report
    printed = restart()
    assert any("kexec" in line for line in printed["boot"]["proof"]), printed
    assert booted() == shimmed
    wait_for_boot_check()
    assert profile() == shimmed and systemd_boot_default() == shimmed
    assert staged() is None
