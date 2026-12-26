"""End-to-end tests of Ctrl-C and lost connections in a deploy, against the stubs and a fake engine
(harness.py)."""

import signal
import time
import unittest

from harness import (
    answer,
    belay,
    ctrl_c,
    deploying,
    during,
    engine,
    engine_calls,
    hook,
    hook_calls,
    is_engine,
    rolled_back,
    settings,
    summary,
    trial,
)

ACTIVATING = engine("canary", statuses=["activating"])


def seen(verb):
    return lambda calls: any(is_engine(verb)(call) for call in calls)


class Interrupt(unittest.TestCase):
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
        self.assertEqual(summary(run)["canary"][2:], ["interrupted", "-", "old", "old"])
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
        self.assertEqual(summary(run)["canary"][2], "needs-human")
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
        self.assertEqual(summary(run)["canary"][2], "skipped")

        # The signal reaches belay alone, and the hook ends well after it.
        def terminate_during_the_hook(process):
            time.sleep(1)
            process.send_signal(signal.SIGTERM)

        run = during(
            "deploy",
            "canary",
            when=lambda calls: any("copy" in call["argv"] for call in calls),
            act=terminate_during_the_hook,
            fixture=deploying(),
            settings=settings(beforeActivate={"slow": hook("slow", "--sleep", "3")}),
        )
        self.assertEqual(run.code, 130, run.err)
        self.assertEqual(len(hook_calls(run, "beforeActivate")), 1)
        self.assertEqual(engine_calls(run, "start"), [])


class LostContact(unittest.TestCase):
    def test_a_host_belay_lost_is_not_said_to_run_anything(self):
        fake = engine("canary", start={"exit": 255, "stderr": "Connection reset"})
        run = belay("deploy", "canary", fixture=deploying(canary=fake))
        self.assertEqual(run.code, 4, run.err)
        self.assertEqual(
            summary(run)["canary"][2:], ["needs-human", "-", "unknown", "unknown"]
        )


if __name__ == "__main__":
    unittest.main()
