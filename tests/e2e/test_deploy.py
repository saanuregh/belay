"""End-to-end tests of `belay deploy` against the stubs and a fake engine (harness.py): the run
order, waves, check messages, confirms and the JSON output."""

import json
import os
import tempfile
import time
import unittest
from pathlib import Path

from harness import (
    ALL,
    TOPLEVELS,
    TRIAL_ID,
    answer,
    belay,
    deploying,
    ended,
    engine,
    engine_calls,
    hook,
    hook_calls,
    index_of,
    inventory,
    is_engine,
    new,
    on_terminal,
    rolled_back,
    settings,
    trial,
)

CHECKED = inventory(
    web_1={"checks": {"http": {"command": ["check", "http", "{host}", "{address}"]}}}
)


class RunOrder(unittest.TestCase):
    def test_a_healthy_run(self):
        run = belay(
            "deploy",
            "--all",
            inventory=CHECKED,
            fixture=deploying(),
            settings=settings(
                beforeRun={"20-b": hook("20-b"), "10-a": hook("10-a")},
                beforeBuild={"10": hook("build")},
                beforeActivate={"10": hook("activate")},
                afterHost={"10": hook("after")},
                afterRun={"10": hook("end")},
            ),
        )
        self.assertEqual(run.code, 0, run.err)
        rows = ended(run)
        self.assertEqual(sorted(rows), sorted(ALL))
        for host in ALL:
            self.assertEqual(rows[host].word, "switched", run.out)
            self.assertEqual(rows[host][2:4], ("new", "new"), run.out)

        programs = [call["program"] for call in run.calls]
        first_ssh = programs.index("ssh")
        self.assertEqual(
            [
                (c["name"], c["point"])
                for c in run.calls[:first_ssh]
                if c["program"] == "hook"
            ],
            [("10-a", "beforeRun"), ("20-b", "beforeRun")],
        )
        self.assertEqual(programs.count("pw"), 1)
        toplevels = index_of(
            run,
            lambda c: (
                c["program"] == "nix"
                and "eval" in c["argv"]
                and "toplevel.drvPath" in c["argv"][-1]
            ),
        )
        before_build = hook_calls(run, "beforeBuild")
        self.assertEqual(sorted(c["host"] for c in before_build), sorted(ALL))
        self.assertLess(run.calls.index(before_build[-1]), toplevels)
        self.assertLess(programs.index("pw"), run.calls.index(before_build[0]))

        last_copy = max(
            i
            for i, c in enumerate(run.calls)
            if c["program"] == "nix" and "copy" in c["argv"]
        )
        starts = engine_calls(run, "start")
        self.assertEqual(starts[0][0], "canary")
        self.assertEqual(starts[-1][0], "gw.tail.example.net")
        self.assertLess(last_copy, index_of(run, is_engine("start")))
        for _, _, command, _ in starts:
            self.assertEqual(command[1:], ["start", "--confirm", "remote", "--json"])

        for host, address in [("web-1", "web-1"), ("gw", "gw.tail.example.net")]:
            activate = index_of(
                run,
                lambda c, h=host: (
                    c["program"] == "hook"
                    and c["point"] == "beforeActivate"
                    and c["host"] == h
                ),
            )
            start = index_of(run, is_engine("start", address))
            confirm = index_of(run, is_engine("confirm", address))
            after = index_of(
                run,
                lambda c, h=host: (
                    c["program"] == "hook"
                    and c["point"] == "afterHost"
                    and c["host"] == h
                ),
            )
            self.assertLess(activate, start)
            self.assertLess(start, confirm)
            self.assertLess(confirm, after)
        self.assertEqual(run.calls[-1]["program"], "hook")
        self.assertEqual(run.calls[-1]["point"], "afterRun")

        check = index_of(run, lambda c: c["program"] == "check")
        self.assertEqual(run.calls[check]["argv"], ["http", "web-1", "web-1"])
        self.assertLess(check, index_of(run, is_engine("confirm", "web-1")))
        for address, _, command, call in engine_calls(run, "confirm"):
            self.assertIn("ControlPath=none", call["options"])
            self.assertEqual(command[2:], ["--id", TRIAL_ID, "--json"])
        fresh_logins = [
            c
            for c in run.ssh()
            if c["command"][-1:] == ["true"] and "ControlPath=none" in c["options"]
        ]
        self.assertEqual(
            sorted({c["address"] for c in fresh_logins}),
            sorted(["canary", "web-1", "web-2", "gw.tail.example.net"]),
        )

        [activate] = [
            c for c in hook_calls(run, "beforeActivate") if c["host"] == "web-1"
        ]
        event = activate["input"]
        self.assertEqual(event["version"], 1)
        self.assertEqual(sorted(event["run"]["hosts"]), sorted(ALL))
        self.assertTrue(event["run"]["id"])
        self.assertEqual(
            event["host"],
            {
                "name": "web-1",
                "address": "web-1",
                "user": None,
                "system": "x86_64-linux",
                "tags": ["web", "eu"],
                "wave": 0,
            },
        )
        self.assertEqual(event["new"], new("web-1"))
        [after] = [c for c in hook_calls(run, "afterHost") if c["host"] == "web-1"]
        self.assertEqual(after["input"]["outcome"]["outcome"], "done")
        [end] = hook_calls(run, "afterRun")
        self.assertIsNone(end["input"]["host"])
        self.assertEqual(end["input"]["outcome"]["exit"], 0)

        run_dirs = {c["env"]["BELAY_RUN_DIR"] for c in hook_calls(run)}
        self.assertEqual(len(run_dirs), 1)
        self.assertTrue(
            all(c["run_dir_exists"] and c["session_open"] for c in hook_calls(run))
        )
        self.assertFalse(os.path.exists(run_dirs.pop()))
        self.assertIn("[10-a] 10-a at beforeRun", run.err)
        self.assertIn("[10-a] 10-a says hello on stderr", run.err)

    def test_polls_until_the_trial_awaits_its_confirm(self):
        fixture = deploying(
            canary=engine(
                "canary", statuses=["activating", "checking", "awaiting-confirm"]
            )
        )
        run = belay("deploy", "canary", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        # Three polls, then the time left is read again right before the confirm.
        self.assertEqual(len(engine_calls(run, "status")), 4)
        self.assertEqual(len(engine_calls(run, "confirm")), 1)

    def test_an_unconfirmed_system_is_driven_like_a_trial(self):
        fake = engine("canary")
        fake["start"] = answer(
            0, result="unconfirmed", trial=trial("canary", "checking")
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(len(engine_calls(run, "confirm")), 1)

    def test_an_unchanged_host_is_done_without_a_trial(self):
        fake = engine(
            "canary", start=answer(0, result="unchanged", running=new("canary"))
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(engine_calls(run, "confirm"), [])
        self.assertEqual(ended(run)["canary"].word, "unchanged")

    def test_a_busy_host_is_refused(self):
        fake = engine(
            "canary",
            start={
                "exit": 3,
                "report": {
                    **answer(3, result="busy")["report"],
                    "refusal": {"reason": "busy", "output": "belay-rollback-x.timer"},
                },
            },
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("busy", run.out + run.err)
        self.assertEqual(engine_calls(run, "confirm"), [])

    def test_needs_reboot_stages_with_goal_boot(self):
        fake = engine(
            "canary",
            start=[
                answer(
                    100,
                    result="needs-reboot",
                    refusal={"reason": "init-interface", "output": "x"},
                ),
                staged_for_boot("canary"),
            ],
        )
        run = belay(
            "deploy", "canary", "--restart", "never", fixture=deploying(canary=fake)
        )
        starts = engine_calls(run, "start")
        self.assertEqual(len(starts), 2)
        self.assertEqual(starts[1][2][starts[1][2].index("--goal") + 1], "boot")
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(ended(run)["canary"].word, "restart needed")
        self.assertEqual(engine_calls(run, "confirm"), [])

    def test_a_trial_that_needs_a_reboot_is_staged_for_the_next_boot(self):
        kept_for_boot = answer(
            100,
            trial=trial("canary", "rolled-back", seconds_left=None),
            refusal={"reason": "init-interface", "output": "staged for the next boot"},
            **staged_fields("canary"),
        )
        fake = engine("canary", statuses=(kept_for_boot,))
        run = belay(
            "deploy", "canary", "--restart", "never", fixture=deploying(canary=fake)
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(ended(run)["canary"].word, "restart needed")
        self.assertEqual(engine_calls(run, "confirm"), [])

    def test_goal_boot_owes_the_restart_the_engine_reports(self):
        fake = engine(
            "canary",
            start=answer(
                0,
                boot_default=new("canary"),
                restart={"needed": True, "reasons": [{"kind": "not-activated"}]},
            ),
        )
        run = belay(
            "deploy", "canary", "--goal", "boot", fixture=deploying(canary=fake)
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(ended(run)["canary"].word, "restart needed")
        self.assertIn("the next system never ran", run.out)

    def test_a_boot_goal_that_broke_promises_no_timer(self):
        # `--goal boot` runs no trial, so nothing on the host would undo it.
        lost = {"exit": 255, "stderr": "Connection reset"}
        for start in (lost, {"exit": 4, "stderr": "cannot install the boot loader"}):
            fake = engine("canary", start=start)
            run = belay(
                "deploy", "canary", "--goal", "boot", fixture=deploying(canary=fake)
            )
            self.assertEqual(run.code, 4, run.err)
            self.assertIn("no timer undoes this", run.out)
            self.assertNotIn("own timer", run.out)
            self.assertNotIn("its timer", run.out)


def staged_fields(host):
    """What the engine reports once `host`'s new system is staged for the next boot."""
    return {
        "boot": {
            "protection": "oneshot",
            "resolved_from": "auto",
            "staged": new(host),
            "armed": True,
        },
        "restart": {"needed": True, "reasons": [{"kind": "init-interface"}]},
    }


def staged_for_boot(host):
    return answer(0, **staged_fields(host))


WARNING_CHECK = {
    "name": "router",
    "unit": "router-health.service",
    "state": "passed",
    "message": "warning: the smart devices' Wi-Fi is down",
}
STUCK_CHECK = {
    "name": "router",
    "unit": "router-health.service",
    "state": "pending",
    "message": "no IPv4 address on wan",
}


class CheckMessages(unittest.TestCase):
    def test_what_a_host_says_cannot_draw_on_the_terminal(self):
        hostile = {
            "name": "web",
            "unit": "web.service",
            "state": "passed",
            "message": "ok\x1b[2K\x1b[1A\x1b]0;title\x07 \x1b[32mdone",
        }
        status = answer(0, trial=trial("canary", "awaiting-confirm", checks=[hostile]))
        run = belay(
            "deploy",
            "canary",
            fixture=deploying(canary=engine("canary", statuses=[status])),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("check web: ok done", run.err)
        self.assertNotIn("\x1b", run.out + run.err)

    def test_a_kept_trial_shows_what_its_checks_said(self):
        fake = engine(
            "web-1",
            statuses=[
                answer(
                    0, trial=trial("web-1", "awaiting-confirm", checks=[WARNING_CHECK])
                )
            ],
        )
        run = belay("deploy", "web-1", fixture=deploying(web_1=fake))
        self.assertEqual(run.code, 0, run.err)
        self.assertIn(
            "web-1: check router: warning: the smart devices' Wi-Fi is down", run.err
        )

    def test_a_rollback_names_the_check_that_never_passed_and_why(self):
        rollback = {"clean": True, "exit": 0, "failed_units": []}
        fake = engine(
            "web-1",
            statuses=[
                answer(75, trial=trial("web-1", "checking", checks=[STUCK_CHECK])),
                answer(
                    1,
                    trial=trial(
                        "web-1", "rolled-back", seconds_left=None, rollback=rollback
                    ),
                ),
            ],
        )
        run = belay("deploy", "web-1", fixture=deploying(web_1=fake))
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("router: no IPv4 address on wan", run.out + run.err)


class Waves(unittest.TestCase):
    def test_a_failing_outside_in_check_leaves_the_rollback_to_the_host(self):
        failing = engine(
            "web-1",
            statuses=[
                answer(0, trial=trial("web-1", "awaiting-confirm", seconds_left=45)),
                answer(0, trial=trial("web-1", "awaiting-confirm", seconds_left=31)),
                answer(0, trial=trial("web-1", "awaiting-confirm", seconds_left=20)),
                {
                    **answer(
                        1,
                        trial=trial(
                            "web-1",
                            "rolled-back",
                            seconds_left=None,
                            rollback={"clean": True, "exit": 0, "failed_units": []},
                        ),
                    )
                },
            ],
        )
        env = {"STUB_CHECK_FAIL": "web-1"}
        run = belay(
            "deploy",
            "--all",
            inventory=CHECKED,
            fixture=deploying(web_1=failing),
            env=env,
        )
        self.assertEqual(run.code, 1, run.err)
        self.assertEqual(
            [a for a, *_ in engine_calls(run, "confirm")], ["canary", "web-2"]
        )
        self.assertEqual(engine_calls(run, "rollback"), [])
        self.assertNotIn(
            "gw.tail.example.net", [a for a, *_ in engine_calls(run, "start")]
        )
        rows = ended(run)
        self.assertEqual(rows["web-1"].word, "rolled back")
        self.assertEqual(rows["web-1"][2:4], ("old", "old"))
        self.assertEqual(rows["gw"].word, "skipped")
        self.assertIn("does not answer from outside", run.err)
        self.assertIn("belay status web-1", run.out)
        self.assertGreaterEqual(
            len([c for c in run.calls if c["program"] == "check"]), 2
        )

        run = belay(
            "deploy",
            "--all",
            "--keep-going",
            inventory=CHECKED,
            fixture=deploying(web_1=failing),
            env=env,
        )
        self.assertEqual(run.code, 1, run.err)
        self.assertEqual(ended(run)["gw"].word, "switched")

    def test_an_outside_in_check_that_never_ends_is_stopped(self):
        hanging = inventory(web_1={"checks": {"http": {"command": ["sleep", "60"]}}})
        fake = engine(
            "web-1",
            statuses=[
                answer(0, trial=trial("web-1", "awaiting-confirm", seconds_left=33)),
                rolled_back("web-1"),
            ],
        )
        started = time.monotonic()
        run = belay("deploy", "web-1", inventory=hanging, fixture=deploying(web_1=fake))
        self.assertEqual(run.code, 1, run.err)
        self.assertLess(time.monotonic() - started, 40)
        self.assertIn("did not end in time", run.out)

    def test_parallel_drives_hosts_of_a_wave_together(self):
        slow = {
            h: engine(h, statuses=["activating", "awaiting-confirm"])
            for h in ["web-1", "web-2"]
        }
        fixture = deploying(web_1=slow["web-1"], web_2=slow["web-2"])
        one = belay("deploy", "web-1", "web-2", fixture=fixture)
        self.assertEqual(one.code, 0, one.err)
        self.assertLess(
            index_of(one, is_engine("confirm", "web-1")),
            index_of(one, is_engine("start", "web-2")),
        )
        two = belay("deploy", "web-1", "web-2", "--parallel", "2", fixture=fixture)
        self.assertEqual(two.code, 0, two.err)
        self.assertLess(
            index_of(two, is_engine("start", "web-2")),
            index_of(two, is_engine("confirm", "web-1")),
        )


class Confirm(unittest.TestCase):
    def test_a_confirm_that_kept_the_system_running_only_needs_a_human(self):
        not_default = "canary runs but is not the boot default: the loader disagrees"
        fake = engine(
            "canary",
            # The connection breaks during the confirm; polling finds it confirmed.
            confirm={"exit": 255, "stderr": "Connection reset by peer"},
        )
        fake["status"]["confirm"] = [
            answer(
                4,
                trial=trial(
                    "canary",
                    "confirmed",
                    seconds_left=None,
                    confirm_exit=4,
                    message=not_default,
                ),
            )
        ]
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(ended(run)["canary"].word, "needs a human")
        self.assertIn("not the boot default", run.out)

    def test_no_confirm_once_the_timer_ran_low_during_the_proofs(self):
        def awaiting(left):
            return answer(
                0, trial=trial("canary", "awaiting-confirm", seconds_left=left)
            )

        fake = engine(
            "canary",
            statuses=[
                awaiting(45),
                # Read again right before the confirm, after the fresh login.
                awaiting(20),
                awaiting(20),
                rolled_back_cleanly("canary"),
            ],
        )
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(engine_calls(run, "confirm"), [])
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("less than 30 s", run.err)


def rolled_back_cleanly(host):
    rollback = {"clean": True, "exit": 0, "failed_units": []}
    return answer(
        1, trial=trial(host, "rolled-back", seconds_left=None, rollback=rollback)
    )


class Json(unittest.TestCase):
    def test_host_lines_then_a_summary(self):
        run = belay(
            "deploy", "--all", "--json", fixture=deploying(), settings=settings()
        )
        self.assertEqual(run.code, 0, run.err)
        lines = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual([line["type"] for line in lines], ["host"] * 4 + ["summary"])
        self.assertEqual([line["host"] for line in lines[:4]], ALL)
        self.assertEqual(lines[-1]["exit"], 0)
        self.assertEqual(lines[0]["new"], TOPLEVELS["canary"]["out"])


class Ask(unittest.TestCase):
    def test_ask_refuses_without_a_terminal_before_touching_anything(self):
        run = belay("deploy", "canary", "--ask", fixture=deploying())
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("--ask", run.err)
        self.assertEqual(run.calls, [])

    def test_what_was_approved_is_built(self):
        def evaluations(run):
            return len([argv for argv in run.nix("eval") if "drvPath" in argv[-1]])

        yes = [("Deploy canary?", "y\n")]
        run = on_terminal("deploy", "canary", "--ask", answers=yes, fixture=deploying())
        self.assertEqual(run.code, 0, run.out)
        self.assertEqual(evaluations(run), 1)

        # A hook may change the flake, so its system is evaluated again: here, to the same one.
        run = on_terminal(
            "deploy",
            "canary",
            "--ask",
            answers=yes,
            fixture=deploying(),
            settings=settings(beforeBuild={"10": hook("build")}),
        )
        self.assertEqual(run.code, 0, run.out)
        self.assertEqual(evaluations(run), 2)

    def test_a_no_changes_nothing(self):
        run = on_terminal(
            "deploy",
            "canary",
            "--ask",
            answers=[("Deploy canary?", "n\n")],
            fixture=deploying(),
        )
        self.assertEqual(run.code, 3, run.out)
        self.assertEqual(engine_calls(run), [])

    def test_systems_a_hook_changed_are_approved_again(self):
        # The hook gives the canary another system.
        change = (
            "import json, os; path = os.environ['STUB_TOPLEVELS'];"
            "systems = json.load(open(path)); systems['canary'] = systems['web-1'];"
            "json.dump(systems, open(path, 'w'))"
        )
        with tempfile.TemporaryDirectory() as folder:
            systems = Path(folder) / "toplevels.json"
            systems.write_text(json.dumps(TOPLEVELS))
            run = on_terminal(
                "deploy",
                "canary",
                "--ask",
                answers=[("Deploy canary?", "y\n"), ("Deploy them?", "n\n")],
                fixture=deploying(),
                settings=settings(beforeBuild={"10": ["python3", "-c", change]}),
                env={"STUB_TOPLEVELS": str(systems)},
            )
        self.assertEqual(run.code, 3, run.out)
        self.assertEqual(engine_calls(run), [])
        self.assertEqual(run.nix("build"), [])

    def test_ask_and_json_exclude_each_other(self):
        run = belay("deploy", "canary", "--ask", "--json")
        self.assertEqual(run.code, 2, run.err)
        self.assertIn("--ask", run.err)
        self.assertEqual(run.calls, [])


if __name__ == "__main__":
    unittest.main()
