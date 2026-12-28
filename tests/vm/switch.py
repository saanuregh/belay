# The NixOS test driver defines `machine` and `subtest`; switch-common.py and local.py run first.
# ruff: noqa: F821
import re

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
    assert "✓" in output and "switched to generation" in output, output
    assert "no restart needed" in output, output
    assert re.search(r"belay rollback \(to generation \d+\)", output), output
    assert "Ctrl-C goes back to generation" in output, output
    trial = last_trial()
    for noise in [trial["id"], "Deactivated successfully", "finished switching"]:
        assert noise not in output, (noise, output)
    expect_state(one, one)
    assert trial["confirm"] == "self", trial

with subtest("the steps before a switch run as the user, in the flake's folder"):
    steps = machine.succeed("cat /tmp/before-steps").splitlines()
    assert steps == [f"ops {FLAKE} {FLAKE} two words"], steps

with subtest("-v shows the journal of every unit of the trial"):
    status, output = switch(base, PASSWORD, options=["-v"])
    assert status == 0, (status, output)
    assert "activating the configuration" in output, output
    # It starts long after the journal is followed.
    assert "Finished belay: confirm trial" in output, output
    status, output = switch(broken, PASSWORD, options=["-v"])
    assert status == 1, (status, output)
    assert output.count("activating the configuration") == 2, output
    wait_until_settled()
    status, output = switch(one, PASSWORD)
    assert status == 0, (status, output)

with subtest("the system that runs and boots next is left alone"):
    before = last_trial()["id"]
    status, output = switch(one, PASSWORD)
    assert status == 0 and "nothing to do" in output, (status, output)
    assert "runs already; sudo is for checking" in output, output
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
    assert "activation exited with status 4" in output, output
    assert "always-fails.service: Main process exited" in output, output
    assert f"-u belay-trial-{last_trial()['id']} " in output, output
    assert f"sudo nixos-rebuild switch --flake '{FLAKE}#machine' --impure" in output, (
        output
    )
    expect_state(one, one)
    wait_until_settled()

with subtest(
    "a password that sudo refuses changes nothing and says what to type again"
):
    wrong = {"wait": "password for ops:", "send": "wrong\n"}
    status, output = switch(two, wrong, wrong, wrong)
    assert status == 3 and "nothing changed" in output, (status, output)
    assert f"to try again: belay switch --flake {FLAKE} -- --impure" in output, output
    expect_state(one, one)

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
    status, output = switch(slow, PASSWORD, {"wait": "activating ·", "send": CTRL_C})
    assert status == 130, (status, output)
    assert "stopped: generation" in output, output
    assert "nixos-rebuild" not in output, output
    expect_state(one, one)
    wait_until_settled()

with subtest("Ctrl-C while a check does not pass is the only cause"):
    status, output = switch(unready, PASSWORD, {"wait": "checking 0/1", "send": CTRL_C})
    assert status == 130, (status, output)
    ending = output[output.index("stopped: generation") :]
    assert "never" not in ending and "why" not in ending, output
    assert last_trial()["rollback"]["cause"] == "request", last_trial()
    expect_state(one, one)
    wait_until_settled()

with subtest("a second Ctrl-C leaves at once, and the rollback goes on"):
    machine.succeed("touch /tmp/hold-rollback")
    status, output = switch(
        slow,
        PASSWORD,
        {"wait": "activating ·", "send": CTRL_C},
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

with subtest("Ctrl-C goes back though the terminal takes no output"):
    build_next(slow)
    # Holds up the engine's `start` for a moment, as a round of checks does, so that it says something.
    machine.succeed(
        "systemd-run --quiet --setenv=PATH=/run/current-system/sw/bin flock /run/belay/lock "
        "sh -c 'until pgrep -f \"belay-host star[t]\"; do sleep 0.1; done; sleep 1'"
    )
    # As root nothing stands between the engine and the terminal, which closes only after the switch would
    # have been kept.
    status, output = terminal(
        [*SWITCH, "-v", *IMPURE],
        {"wait": "Switching in a trial", "stall": True},
        {"wait": "", "pause": 4, "send": CTRL_C},
        {"wait": "", "pause": 15, "close": True},
        root=True,
    )
    assert status is None, (status, output)
    wait_until_settled()
    expect_state(one, one)

with subtest("a second Ctrl-C leaves a terminal that takes no output"):
    # What earlier steps left, so that the link below is this one's.
    machine.succeed("rm -rf /tmp/belay-*", "touch /tmp/hold-rollback")
    status, output = switch(
        slow,
        PASSWORD,
        {"wait": "activating ·", "stall": True, "send": CTRL_C},
        {"wait": "", "pause": 2, "send": CTRL_C},
    )
    assert status == 130, (status, output)
    # The switch goes on, and the link keeps its system from garbage collection.
    machine.succeed("test -L /tmp/belay-*/.belay/system", "rm /tmp/hold-rollback")
    wait_until_settled()
    expect_state(one, one)

with subtest("a closed terminal leaves the switch to finish"):
    status, output = switch(slow, PASSWORD, {"wait": "activating ·", "close": True})
    assert status is None, (status, output)
    machine.wait_until_fails("pgrep -f 'belay-host loca[l]'", timeout=4)
    assert last_trial()["phase"] == "activating", last_trial()
    wait_until_settled()
    expect_state(slow, slow)
    machine.fail("pgrep -f 'belay-host loca[l]'")
    machine.fail("pgrep -f 'journalctl --follo[w]'")

with subtest("SIGTERM ends belay, not the switch"):
    status, output = switch(two, PASSWORD)
    assert status == 0, (status, output)
    status, output = switch(
        slow, PASSWORD, {"wait": "activating ·", "signal": "SIGTERM"}
    )
    assert status == -15, (status, output)
    assert "\x1b[?25h" in output.split("\x1b[?25l")[-1], "the cursor stays hidden"
    wait_until_settled()
    expect_state(slow, slow)

with subtest("SIGTERM ends belay while the terminal takes no output"):
    status, output = switch(two, PASSWORD)
    assert status == 0, (status, output)
    status, output = switch(
        slow,
        PASSWORD,
        {"wait": "activating ·", "send": CTRL_S},
        {"wait": "", "pause": 2, "signal": "SIGTERM"},
    )
    assert status == -15, (status, output)
    wait_until_settled()
    expect_state(slow, slow)

with subtest("a refused switch changes nothing"):
    status, output = switch(inhibited, PASSWORD)
    assert status == 3, (status, output)
    again = f"belay switch --goal boot --flake {FLAKE} -- --impure"
    assert again in output, output
    expect_state(slow, slow)

with subtest("a system that needs a restart is kept for the next boot"):
    status, output = switch(init_interface, PASSWORD)
    assert status == 100 and "kept for the next boot" in output, (status, output)
    assert "systemctl reboot" in output, output
    expect_state(slow, init_interface)
    machine.succeed(f"nix-env -p {PROFILE} --set {slow}")

with subtest("a failed build changes nothing"):
    machine.succeed(f"echo -n /nix/store/missing >{FLAKE}/system")
    status, output = terminal([*SWITCH, *IMPURE])
    assert status == 1 and "nothing changed" in output, (status, output)
    expect_state(slow, slow)

with subtest("root needs no sudo and no terminal"):
    build_next(one)
    output = machine.succeed(f"belay switch --flake {FLAKE} -- --impure 2>&1")
    # A log keeps every line.
    assert "activating the configuration" in output, output
    assert "belay: switched to generation" in output, output
    assert "belay: to go back to generation" in output, output
    expect_state(one, one)

with subtest("a terminal that cannot draw gets every line"):
    build_next(two)
    status, output = terminal([*SWITCH, *IMPURE], PASSWORD, term="dumb")
    assert status == 0, (status, output)
    assert "activating the configuration" in output, output
    assert "belay: switched to generation" in output, output
    build_next(one)
    machine.succeed(f"belay switch --flake {FLAKE} -- --impure")

with subtest("--non-interactive never asks"):
    build_next(two)
    status, output = terminal([*SWITCH, "--non-interactive", *IMPURE])
    assert status == 3 and "nothing changed" in output, (status, output)
    expect_state(one, one)
