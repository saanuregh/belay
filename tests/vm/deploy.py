# The NixOS test driver defines `deployer`, `alpha`, `beta`, `gamma`, `subtest` and `values`.
# ruff: noqa: F821
import json

TARGETS = {"alpha": alpha, "beta": beta}
BELAY = "belay --file /etc/belay-test/hosts.nix --attr hosts"
# gamma alone: the target with boot protection.
STAGED = "belay --file /etc/belay-test/hosts.nix --attr staged"


def deploy(*arguments, belay=BELAY):
    """Runs the deploy command on the deployer; returns its exit status and the --json lines by
    host. Its messages go to the test log."""
    status, _ = deployer.execute(
        f"{belay} {' '.join(arguments)} --json >/tmp/out 2>/tmp/err"
    )
    print(deployer.succeed("cat /tmp/err"))
    lines = [json.loads(line) for line in deployer.succeed("cat /tmp/out").splitlines()]
    assert lines and lines[-1]["type"] == "summary", lines
    assert lines[-1]["exit"] == status, (status, lines)
    return (
        status,
        {line["host"]: line for line in lines if line["type"] == "host"},
        lines,
    )


def running(machine):
    return machine.succeed("readlink -f /run/current-system").strip()


def profile(machine):
    return machine.succeed("readlink -f /nix/var/nix/profiles/system").strip()


def next_system(machine):
    return machine.succeed("readlink -f /run/booted-system/specialisation/next").strip()


# gamma restarts during the test; the others never do.
gamma.start(allow_reboot=True)
start_all()
for machine in [*TARGETS.values(), gamma]:
    machine.wait_for_unit("sshd.service")
    machine.wait_for_unit("app.service")
deployer.wait_for_unit("multi-user.target")
deployer.succeed(f"install -Dm600 {values['privateKey']} /root/.ssh/id_ecdsa")
for name in [*TARGETS, "gamma"]:
    deployer.wait_until_succeeds(f"ssh -l ops {name} true", timeout=60)

original = {name: running(machine) for name, machine in TARGETS.items()}
# The test VMs boot without a system profile until a confirm sets one.
original_profile = {name: profile(machine) for name, machine in TARGETS.items()}

with subtest("a failing outside-in check rolls the host back and skips the later wave"):
    deployer.succeed("touch /tmp/fail-alpha")
    status, hosts, _ = deploy("deploy", "--all")
    assert status == 1, (status, hosts)
    assert hosts["alpha"]["outcome"] == "rolled-back", hosts
    assert hosts["alpha"]["runs"] == "old" and hosts["alpha"]["boots"] == "old", hosts
    assert "belay status alpha" in hosts["alpha"]["message"], hosts
    assert hosts["beta"]["outcome"] == "skipped", hosts
    # The deployer never confirmed: the host's own timer rolled it back.
    alpha.succeed("test ! -e /etc/belay-variant")
    assert running(alpha) == original["alpha"]
    assert profile(alpha) == original_profile["alpha"]
    # Checked more than once, while the confirm timer had time left.
    checks = deployer.succeed("cat /tmp/belay-checks").split()
    assert checks.count("alpha") >= 2 and "beta" not in checks, checks
    # The later wave was never started.
    beta.succeed("test ! -e /run/belay/lock")
    assert running(beta) == original["beta"]
    deployer.succeed("rm /tmp/fail-alpha /tmp/belay-checks")

with subtest("both waves deploy in order with the password command's passwords"):
    beta.succeed("touch /run/belay-test-extra")
    status, hosts, lines = deploy("deploy", "--all")
    assert status == 0, (status, hosts)
    assert [line["host"] for line in lines[:-1]] == ["alpha", "beta"], lines
    assert "not passing after 6 s: extra: " in hosts["alpha"]["message"], hosts
    assert "no extra" in hosts["alpha"]["message"], hosts
    assert "message" not in hosts["beta"], hosts
    for name, machine in TARGETS.items():
        assert hosts[name]["outcome"] == "done", hosts
        assert hosts[name]["trial"] == "kept", hosts
        new = next_system(machine)
        assert hosts[name]["new"] == new, (hosts, new)
        assert running(machine) == new
        assert profile(machine) == new
        machine.succeed("grep -qx next /etc/belay-variant")
    assert deployer.succeed("cat /tmp/belay-checks").split() == ["alpha", "beta"]
    # One password command run per deploy, asked for both sudo hosts at once.
    calls = deployer.succeed("cat /tmp/password-command-calls").split("----\n")
    assert calls[:2] == ["alpha\nbeta\n", "alpha\nbeta\n"], calls

with subtest("a second deploy finds the hosts unchanged"):
    status, hosts, _ = deploy("deploy", "--all")
    assert status == 0, (status, hosts)
    assert {hosts[name]["trial"] for name in TARGETS} == {"unchanged"}, hosts

with subtest("status reads every host without sudo"):
    status, _ = deployer.execute(f"{BELAY} status --all --json >/tmp/out")
    assert status == 0
    reports = {
        line["host"]: line["report"]
        for line in map(json.loads, deployer.succeed("cat /tmp/out").splitlines())
    }
    for name, machine in TARGETS.items():
        assert reports[name]["running"] == next_system(machine), reports

with subtest("exec --sudo runs as root with the password command's password"):
    output = deployer.succeed(f"{BELAY} exec alpha beta --sudo -- id -u")
    assert output.split() == ["0", "0"], output

with subtest("a kernel change is staged, and belay restart boots it"):
    gamma.wait_for_unit("belay-boot-check.service")
    old = running(gamma)
    new = next_system(gamma)
    status, hosts, _ = deploy("deploy", "gamma", belay=STAGED)
    assert status == 0, (status, hosts)
    assert hosts["gamma"]["outcome"] == "restart-owed", hosts
    assert hosts["gamma"]["new"] == new, hosts
    assert running(gamma) == new
    report = json.loads(
        gamma.succeed("/run/current-system/bin/belay-host status --json")
    )
    assert report["boot"]["protection"] == "oneshot", report
    assert report["boot"]["staged"] == new and report["boot"]["armed"], report
    assert report["boot_default"] == old, report
    status, output = deployer.execute(f"{STAGED} restart gamma 2>&1")
    print(output)
    assert status == 0 and "gamma: restart done" in output, (status, output)
    gamma.connected = False
    assert gamma.succeed("readlink -f /run/booted-system").strip() == new
    report = json.loads(
        gamma.succeed("/run/current-system/bin/belay-host status --json")
    )
    assert report["boot_check"]["state"] == "passed", report
    assert report["boot_default"] == new and "staged" not in report["boot"], report

with subtest("no password reaches an argv or a log"):
    for machine in [deployer, *TARGETS.values(), gamma]:
        machine.succeed("sync")
        logs = machine.succeed(
            "cat /var/log/audit/audit.log; journalctl --no-pager -o cat"
        )
        for password in values["passwords"].values():
            for form in [password, password.encode().hex().upper()]:
                assert form not in logs, (machine.name, form)
    assert "EXECVE" in deployer.succeed("cat /var/log/audit/audit.log")
