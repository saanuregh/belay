"""End-to-end tests of Ctrl-C and lost connections in a deploy, against the stubs and a fake engine
(harness.py)."""

import json
import os
import signal
import tempfile
import time
import unittest

from harness import (
    answer,
    belay,
    ctrl_c,
    ctrl_c_while_stalled,
    deploying,
    during,
    ended,
    engine,
    engine_calls,
    hook,
    is_engine,
    new,
    on_terminal,
    rolled_back,
    settings,
    trial,
)

ACTIVATING = engine("canary", statuses=["activating"])
API = {"name": "api", "unit": "a.service", "state": "pending", "message": "HTTP 503"}


def seen(verb):
    return lambda calls: any(is_engine(verb)(call) for call in calls)


class Interrupt(unittest.TestCase):
    def test_ctrl_c_ends_a_login_that_waits_for_an_approval(self):
        fixture = deploying(canary=ACTIVATING)
        fixture["canary"]["holds"] = 600
        run = during(
            "deploy",
            "canary",
            when=lambda calls: any(call["program"] == "ssh" for call in calls),
            act=ctrl_c,
            fixture=fixture,
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(len(run.ssh()), 1)
        self.assertNotIn("has not answered yet", run.err)

    def test_an_interrupt_rolls_back_trials_in_flight(self):
        run = during(
            "deploy",
            "canary",
            when=seen("status"),
            act=lambda process: process.send_signal(signal.SIGINT),
            fixture=deploying(canary=ACTIVATING),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(len(engine_calls(run, "rollback")), 1)
        self.assertEqual(
            ended(run)["canary"][:4], ("interrupted", "local", "old", "old")
        )
        self.assertIn("the host rolled back", run.out)

    def test_ctrl_c_in_the_terminal_lets_start_answer_then_rolls_back(self):
        started = answer(0, result="started", trial=trial("canary", "activating"))
        fake = engine("canary", start={**started, "delay": 3})
        run = during(
            "deploy",
            "canary",
            when=seen("start"),
            act=ctrl_c,
            fixture=deploying(canary=fake),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(len(engine_calls(run, "rollback")), 1)

    def test_an_unclean_rollback_after_ctrl_c_needs_a_human(self):
        fake = {**ACTIVATING, "rollback": rolled_back("canary", clean=False)}
        run = during(
            "deploy",
            "canary",
            when=seen("status"),
            act=ctrl_c,
            fixture=deploying(canary=fake),
        )
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(ended(run)["canary"].word, "needs a human")
        self.assertIn("did not finish cleanly", run.out)

    def test_no_change_starts_after_ctrl_c(self):
        # The first `start` finds that a reboot is needed; staging would be the next change.
        needs_reboot = {**answer(100, result="needs-reboot"), "delay": 2}
        fake = engine("canary", start=[needs_reboot, answer(0)])
        run = during(
            "deploy",
            "canary",
            when=seen("start"),
            act=ctrl_c,
            fixture=deploying(canary=fake),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(len(engine_calls(run, "start")), 1)
        self.assertEqual(ended(run)["canary"].word, "skipped")

        # The signal reaches belay alone, and the hook ends well only after it.
        patient = "trap 'sleep 1; exit 0' TERM; sleep 30 & wait"

        def terminate_during_the_hook(process):
            time.sleep(1)
            process.send_signal(signal.SIGTERM)

        run = during(
            "deploy",
            "canary",
            when=lambda calls: any("copy" in call["argv"] for call in calls),
            act=terminate_during_the_hook,
            fixture=deploying(),
            settings=settings(beforeActivate={"slow": ["sh", "-c", patient]}),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(engine_calls(run, "start"), [])

    def test_the_hooks_after_a_terminated_run_still_run_to_their_end(self):
        run = during(
            "deploy",
            "canary",
            when=seen("status"),
            act=lambda process: process.send_signal(signal.SIGTERM),
            fixture=deploying(canary=ACTIVATING),
            settings=settings(
                afterHost={"10": hook("window", "--sleep", "1")},
                afterRun={"10": hook("end", "--sleep", "1")},
            ),
        )
        self.assertEqual(run.code, 130, run.err)
        points = [call["point"] for call in run.calls if call["program"] == "hook"]
        self.assertEqual(points, ["afterHost", "afterRun"], run.err)
        self.assertNotIn("signal", run.err)

    def test_no_hook_before_a_change_starts_after_sigterm(self):
        run = during(
            "deploy",
            "canary",
            when=lambda calls: any("copy" in call["argv"] for call in calls),
            act=lambda process: (
                time.sleep(1),
                process.send_signal(signal.SIGTERM),
            ),
            fixture=deploying(),
            settings=settings(
                beforeActivate={
                    "10": ["sh", "-c", "trap 'exit 0' TERM; sleep 30 & wait"],
                    "20": hook("next"),
                }
            ),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual([c for c in run.calls if c["program"] == "hook"], [])
        # Nothing about the host needs fixing.
        self.assertEqual(ended(run)["canary"][0], "skipped")

    def test_ctrl_c_ends_a_build_on_a_host_and_is_no_failed_build(self):
        fixture = deploying()
        fixture["gw.tail.example.net"]["build_delay"] = 30
        started = time.monotonic()
        run = during(
            "deploy",
            "gw",
            when=lambda calls: any(
                call["program"] == "ssh" and "build" in call["command"]
                for call in calls
            ),
            act=ctrl_c,
            fixture=fixture,
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertLess(time.monotonic() - started, 20)
        self.assertEqual(ended(run)["gw"].word, "skipped", run.out)

    def test_a_closed_terminal_rolls_back_and_leaves_no_files(self):
        with tempfile.TemporaryDirectory() as folder:
            run = during(
                "deploy",
                "canary",
                when=seen("status"),
                act=lambda process: os.killpg(process.pid, signal.SIGHUP),
                fixture=deploying(canary=ACTIVATING),
                env={"TMPDIR": folder},
            )
            self.assertEqual(os.listdir(folder), [])
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(len(engine_calls(run, "rollback")), 1)

    def test_a_reader_of_stderr_that_leaves_does_not_end_the_deploy(self):
        reader, writer = os.pipe()
        started = answer(0, result="started", trial=trial("canary", "activating"))

        def leave(_process):
            os.close(reader)
            os.close(writer)

        run = during(
            "deploy",
            "canary",
            when=seen("start"),
            act=leave,
            stderr=writer,
            fixture=deploying(canary=engine("canary", start={**started, "delay": 1})),
        )
        self.assertEqual(run.code, 0, run.out)
        self.assertEqual(len(engine_calls(run, "confirm")), 1)

    def test_a_terminated_run_ends_its_hook(self):
        started = time.monotonic()
        run = during(
            "deploy",
            "canary",
            when=lambda calls: any("copy" in call["argv"] for call in calls),
            act=lambda process: (
                time.sleep(1),
                process.send_signal(signal.SIGTERM),
            ),
            fixture=deploying(),
            settings=settings(beforeActivate={"slow": ["sleep", "60"]}),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertLess(time.monotonic() - started, 40)


# A rollback that takes longer than anyone wants to wait.
SLOW_ROLLBACK = {**ACTIVATING, "rollback": {**rolled_back("canary"), "delay": 12}}


def ctrl_c_twice(after):
    def act(process):
        ctrl_c(process)
        time.sleep(after)
        ctrl_c(process)

    return act


class SecondInterrupt(unittest.TestCase):
    def leave(self, *args, act=None, **options):
        started = time.monotonic()
        with tempfile.TemporaryDirectory() as folder:
            run = during(
                "deploy",
                *args,
                when=seen("status"),
                act=act or ctrl_c_twice(after=1.5),
                env={"TMPDIR": folder},
                **options,
            )
            self.assertEqual(os.listdir(folder), [])
        self.assertLess(time.monotonic() - started, 9, run.err)
        return run

    def test_a_second_ctrl_c_leaves_at_once_and_names_who_is_not_decided(self):
        run = self.leave("canary", fixture=deploying(canary=SLOW_ROLLBACK))
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(len(engine_calls(run, "rollback")), 1)
        self.assertIn("Ctrl-C again", run.err)
        self.assertIn("1 host is not decided yet", run.err)
        self.assertRegex(
            run.err,
            r"canary: told to roll back; if that did not reach it, its own timer does in about 1m 5\ds",
        )
        self.assertIn("see: belay status canary -v", run.err)

    def test_json_ends_with_the_error(self):
        run = self.leave("canary", "--json", fixture=deploying(canary=SLOW_ROLLBACK))
        self.assertEqual(run.code, 130, run.err)
        last = json.loads(run.out.splitlines()[-1])
        self.assertEqual((last["type"], last["exit"]), ("error", 130))
        self.assertIn("canary: told to roll back", last["message"])

    def test_a_host_whose_start_is_under_way_may_run_a_trial(self):
        started = answer(0, result="started", trial=trial("canary", "activating"))
        run = during(
            "deploy",
            "canary",
            when=seen("start"),
            act=ctrl_c_twice(after=1.5),
            fixture=deploying(canary=engine("canary", start={**started, "delay": 12})),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(engine_calls(run, "rollback"), [])
        self.assertIn("canary: may run a trial, which its own timer undoes", run.err)

    def test_a_host_that_did_not_answer_the_rollback_is_not_decided(self):
        def on_trial(host, rollback):
            return {**engine(host, statuses=["activating"]), "rollback": rollback}

        run = self.leave(
            "web-1",
            "web-2",
            "--parallel",
            "2",
            fixture=deploying(
                web_1=on_trial("web-1", {"exit": 255, "stderr": "Connection reset"}),
                web_2=on_trial("web-2", {**rolled_back("web-2"), "delay": 12}),
            ),
            act=ctrl_c_twice(after=2.5),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertIn("2 hosts are not decided yet", run.err)
        self.assertIn("see: belay status web-1 web-2 -v", run.err)

    def test_a_host_that_needed_a_human_before_still_does(self):
        slow = {**rolled_back("web-1"), "delay": 12}
        run = during(
            "deploy",
            "canary",
            "web-1",
            "--keep-going",
            when=lambda calls: any(
                is_engine("status")(call) and new("web-1") in str(call["command"])
                for call in calls
            ),
            act=ctrl_c_twice(after=1.5),
            fixture=deploying(
                canary=engine("canary", statuses=[rolled_back("canary", clean=False)]),
                web_1={**engine("web-1", statuses=["activating"]), "rollback": slow},
            ),
        )
        self.assertEqual(run.code, 4, run.err)
        self.assertIn("canary: needs a human", run.err)

    def test_a_double_press_is_one_ctrl_c(self):
        fake = {**ACTIVATING, "rollback": {**rolled_back("canary"), "delay": 3}}
        run = during(
            "deploy",
            "canary",
            when=seen("status"),
            act=ctrl_c_twice(after=0.2),
            fixture=deploying(canary=fake),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertIn("the host rolled back", run.out)

    def test_a_terminal_keeps_the_rows_and_gets_its_cursor_back(self):
        run = on_terminal(
            "deploy",
            "canary",
            answers=[("activating", "\x03"), ("Ctrl-C again", "\x03", 1.5)],
            fixture=deploying(canary=SLOW_ROLLBACK),
        )
        self.assertEqual(run.code, 130, run.out)
        self.assertIn("canary: told to roll back", run.out)
        self.assertGreater(run.raw.rfind("\x1b[?25h"), run.raw.rfind("\x1b[?25l"))

    def test_a_terminal_that_takes_no_output_does_not_hold_it(self):
        run = on_terminal(
            "deploy",
            "canary",
            answers=[
                ("activating", "\x03"),
                ("Ctrl-C again", ctrl_c_while_stalled, 1.5),
            ],
            fixture=deploying(canary=SLOW_ROLLBACK),
        )
        self.assertEqual(run.code, 130, run.out)

    def test_a_host_is_told_though_the_terminal_takes_no_line(self):
        def ctrl_c_twice_while_stalled(terminal):
            ctrl_c_while_stalled(terminal)
            time.sleep(2.5)
            os.write(terminal, b"\x03")

        run = on_terminal(
            "deploy",
            "canary",
            answers=[("not passing yet", ctrl_c_twice_while_stalled)],
            env={"CLX_NO_PROGRESS": "1"},
            fixture=deploying(
                canary={
                    **engine(
                        "canary",
                        statuses=[
                            answer(75, trial=trial("canary", "checking", checks=[API]))
                        ],
                    ),
                    "rollback": SLOW_ROLLBACK["rollback"],
                }
            ),
        )
        self.assertEqual(run.code, 130, run.out)
        self.assertEqual(len(engine_calls(run, "rollback")), 1)


class LostContact(unittest.TestCase):
    def test_a_host_belay_lost_is_not_said_to_run_anything(self):
        fake = engine("canary", start={"exit": 255, "stderr": "Connection reset"})
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(
            ended(run)["canary"][:4],
            ("needs a human", "local", "unknown", "unknown"),
        )


if __name__ == "__main__":
    unittest.main()
