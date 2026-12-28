# No boot protection: the first deploy that adds belay says so without promising it for later, and
# `none` (chosen, or `auto` where the loader offers nothing) commits the new system as the default
# at once and restarts with a plain reboot.
# ruff: noqa: F821

with subtest("the first deploy that adds belay says why the host cannot be protected"):
    machine.start(allow_reboot=True)
    machine.wait_for_unit("multi-user.target")
    machine.fail("test -e /run/current-system/belay.json")
    adopt = candidates["adopt"]
    trial(adopt)
    report = status()
    assert report["boot"]["protection"] == "none", report
    assert len(report["boot"]["warnings"]) == 1, report
    assert "EFI variables" in report["boot"]["warnings"][0], report
    assert report["boot"].get("staged") is None, report
    assert systemd_boot_default() == adopt
    assert profile() == adopt

with subtest("restart reboots plainly into the new default and its boot check passes"):
    printed = restart()
    assert printed["boot"]["protection"] == "none", printed
    assert booted() == adopt
    wait_for_boot_check()

with subtest(
    "auto on a loader without one-time entries is no protection, with the reason"
):
    report = status()
    assert report["boot"]["protection"] == "none", report
    assert report["boot"].get("resolved_from") == "auto", report
    assert any("EFI variables" in w for w in report["boot"]["warnings"]), report

with subtest("none commits the new system as the default at once"):
    plain = candidates["plain"]
    trial(plain)
    assert systemd_boot_default() == plain
    report = status()
    assert report["boot"]["protection"] == "none", report
    assert report["boot"].get("staged") is None, report
    assert report["boot"]["warnings"] == [], report
    # Nobody takes the report that it prints first.
    start_restart(LOST)
    await_reboot()
    assert booted() == plain
    wait_for_boot_check()
