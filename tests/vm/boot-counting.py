# systemd-boot boot counting: a confirmed kernel change becomes the default with tries left; a
# passing boot check lets systemd bless it, a failing one marks it bad and reboots once into the
# newest entry that is not bad. A kernel that never boots uses up its tries, and the
# old system records the failure. The boot partition is not typed as an EFI system partition, as on
# phones that boot from an Android partition; systemd refuses such a partition unless told its path.
# ruff: noqa: F821
ANDROID_SYSTEM = "97d7b011-54da-4835-b3c4-917ad6e73d74"


def entry_name(system):
    """The file name of the boot entry that starts `system`, with its counters."""
    for name in sh("ls /boot/loader/entries").split():
        if f"init={system}/init" in sh(f"cat /boot/loader/entries/{name}"):
            return name
    raise AssertionError(f"no entry starts {system}")


with subtest("the boot partition gets the type of an Android system partition"):
    machine.start(allow_reboot=True)
    source = sh("findmnt -no SOURCE /boot")
    disk = "/dev/" + sh(f"lsblk -ndo PKNAME {source}")
    number = sh(f"cat /sys/class/block/{source.removeprefix('/dev/')}/partition")
    sh(f"sfdisk --no-reread --force --part-type {disk} {number} {ANDROID_SYSTEM}")
    machine.reboot()
    assert sh(f"blkid -p -s PART_ENTRY_TYPE -o value {source}") == ANDROID_SYSTEM

with subtest("auto resolves to counting"):
    report = wait_for_boot_check()
    base = booted()
    assert report["boot"]["protection"] == "counting", report
    assert report["boot"].get("resolved_from") == "auto", report


def cut_short(system):
    """Keeps `system` for the next boot, and kills the engine once `system` is the boot default."""
    machine.succeed(
        "cp /boot/loader/loader.conf /tmp/loader.conf",
        # What it cannot say holds the engine up before it writes the record.
        "systemd-run --quiet --collect --unit=cut-short sh -c "
        f"'{system}/bin/belay-host start --confirm remote --goal boot 2>{stuck()}'",
        "timeout 60 sh -c "
        "'while cmp -s /boot/loader/loader.conf /tmp/loader.conf; do sleep 0.05; done; "
        "systemctl kill --signal=KILL cut-short.service'",
    )
    assert systemd_boot_default() == system


def fails_its_boot_check(system, back):
    """Reboots into `system`, which must go back to `back` by itself; returns the report there."""
    machine.succeed("systemd-run --quiet --on-active=1 systemctl reboot")
    await_reboot()
    assert booted() == system
    await_reboot()
    assert booted() == back, "the host did not go back"
    report = wait_for_boot_check()
    [warning] = report["boot"]["warnings"]
    assert warning.startswith(system) and "checks not passing: boot" in warning, warning
    return report


with subtest("an install that was cut short is on trial too"):
    cut_short(candidates["cut"])
    assert staged() is None, staged()
    for user in ("root", "nobody"):
        _, text = machine.execute(
            f"runuser -u {user} -- {running()}/bin/belay-host status --json"
        )
        report = json.loads(text)
        assert report["restart"]["needed"], (user, report)
        assert report["boot"]["staged"] == candidates["cut"], (user, report)
        assert report["boot"]["armed"], (user, report)
    fails_its_boot_check(candidates["cut"], base)

with subtest("a failing boot check goes back to the newest system, not the booted one"):
    # Changes nothing a restart would, so it runs and is the default without having booted.
    config = candidates["config"]
    trial(config)
    assert booted() == base and not status()["restart"]["needed"], status()
    bad = candidates["bad"]
    trial(bad)
    assert systemd_boot_default() == bad
    start_restart()
    await_reboot()
    assert booted() == bad
    await_reboot()
    assert booted() == config, "the fallback did not boot the newest system left"
    report = wait_for_boot_check()
    assert re.search(r"\+0-\d+\.conf$", entry_name(bad)), entry_name(bad)
    [warning] = report["boot"]["warnings"]
    assert "checks not passing: boot" in warning, warning
    assert warning.startswith(bad) and warning.endswith(config), warning
    assert report["boot_default"] == config, report
    assert not report["restart"]["needed"], report
    settled = boot_id()
    time.sleep(5)
    assert boot_id() == settled, "rebooted more than once"

with subtest("a system that was not staged and used up its tries is reported too"):
    unstaged = candidates["config-shim"]
    trial(unstaged)
    assert staged() is None, staged()
    # As three starts that ended before the boot check's verdict would leave it.
    entry = f"/boot/loader/entries/{entry_name(unstaged)}"
    assert entry.endswith("+3.conf"), entry
    sh(f"mv {entry} {entry.replace('+3.conf', '+0-3.conf')}")
    assert status()["boot_default"] == config, status()
    machine.reboot()
    assert booted() == config
    report = wait_for_boot_check()
    [warning] = report["boot"]["warnings"]
    assert warning.startswith(unstaged) and "no tries left" in warning, warning
    assert report["boot_default"] == config, report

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

with subtest("a power cut after the confirm tries the new system"):
    crash = candidates["crash"]
    trial(crash)
    machine.crash()
    machine.start(allow_reboot=True)
    assert booted() == crash
    wait_for_boot_check()
    machine.wait_for_unit("systemd-bless-boot.service")
    assert staged() is None

with subtest("a kernel that never boots uses up its tries and the old system says so"):
    old = booted()
    panic = candidates["panic"]
    trial(panic)
    assert systemd_boot_default() == panic
    start_restart()
    await_reboot()
    assert booted() == old, "the loader did not go back to the old system"
    assert entry_name(panic).endswith("+0-3.conf"), entry_name(panic)
    report = wait_for_boot_check()
    assert staged() is None, staged()
    assert report["boot_default"] == old, report
    assert not report["restart"]["needed"], report
    assert not report["boot"].get("staged") and not report["boot"].get("armed"), report
    assert not any(panic in line for line in report["boot"].get("proof", [])), report
    assert any(panic in warning for warning in report["boot"]["warnings"]), report

with subtest("trying the failed system again gives it new tries"):
    trial(panic)
    assert entry_name(panic).endswith("+3.conf"), entry_name(panic)
    report = status()
    assert report["boot"]["armed"] and report["boot_default"] == panic, report
    assert not any("failed" in w for w in report["boot"].get("warnings", [])), report

with subtest("goal boot leaves its record though nothing takes its words"):
    for name, stderr in (("goal", LOST), ("rolled", stuck())):
        new = candidates[name]
        code, report = call(
            new, "start", "--confirm", "remote", "--goal", "boot", stderr=stderr
        )
        assert code == 0 and report["result"] == "ok", (code, report)
        assert systemd_boot_default() == new
        assert entry_name(new).endswith("+3.conf"), entry_name(new)
        assert staged()["system"] == new and staged()["armed"], staged()

with subtest("a cut short install leaves the trial of the system before it"):
    last = systemd_boot_default()
    waiting = candidates["waiting"]
    code, report = call(waiting, "start", "--confirm", "remote", "--goal", "boot")
    assert code == 0 and staged()["system"] == waiting, (code, report)
    cut_short(candidates["cut-again"])
    assert staged()["system"] == waiting, staged()
    machine.succeed("systemd-run --quiet --on-active=1 systemctl reboot")
    for system in (candidates["cut-again"], waiting, last):
        await_reboot()
        assert booted() == system, (booted(), system)
    wait_for_boot_check()
    assert staged() is None, staged()
