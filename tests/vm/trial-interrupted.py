# Continues trial-checks.py: refused hooks, races, reboots and restarts around a trial.
# ruff: noqa: F821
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

with subtest("a slow beforeTrial hook does not use up the activation timeout"):
    machine.sleep(1)
    before = current()
    start(slow_hook, "--confirm", "remote")
    settle(slow_hook, 0, "awaiting-confirm")
    status, report = call(slow_hook, "rollback")
    assert status == 1 and current() == before, (status, report)
    wait_until_settled()

with subtest("a failure before anything changed is refused, not a host in need"):
    # The lock cannot be opened.
    machine.succeed(
        "test $(stat -c %a /run/belay/lock) = 600",
        "rm /run/belay/lock",
        "mkdir /run/belay/lock",
    )
    status, output = machine.execute(
        f"{belay(base, 'start', '--confirm', 'self')} 2>&1"
    )
    machine.succeed("rmdir /run/belay/lock")
    assert status == 3 and "/run/belay/lock" in output, (status, output)
    no_pending()

with subtest("a confirm that was killed ends every wait and can be finished"):
    machine.sleep(1)
    trial = start(base, "--confirm", "remote")
    settle(base, 0, "awaiting-confirm")
    machine.succeed("touch /run/belay-test/hold-confirm")
    confirm = belay(base, "confirm", "--id", trial["id"])
    machine.succeed(f"systemd-run --quiet --collect --unit=planted-confirm {confirm}")
    hook = f"belay-hook-afterConfirm-note-{trial['id']}.service"
    machine.wait_until_succeeds(
        f"systemctl show -P ActiveState {hook} | grep -qx activating", timeout=60
    )
    status, report = call(base, "status")
    assert status == 75 and report["trial"]["phase"] == "confirming", (status, report)
    machine.succeed(f"systemctl kill --signal=KILL belay-confirm-{trial['id']}.service")
    report = settle(base, 4, "confirmed")
    assert f"confirm --id {trial['id']}" in report["trial"]["message"], report
    # `belay deploy` asks without --wait.
    status, report = call(base, "status")
    assert status == 0 and report["trial"]["confirm_exit"] == 4, (status, report)
    machine.succeed("rm /run/belay-test/hold-confirm")
    wait_until_settled()
    status, report = call(base, "confirm", "--id", trial["id"])
    assert status == 0 and report["trial"]["confirm_exit"] == 0, (status, report)
    assert current() == base and profile() == base, (current(), profile())
    no_pending()

with subtest("an isolate ends the worker but not the timer, which still rolls back"):
    machine.sleep(1)
    trial = start(good, "--confirm", "remote", "--timeout", "60")
    settle(good, 0, "awaiting-confirm")
    machine.succeed("systemctl isolate multi-user.target")
    machine.fail(f"systemctl is-active belay-trial-{trial['id']}.service")
    machine.succeed(f"systemctl is-active belay-rollback-{trial['id']}-confirm.timer")
    wait_for_running(base, timeout=90)
    wait_until_settled()
    status, report = call(base, "status")
    assert report["trial"]["phase"] == "rolled-back", (status, report)
    assert profile() == base, profile()

with subtest("the next trial is kept"):
    status, report = call(good, "start", "--confirm", "self", "--wait")
    assert status == 0 and current() == good, (status, report)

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
