# How checks and failed units decide a trial. trial-common.py runs first.
# ruff: noqa: F821
import time


def states(report):
    return {check["name"]: check["state"] for check in report["checks"]}


keep_good()


with subtest("checks that are not required do not decide, but `check` reports them"):
    machine.sleep(1)
    before = current()
    trial = start(optional, "--confirm", "remote")
    report = settle(optional, 0, "awaiting-confirm")
    names = [check["name"] for check in report["trial"]["checks"]]
    assert names == ["kiosk", "recheck"], report
    # `failedUnits = "fail"` does not count the crashed service either.
    machine.wait_until_succeeds("systemctl is-failed crash-stand-in.service")
    machine.sleep(5)
    status, report = call(optional, "status")
    assert report["trial"]["phase"] == "awaiting-confirm", report
    status, report = call(optional, "check")
    assert status == 3 and report["result"] == "busy", (status, report)
    assert "checks" not in report, report
    status, report = call(optional, "confirm", "--id", trial["id"])
    assert status == 0, (status, report)
    wait_until_settled()
    status, report = call(optional, "check")
    assert status == 4, (status, report)
    assert states(report) == {
        "crash": "failed",
        "hang": "passed",
        "hang-too": "passed",
        "kiosk": "passed",
        "recheck": "passed",
        "site": "pending",
    }, report
    [site] = [check for check in report["checks"] if check["name"] == "site"]
    assert "503" in site["message"], report
    machine.succeed("touch /run/belay-test/site-ready")
    status, report = call(optional, "check")
    assert states(report)["site"] == "passed", report
    machine.succeed("rm /run/belay-test/site-ready")

with subtest("checks that hang share one timeout, so they hold up a trial only once"):
    machine.succeed("touch /run/belay-test/check-hangs")
    began = time.monotonic()
    status, report = call(optional, "check")
    took = time.monotonic() - began
    machine.succeed("rm /run/belay-test/check-hangs")
    assert states(report)["hang"] == states(report)["hang-too"] == "pending", report
    # `bootCheck.timeout` is 20.
    assert 20 <= took < 35, took
    machine.wait_until_succeeds(
        "systemctl show -P ActiveState belay-check-hang.service | grep -qx inactive"
    )

with subtest("a running check blocks no restart, and a trial waits for it"):
    machine.succeed("touch /run/belay-test/check-hangs")
    machine.succeed(
        f"systemd-run --quiet --unit=planted-check {belay(optional, 'check')}"
    )
    machine.wait_until_succeeds(
        "systemctl show -P ActiveState belay-check-hang.service | grep -qx activating"
    )
    status, output = machine.execute(f"{belay(optional, 'restart')} 2>&1")
    assert status == 3 and "nothing to restart into" in output, (status, output)
    machine.succeed(
        f"systemd-run --quiet --unit=planted-start {belay(before, 'start', '--confirm', 'self')}"
    )
    machine.sleep(4)
    machine.succeed("systemctl is-active planted-check.service planted-start.service")
    timers = "systemctl list-units --plain --no-legend 'belay-rollback-*.timer'"
    assert machine.succeed(timers) == "", "the trial started during the check"
    machine.succeed("rm /run/belay-test/check-hangs")
    wait_for_running(before, timeout=60)
    settle(before, 0, "confirmed")

with subtest("a check that never ends does not hold off trials for good"):
    machine.sleep(1)
    status, report = call(optional, "start", "--confirm", "self", "--wait")
    assert status == 0, (status, report)
    wait_until_settled()
    machine.succeed("touch /run/belay-test/check-hangs")
    status, report = call(optional, "check")
    assert states(report)["hang"] == "pending", report
    [hang] = [check for check in report["checks"] if check["name"] == "hang"]
    assert "still running" in hang["message"], report
    status, report = call(before, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    machine.succeed("rm /run/belay-test/check-hangs")

with subtest(
    "a rechecked unit that never passes stays not settled until the timer reverts"
):
    machine.sleep(1)
    before = current()
    machine.succeed("echo 1000 >/run/recheck-failures")
    start(base, "--confirm", "remote", "--timeout", "60")
    # The running system changes early in an activation that goes on after it.
    machine.wait_until_succeeds(
        # `status` exits 75 while the trial runs, and the driver's shell sets pipefail.
        f'({base}/bin/belay-host status --json || true) | grep -q \'"phase":"checking"\'',
        timeout=60,
    )
    for _ in range(3):
        machine.sleep(2)
        status, report = call(base, "status")
        assert status == 75 and report["trial"]["phase"] == "checking", (status, report)
        recheck = report["trial"]["checks"][1]
        assert (
            recheck["state"] == "pending" and "not ready yet" in recheck["message"]
        ), report
    bring_timer_near(3)
    wait_for_running(before, timeout=30)
    wait_until_settled()
    assert profile() == before, profile()
    assert recheck_state() == "inactive", recheck_state()
    status, report = call(base, "status")
    assert RECHECK not in report["failed_units"], report
    assert report["trial"]["rollback"]["cause"] == "time-limit", report
    assert report["trial"]["message"] == "the checks did not pass in time", report
    machine.succeed("echo 0 >/run/recheck-failures")

with subtest("a rollback ends the check it interrupts and leaves it not failed"):
    machine.sleep(1)
    before = current()
    machine.succeed("touch /run/recheck-hangs")
    start(base, "--confirm", "remote", "--timeout", "60")
    machine.wait_until_succeeds(
        f"systemctl show -P ActiveState {RECHECK} | grep -qx activating", timeout=60
    )
    status, report = call(base, "rollback")
    assert status == 1, (status, report)
    assert report["trial"]["rollback"]["clean"] is True, report
    assert RECHECK not in report["trial"]["rollback"]["failed_units"], report
    assert current() == before, current()
    assert recheck_state() == "inactive", recheck_state()
    machine.succeed("rm /run/recheck-hangs")
    wait_until_settled()

with subtest("a rechecked unit that fails twice and then passes is kept"):
    machine.sleep(1)
    machine.succeed("echo 2 >/run/recheck-failures")
    trial = start(base, "--confirm", "remote")
    report = settle(base, 0, "awaiting-confirm")
    assert "ready, with a warning" in report["trial"]["checks"][1]["message"], report
    status, report = call(base, "confirm", "--id", trial["id"])
    assert status == 0, (status, report)
    assert profile() == base, profile()
    no_pending()

with subtest("a unit that fails while the trial awaits its confirm rolls it back"):
    machine.sleep(1)
    start(good, "--confirm", "remote")
    settle(good, 0, "awaiting-confirm")
    machine.fail("systemd-run --quiet --wait --unit=planted-failure false")
    wait_for_running(base, timeout=60)
    report = settle(good, 1, "rolled-back")
    assert "planted-failure.service" in report["trial"]["message"], report
    assert profile() == base, profile()
    wait_until_settled()

with subtest("a unit failed before the trial is only a warning"):
    machine.sleep(1)
    machine.succeed(f"{good}/bin/switch-to-configuration test")
    machine.fail("systemd-run --quiet --wait --unit=planted-before false")
    status, report = call(good, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["result"] == "unconfirmed", (status, report)
    assert report["trial"]["phase"] == "confirmed", report
    assert profile() == good, profile()
    machine.succeed("systemctl reset-failed planted-before.service")

with subtest("a crash-looping unit never becomes stable and is rolled back"):
    machine.sleep(1)
    start(crashloop, "--confirm", "remote", "--timeout", "60")
    wait_for_running(crashloop, timeout=60)
    machine.wait_until_succeeds(
        f'({belay(crashloop, "status")} || true) | grep -q \'"phase":"checking"\'',
        timeout=60,
    )
    # Twice as long as the checks have to pass (`stableSeconds` is 10).
    bring_timer_near(20)
    settle(crashloop, 1, "rolled-back")
    assert current() == good, current()
    assert profile() == good, profile()
    wait_until_settled()
