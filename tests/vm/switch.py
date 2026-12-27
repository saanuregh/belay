# The NixOS test driver defines `machine` and `subtest`; switch-common.py and local.py run first.
# ruff: noqa: F821
with subtest("build shows the diff and changes nothing"):
    build_next(one)
    status, output = terminal(["build", "machine", "--flake", FLAKE, *IMPURE])
    assert status == 0 and one in output, (status, output)
    assert "password" not in output, output
    expect_state(base, base)

with subtest("a switch asks for one password, and the new system stays"):
    status, output = switch(one, PASSWORD)
    assert status == 0, (status, output)
    assert output.count("password for ops") == 1, output
    assert "switched to generation" in output, output
    assert "no restart needed" in output, output
    assert "to go back to generation" in output, output
    assert "activating the configuration" in output, output
    expect_state(one, one)
    assert last_trial()["confirm"] == "self", last_trial()

with subtest("the steps before a switch run as the user, in the flake's folder"):
    steps = machine.succeed("cat /tmp/before-steps").splitlines()
    assert steps == [f"ops {FLAKE} {FLAKE} two words"], steps

with subtest("the system that runs and boots next is left alone"):
    before = last_trial()["id"]
    status, output = switch(one, PASSWORD)
    assert status == 0 and "nothing to do" in output, (status, output)
    assert last_trial()["id"] == before, last_trial()

with subtest("a system without an engine is refused before the password"):
    status, output = switch(no_engine)
    assert status == 3 and "nixos-rebuild switch" in output, (status, output)
    expect_state(one, one)

with subtest("a step may ask on the terminal and stop the switch"):
    machine.succeed("touch /tmp/before-asks")
    status, output = switch(two, {"wait": "sync settings\\?", "send": "n\n"})
    assert status == 1 and "belay.switch.before.settings" in output, (status, output)
    status, output = switch(two, {"wait": "sync settings\\?", "send": "y\n"}, PASSWORD)
    assert status == 0, (status, output)
    expect_state(two, two)
    machine.succeed("rm /tmp/before-asks")

with subtest("--ask changes nothing without a yes"):
    question = "Switch to this system now\\? \\[y/N\\]"
    status, output = switch(one, {"wait": question, "send": "\n"}, options=["--ask"])
    assert status == 3 and "nothing changed" in output, (status, output)
    status, output = switch(one, {"wait": question, "send": CTRL_C}, options=["--ask"])
    assert status == 130, (status, output)
    expect_state(two, two)
    status, output = switch(
        one, {"wait": question, "send": "y\n"}, PASSWORD, options=["--ask"]
    )
    assert status == 0, (status, output)
    expect_state(one, one)
    status, output = machine.execute(
        as_ops(f"belay switch --ask --flake {FLAKE} -- --impure </dev/null 2>&1")
    )
    assert status == 3 and "terminal" in output, (status, output)

with subtest("a failed switch is rolled back and says how to switch without belay"):
    status, output = switch(broken, PASSWORD)
    assert status == 1, (status, output)
    assert "rolled back: generation" in output, output
    assert f"sudo nixos-rebuild switch --flake '{FLAKE}#machine' --impure" in output, (
        output
    )
    expect_state(one, one)
    wait_until_settled()

with subtest("Ctrl-C at the password prompt changes nothing"):
    status, output = switch(two, {"wait": "password for ops:", "send": CTRL_C})
    assert status == 130, (status, output)
    expect_state(one, one)
    no_pending()

with subtest("Ctrl-C right after the password goes back to the old system"):
    status, output = switch(
        slow, {"wait": "password for ops:", "send": "ops-sudo-secret\n" + CTRL_C}
    )
    assert status == 130, (status, output)
    wait_until_settled()
    expect_state(one, one)

with subtest("Ctrl-C during the activation goes back to the old system"):
    status, output = switch(
        slow, PASSWORD, {"wait": "activating the configuration", "send": CTRL_C}
    )
    assert status == 130, (status, output)
    assert "rolled back: generation" in output, output
    assert "nixos-rebuild" not in output, output
    expect_state(one, one)
    wait_until_settled()

with subtest("a second Ctrl-C leaves at once, and the rollback goes on"):
    machine.succeed("touch /tmp/hold-rollback")
    status, output = switch(
        slow,
        PASSWORD,
        {"wait": "activating the configuration", "send": CTRL_C},
        {"wait": "Ctrl-C again leaves at once", "pause": 2, "send": CTRL_C},
    )
    assert status == 130, (status, output)
    assert "the rollback goes on by itself" in output, output
    machine.fail("pgrep -f 'belay-host loca[l]'")
    machine.succeed(
        "systemctl list-jobs --plain --no-legend 'belay-rollback-*' | grep -q ."
    )
    machine.succeed("rm /tmp/hold-rollback")
    wait_until_settled()
    expect_state(one, one)

with subtest("a closed terminal leaves the switch to finish"):
    status, output = switch(
        slow, PASSWORD, {"wait": "activating the configuration", "close": True}
    )
    assert status is None, (status, output)
    wait_until_settled()
    expect_state(slow, slow)
    machine.fail("pgrep -f 'belay-host loca[l]'")
    machine.fail("pgrep -f 'journalctl --follo[w]'")

with subtest("SIGTERM ends belay, not the switch"):
    status, output = switch(two, PASSWORD)
    assert status == 0, (status, output)
    status, output = switch(
        slow, PASSWORD, {"wait": "activating the configuration", "signal": "SIGTERM"}
    )
    assert status == -15, (status, output)
    wait_until_settled()
    expect_state(slow, slow)

with subtest("a refused switch changes nothing"):
    status, output = switch(inhibited, PASSWORD)
    assert status == 3 and "--goal boot" in output, (status, output)
    expect_state(slow, slow)

with subtest("a system that needs a restart is kept for the next boot"):
    status, output = switch(init_interface, PASSWORD)
    assert status == 100 and "next boot" in output, (status, output)
    expect_state(slow, init_interface)
    machine.succeed(f"nix-env -p {PROFILE} --set {slow}")

with subtest("a failed build changes nothing"):
    machine.succeed(f"echo -n /nix/store/missing >{FLAKE}/system")
    status, output = terminal([*SWITCH, *IMPURE])
    assert status == 1 and "nothing changed" in output, (status, output)
    expect_state(slow, slow)

with subtest("root needs no sudo and no terminal"):
    build_next(one)
    machine.succeed(f"belay switch --flake {FLAKE} -- --impure")
    expect_state(one, one)

with subtest("--non-interactive never asks"):
    build_next(two)
    status, output = terminal([*SWITCH, "--non-interactive", *IMPURE])
    assert status == 3 and "nothing changed" in output, (status, output)
    expect_state(one, one)
