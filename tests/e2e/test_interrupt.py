"""End-to-end tests of Ctrl-C and lost connections in a deploy, against the stubs and a fake engine
(harness.py)."""

import os
import signal
import tempfile
import time
import unittest

from harness import (
    answer,
    belay,
    ctrl_c,
    deploying,
    during,
    ended,
    engine,
    engine_calls,
    hook,
    is_engine,
    rolled_back,
    settings,
    trial,
)

ACTIVATING = engine("canary", statuses=["activating"])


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
