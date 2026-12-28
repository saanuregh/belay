# Helpers for the boot protection tests. The NixOS test driver defines `machine`, `subtest` and
# `values`; `values["candidates"]` maps candidate names to their toplevels.
# ruff: noqa: F821
import base64
import json
import re
import time

PROFILE = "/nix/var/nix/profiles/system"
STAGED = "/var/lib/belay/staged.json"
PLAN = "/var/lib/belay/boot.json"
EFI_VARS = "/sys/firmware/efi/efivars"
LOADER_GUID = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
ONESHOT_VAR = f"{EFI_VARS}/LoaderEntryOneShot-{LOADER_GUID}"
RESTART_OUTPUT = "/var/lib/belay-test-restart.json"
BOOT_CHECK = "/run/belay/boot-check.json"
candidates = values["candidates"]


def sh(command):
    return machine.succeed(command).strip()


def link(path):
    return sh(f"readlink -f {path}")


def booted():
    return link("/run/booted-system")


def running():
    return link("/run/current-system")


def profile():
    return link(PROFILE)


def boot_id():
    return sh("cat /proc/sys/kernel/random/boot_id")


# A stderr that refuses every word, as after a lost connection.
LOST = "/dev/full"


def stuck():
    """A stderr that takes no word and refuses none, as a terminal after Ctrl-S: a full pipe."""
    machine.succeed(
        "rm -f /tmp/stuck",
        "mkfifo /tmp/stuck",
        "systemd-run --quiet --setenv=PATH=/run/current-system/sw/bin "
        "sh -c 'exec sleep infinity <>/tmp/stuck'",
    )
    machine.execute("timeout 1 cat /dev/zero >/tmp/stuck")
    return "/tmp/stuck"


def call(system, *arguments, stderr=None):
    """Runs a system's belay-host and returns its exit status and JSON report."""
    command = f"{system}/bin/belay-host {' '.join(arguments)} --json"
    if stderr is not None:
        command = f"timeout 120 {command} 2>{stderr}"
    status, output = machine.execute(command)
    try:
        return status, json.loads(output)
    except ValueError:
        raise AssertionError(f"{command} exited {status} without a report: {output!r}")


def status(system=None):
    return call(system or running(), "status")[1]


def trial(system):
    """A self-confirmed trial of `system` that must be kept; returns the final report."""
    code, report = call(system, "start", "--confirm", "self", "--wait")
    assert code == 0 and report["trial"]["phase"] == "confirmed", (code, report)
    return report


def staged():
    code, text = machine.execute(f"cat {STAGED}")
    return json.loads(text) if code == 0 else None


def wait_for_boot_check(states=("passed",), timeout=120):
    """Waits until this boot's check has a verdict and returns the status report."""
    deadline = time.monotonic() + timeout
    while True:
        report = status()
        state = (report.get("boot_check") or {}).get("state")
        if state not in (None, "pending", "none"):
            assert state in states, report
            return report
        assert time.monotonic() < deadline, report
        time.sleep(1)


def await_reboot():
    """Waits for the root shell of the next boot."""
    machine.connected = False
    machine.connect()


def start_restart(output=RESTART_OUTPUT):
    """Starts `belay-host restart` detached, so the reboot it starts cannot cut off the shell."""
    machine.succeed(
        f"rm -f {RESTART_OUTPUT}; systemd-run --no-block --collect --unit=belay-test-restart "
        f"sh -c '/run/current-system/bin/belay-host restart --json >{output} 2>&1'"
    )


def restart():
    """A protected restart; returns the report `restart` printed before it rebooted."""
    before = boot_id()
    start_restart()
    await_reboot()
    assert boot_id() != before
    return json.loads(sh(f"cat {RESTART_OUTPUT}").splitlines()[0])


def init_system(cmdline):
    """The toplevel that a kernel command line starts."""
    match = re.search(r"init=(\S+)/init\b", cmdline)
    assert match, cmdline
    return match.group(1)


def efi_string(path):
    """An EFI variable's UTF-16 string, or None when it is not set."""
    code, text = machine.execute(f"base64 -w0 {path}")
    if code != 0:
        return None
    return base64.b64decode(text)[4:].decode("utf-16-le").rstrip("\0")


# What the boot loader starts: by default, and once (an armed one-time entry), per loader.


def systemd_boot_entry(entry_id):
    for name in sh("ls /boot/loader/entries").split():
        if re.sub(r"(\+\d+(-\d+)?)?\.conf$", ".conf", name) == entry_id:
            return name, sh(f"cat /boot/loader/entries/{name}")
    raise AssertionError(f"no entry {entry_id}")


def systemd_boot_default():
    conf = sh("cat /boot/loader/loader.conf")
    wanted = re.search(r"^preferred (\S+)$", conf, re.MULTILINE) or re.search(
        r"^default (\S+)$", conf, re.MULTILINE
    )
    assert wanted and "*" not in wanted.group(1), conf
    return init_system(systemd_boot_entry(wanted.group(1))[1])


def first_match(pattern, text):
    match = re.search(pattern, text, re.MULTILINE)
    assert match, f"{pattern!r} not in {text!r}"
    return match.group(1)


def limine_default():
    conf = sh("cat /boot/limine/limine.conf")
    return init_system(first_match(r"^\s*cmdline: (.*)$", conf))


def grub_default():
    cfg = sh("cat /boot/grub/grub.cfg")
    return init_system(first_match(r"^\s*linux \S+ (.*)$", cfg))


def boot_default():
    return {
        "systemd-boot": systemd_boot_default,
        "limine": limine_default,
        "grub": grub_default,
    }[values["loader"]]()


def armed_entry():
    """The one-time entry armed for the next boot, or None."""
    if values["loader"] == "grub":
        env = sh("grub-editenv /boot/grub/grubenv list")
        match = re.search(r"^next_entry=(.+)$", env, re.MULTILINE)
        return match.group(1) if match else None
    return efi_string(ONESHOT_VAR) or None
