# systemd-boot boot counting: a confirmed kernel change becomes the default with tries left; a
# passing boot check lets systemd bless it, a failing one marks it bad and reboots once into the
# newest entry that is not bad, the old system.
# ruff: noqa: F821


def entry_name(system):
    """The file name of the boot entry that starts `system`, with its counters."""
    for name in sh("ls /boot/loader/entries").split():
        if f"init={system}/init" in sh(f"cat /boot/loader/entries/{name}"):
            return name
    raise AssertionError(f"no entry starts {system}")


with subtest("auto resolves to counting"):
    machine.start(allow_reboot=True)
    report = wait_for_boot_check()
    base = booted()
    assert report["boot"]["protection"] == "counting", report
    assert report["boot"].get("resolved_from") == "auto", report

with subtest("a kernel change becomes the default with tries left"):
    good = candidates["good"]
    trial(good)
    assert profile() == good
    assert systemd_boot_default() == good
    assert entry_name(good).endswith("+3.conf"), entry_name(good)
    report = status()
    assert report["boot"]["protection"] == "counting", report
    assert report["boot"]["staged"] == good and report["boot"]["armed"], report
    assert report["restart"]["needed"], report

with subtest("restart boots it and the passing boot check blesses it"):
    printed = restart()
    assert printed["boot"]["proof"], printed
    assert booted() == good
    wait_for_boot_check()
    machine.wait_for_unit("systemd-bless-boot.service")
    assert re.search(r"-[0-9a-f]+\.conf$", entry_name(good)), entry_name(good)
    assert staged() is None, staged()

with subtest(
    "a failing boot check marks the entry bad and reboots once into the old system"
):
    bad = candidates["bad"]
    trial(bad)
    assert systemd_boot_default() == bad
    start_restart()
    await_reboot()
    assert booted() == bad
    await_reboot()
    assert booted() == good, "the fallback did not boot the old system"
    report = wait_for_boot_check()
    assert re.search(r"\+0-\d+\.conf$", entry_name(bad)), entry_name(bad)
    assert any(bad in warning for warning in report["boot"]["warnings"]), report
    assert report["boot_default"] == good, report
    settled = boot_id()
    time.sleep(10)
    assert boot_id() == settled, "rebooted more than once"

with subtest("a power cut after the confirm tries the new system"):
    crash = candidates["crash"]
    trial(crash)
    machine.crash()
    machine.start(allow_reboot=True)
    assert booted() == crash
    wait_for_boot_check()
    machine.wait_for_unit("systemd-bless-boot.service")
    assert staged() is None
