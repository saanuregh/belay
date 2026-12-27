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
slow_hook = specialisation("slow-hook")
slow_patient = specialisation("slow-patient")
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
    # Each switch reloads systemd, and so may anything else: that must not postpone the timer.
    machine.succeed(
        "systemd-run --quiet --unit=planted-reloads --setenv=PATH=/run/current-system/sw/bin "
        "sh -c 'while sleep 5; do systemctl daemon-reload; done'"
    )
    trial = start(slow, "--confirm", "remote")
    status, report = call(good, "start", "--confirm", "remote")
    assert status == 3 and report["result"] == "busy", (status, report)
    machine.wait_until_succeeds(
        f"test -e /run/belay/{trial['id']}/rollback", timeout=60
    )
    machine.succeed("systemctl stop planted-reloads.service")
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
