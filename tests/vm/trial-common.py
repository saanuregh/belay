# What the trial tests share. The NixOS test driver defines `machine`, `subtest` and `values`; switch-common.py runs first.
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


def keep_good():
    """Puts the machine where a used one is: `good` was tried and kept, so it runs and boots next."""
    status, report = call(good, "start", "--confirm", "self", "--wait")
    assert status == 0 and report["trial"]["phase"] == "confirmed", (status, report)
    assert current() == good and profile() == good, (current(), profile())
    wait_until_settled()
