# The NixOS test driver defines `machine`, `subtest` and `values`; switch-common.py runs first.
# ruff: noqa: F821
import json
import shlex

UNIT = "kiosk-stand-in.service"
RECHECK = "recheck-stand-in.service"


def belay(system, *arguments):
    return f"{system}/bin/belay-host {' '.join(arguments)} --json"


def call(system, *arguments, user=None):
    """Runs belay-host and returns its exit status and JSON report."""
    command = belay(system, *arguments)
    if user is not None:
        command = f"su -s /bin/sh {user} -c {shlex.quote(command)}"
    status, output = machine.execute(command)
    try:
        return status, json.loads(output)
    except ValueError:
        raise AssertionError(f"{command} exited {status} without a report: {output!r}")


def start(system, *arguments):
    """Starts a trial, checks that it names the system it replaces, and returns the trial."""
    before = current()
    status, report = call(system, "start", *arguments)
    assert status == 0 and report["result"] in ("started", "unconfirmed"), (
        status,
        report,
    )
    trial = report["trial"]
    assert trial["old"] == before or report["result"] == "unconfirmed", report
    assert trial["new"] == system, report
    return trial


def settle(system, expected_status, phase):
    """Waits for the trial with `status --wait` and checks how it ended."""
    status, report = call(system, "status", "--wait")
    assert status == expected_status and report["trial"]["phase"] == phase, (
        status,
        report,
    )
    return report


def boot_id():
    return machine.succeed("cat /proc/sys/kernel/random/boot_id").strip()


def recheck_state():
    return machine.succeed(f"systemctl show -P ActiveState {RECHECK}").strip()


def reasons(report):
    return report["restart"]["reasons"]


def reboot_and_wait():
    machine.wait_for_console_text("reboot: Restarting system")
    machine.connected = False
    machine.wait_for_unit("multi-user.target")
    # A trial is refused while the boot check runs.
    machine.wait_for_unit("belay-boot-check.service")


machine.start(allow_reboot=True)
machine.wait_for_unit("multi-user.target")
machine.wait_for_unit(UNIT)
machine.wait_for_unit("belay-boot-check.service")
base = current()


def specialisation(name):
    return machine.succeed(
        f"readlink -f /run/current-system/specialisation/{name}"
    ).strip()


good = specialisation("good")
broken = specialisation("broken")
slow = specialisation("slow")
params = specialisation("kernel-params")
held_back = specialisation("held-back")
new_held_back = specialisation("new-held-back")
initrd_changed = specialisation("initrd")
modules_changed = specialisation("kernel-modules")
warn = specialisation("warn")
unhealthy = specialisation("unhealthy")
crashloop = specialisation("crashloop")
probe = specialisation("probe")
optional = specialisation("optional")
machine.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {base}")

with subtest("an unchanged system is reported, and nothing is armed"):
    status, report = call(base, "start", "--confirm", "remote")
    assert status == 0 and report["result"] == "unchanged", (status, report)
    assert "trial" not in report, report
    no_pending()

with subtest("a healthy trial is kept and becomes the boot default"):
    trial = start(good, "--confirm", "remote")
    machine.succeed(
        f"systemctl is-active belay-rollback-{trial['id']}-activation.timer"
    )
    # The boot default stays old until the trial is confirmed.
    assert profile() == base, profile()
    report = settle(good, 0, "awaiting-confirm")
    assert current() == good, current()
    assert profile() == base, profile()
    assert report["trial"]["stable_for"] >= 4, report
    assert all(check["state"] == "passed" for check in report["trial"]["checks"]), (
        report
    )
    machine.succeed("grep -qx ran /run/belay-test/before-trial")
    status, report = call(good, "confirm", "--id", trial["id"])
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert report["trial"]["decision"] == "confirmed", report
    # Same kernel, parameters and device tree as the booted system.
    assert report["restart"]["needed"] is False, report
    assert profile() == good, profile()
    no_pending()
    machine.succeed("grep -qx good /etc/panel-variant")
    machine.succeed("grep -qx confirmed /run/belay-test/after-confirm")

with subtest("a second start is refused while a trial is pending"):
    machine.sleep(1)
    trial = start(base, "--confirm", "remote")
    status, report = call(broken, "start", "--confirm", "remote")
    assert status == 3 and report["result"] == "busy", (status, report)
    assert report["refusal"]["reason"] == "busy", report
    settle(base, 0, "awaiting-confirm")
    # The same system again is not "unchanged" while its trial is unconfirmed.
    status, report = call(base, "start", "--confirm", "remote")
    assert status == 3 and report["result"] == "busy", (status, report)

with subtest("confirm refuses once the rollback has run"):
    machine.succeed(f"systemctl start belay-rollback-{trial['id']}.service")
    assert current() == good, current()
    status, report = call(base, "confirm", "--id", trial["id"])
    assert status == 1 and "rollback already ran" in report["trial"]["message"], (
        status,
        report,
    )
    assert report["trial"]["rollback"]["clean"] is True, report
    assert profile() == good, profile()
    machine.succeed("grep -qx rolled-back /run/belay-test/after-rollback")
    wait_until_settled()

with subtest("an unhealthy trial is rolled back"):
    machine.sleep(1)
    trial = start(broken, "--confirm", "remote")
    report = settle(broken, 1, "rolled-back")
    assert "always-fails" in report["trial"]["message"], report
    assert report["trial"]["rollback"] == {
        "clean": True,
        "exit": 0,
        "failed_units": [],
    }, report
    # A rollback request afterwards changes nothing.
    status, report = call(broken, "rollback")
    assert status == 1 and report["trial"]["rollback"]["clean"] is True, (
        status,
        report,
    )
    assert current() == good, current()
    assert profile() == good, profile()
    wait_until_settled()
    machine.succeed("grep -qx good /etc/panel-variant")

with subtest("a failed earlier trial does not fail the next one"):
    machine.sleep(1)
    status, report = call(base, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["result"] == "started", (status, report)
    assert report["trial"]["phase"] == "confirmed", report
    assert profile() == base, profile()
    no_pending()

with subtest("a trial nobody confirms reverts when its timer fires"):
    machine.sleep(1)
    start(good, "--confirm", "remote", "--timeout", "60")
    wait_for_running(good, timeout=60)
    wait_for_running(base)
    wait_until_settled()
    assert profile() == base, profile()
    status, report = call(base, "status")
    assert status == 0 and report["trial"]["phase"] == "rolled-back", (status, report)
    assert report["trial"]["decision"] == "rolling-back", report
    assert report["trial"]["rollback"]["clean"] is True, report

with subtest("a start after a timer rollback arms normally"):
    machine.sleep(1)
    status, report = call(good, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert profile() == good, profile()

with subtest(
    "a running system that is not the boot default is checked before it is kept"
):
    machine.succeed(f"{base}/bin/switch-to-configuration test")
    assert profile() == good, profile()
    status, report = call(base, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["result"] == "unconfirmed", (status, report)
    assert report["trial"]["phase"] == "confirmed", report
    assert profile() == base, profile()
    status, report = call(base, "start", "--confirm", "remote")
    assert status == 0 and report["result"] == "unchanged", (status, report)

with subtest("an unconfirmed system that fails its checks is not kept"):
    machine.succeed(f"{unhealthy}/bin/switch-to-configuration test")
    status, report = call(unhealthy, "start", "--confirm", "self", "--wait")
    assert status == 1 and report["result"] == "unconfirmed", (status, report)
    assert report["trial"]["phase"] == "rolled-back", report
    assert "belay-test-missing.service" in report["trial"]["message"], report
    # It returns to the boot default, which a reboot would start.
    assert current() == base, current()
    assert profile() == base, profile()
    wait_until_settled()

with subtest("a specialisation is tried, and its parent stays the profile"):
    status, report = call(
        base, "start", "--specialisation", "good", "--confirm", "self", "--wait"
    )
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert report["trial"]["new"] == good, report
    assert current() == good, current()
    assert profile() == base, profile()
    status, report = call(
        base, "start", "--specialisation", "good", "--confirm", "remote"
    )
    assert status == 0 and report["result"] == "unchanged", (status, report)
    status, output = machine.execute(
        f"{base}/bin/belay-host start --specialisation nope --confirm self 2>&1"
    )
    assert status == 2 and f"{base}/specialisation/nope" in output, (status, output)
    machine.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {good}")

with subtest("an activation that hangs is rolled back at the activation timeout"):
    machine.sleep(1)
    before = current()
    trial = start(slow, "--confirm", "remote")
    status, report = call(good, "start", "--confirm", "remote")
    assert status == 3 and report["result"] == "busy", (status, report)
    report = settle(slow, 1, "rolled-back")
    assert report["trial"]["rollback"]["clean"] is True, report
    assert current() == before, current()
    machine.fail("systemctl is-active slow-start.service")
    machine.fail(f"systemctl is-active belay-trial-{trial['id']}.service")
    machine.succeed("flock --nonblock /run/nixos/switch-to-configuration.lock true")
    assert profile() == before, profile()
    wait_until_settled()

with subtest("a boot default with other kernel parameters needs a restart"):
    machine.sleep(1)
    status, report = call(params, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert report["restart"]["needed"] is True, report
    assert {"kind": "kernel-params"} in reasons(report), report

with subtest("an unchanged system still reports the restart it needs"):
    status, report = call(params, "start", "--confirm", "remote")
    assert status == 0 and report["result"] == "unchanged", (status, report)
    assert {"kind": "kernel-params"} in reasons(report), report
    no_pending()

with subtest("a changed service the switch leaves running needs a restart"):
    machine.sleep(1)
    pid = machine.succeed("systemctl show -P MainPID held-back.service").strip()
    status, report = call(held_back, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert {"kind": "unit", "name": "held-back.service"} in reasons(report), report
    after = machine.succeed("systemctl show -P MainPID held-back.service").strip()
    assert after == pid, f"held-back.service restarted: {pid} -> {after}"

with subtest("a brand-new X-RestartIfChanged=false service does not need a restart"):
    machine.sleep(1)
    status, report = call(new_held_back, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    machine.succeed("systemctl is-active brand-new-held-back.service")
    assert report["restart"]["needed"] is False, report

with subtest("a changed initrd needs a restart with a reason"):
    machine.sleep(1)
    status, report = call(initrd_changed, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert {"kind": "initrd"} in reasons(report), report

with subtest("changed kernel modules need a restart with a reason"):
    machine.sleep(1)
    status, report = call(modules_changed, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert {"kind": "kernel-modules"} in reasons(report), report

with subtest("a trial with failedUnits = warn keeps a system with a failed unit"):
    machine.sleep(1)
    trial = start(warn, "--confirm", "remote")
    settle(warn, 0, "awaiting-confirm")
    machine.fail("systemd-run --quiet --wait --unit=planted-warn-failure false")
    machine.sleep(5)
    status, report = call(warn, "status")
    assert status == 0 and report["trial"]["phase"] == "awaiting-confirm", (
        status,
        report,
    )
    assert "planted-warn-failure.service" in report["failed_units"], report
    status, report = call(warn, "confirm", "--id", trial["id"])
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert profile() == warn, profile()
    machine.succeed("systemctl reset-failed planted-warn-failure.service")

with subtest("status reports the trial unprivileged"):
    machine.sleep(1)
    trial = start(good, "--confirm", "remote")
    settle(good, 0, "awaiting-confirm")
    status, report = call(good, "status", user="alice")
    assert status == 0, (status, report)
    assert (
        report["trial"]["id"] == trial["id"]
        and report["trial"]["phase"] == "awaiting-confirm"
    ), report
    assert 0 < report["trial"]["seconds_left"] <= 180, report
    assert (
        report["trial"]["confirm"] == "remote" and "decision" not in report["trial"]
    ), report
    assert [check["state"] for check in report["trial"]["checks"]] == [
        "passed",
        "passed",
    ], report
    # Only root may confirm.
    confirm = belay(good, "confirm", "--id", trial["id"])
    status, output = machine.execute(f"su -s /bin/sh alice -c {shlex.quote(confirm)}")
    assert status != 0, (status, output)
    assert profile() == warn, profile()
    status, report = call(good, "confirm", "--id", trial["id"])
    assert status == 0, (status, report)
    status, report = call(good, "status", user="alice")
    assert (
        report["trial"]["phase"] == "confirmed"
        and report["trial"]["decision"] == "confirmed"
    ), report

with subtest("status reports the boot ID and other failed units unprivileged"):
    status, report = call(good, "status", user="alice")
    assert status == 0 and report["boot_id"] == boot_id(), (status, report)
    machine.fail("systemd-run --quiet --wait --unit=planted-status-failure false")
    status, report = call(good, "status", user="alice")
    assert "planted-status-failure.service" in report["failed_units"], report
    machine.succeed("systemctl reset-failed planted-status-failure.service")

with subtest("a login that ended before systemd started its session is not reported"):
    machine.succeed(
        "systemd-run --quiet --no-block --unit=planted-slow --property=Type=oneshot sleep 3"
    )
    # The scope waits for the slow unit; by then this shell, its only process, is gone.
    machine.succeed(
        "sh -c 'busctl call org.freedesktop.systemd1 /org/freedesktop/systemd1 "
        'org.freedesktop.systemd1.Manager StartTransientUnit "ssa(sv)a(sa(sv))" '
        "session-c99.scope fail 2 PIDs au 1 $$ After as 1 planted-slow.service 0'"
    )
    machine.wait_until_succeeds("systemctl is-failed session-c99.scope", timeout=30)
    status, report = call(good, "status", user="alice")
    assert report["failed_units"] == [], report
    machine.succeed("systemctl reset-failed session-c99.scope")


def states(report):
    return {check["name"]: check["state"] for check in report["checks"]}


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
    wait_for_running(before)
    wait_until_settled()
    assert profile() == before, profile()
    assert recheck_state() == "inactive", recheck_state()
    status, report = call(base, "status")
    assert RECHECK not in report["failed_units"], report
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
    settle(crashloop, 1, "rolled-back")
    assert current() == good, current()
    assert profile() == good, profile()
    wait_until_settled()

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

with subtest("a reboot during a trial leaves no GC roots"):
    start(good, "--confirm", "remote")
    settle(good, 0, "awaiting-confirm")
    machine.succeed("nix-store --gc --print-roots | grep -q /run/belay/")
    machine.succeed("systemd-run --quiet --on-active=3 systemctl reboot")
    reboot_and_wait()
    assert current() == base, current()
    machine.fail("nix-store --gc --print-roots | grep -q /run/belay/")
    no_pending()

with subtest("goal boot of a configuration-only change commits it and owes a restart"):
    status, report = call(good, "start", "--confirm", "remote", "--goal", "boot")
    assert status == 0 and report["result"] == "ok", (status, report)
    assert current() == base and profile() == good, (current(), profile())
    assert report["restart"]["needed"] is True, report
    assert {"kind": "not-activated"} in reasons(report), report
    machine.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {base}")
