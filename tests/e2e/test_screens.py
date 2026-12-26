"""End-to-end tests of what belay draws on a terminal, against the stubs (harness.py)."""

import json
import unittest

from harness import (
    answer,
    belay,
    deploying,
    engine,
    hosts,
    on_terminal,
    trial,
)

ENTER, LEAVE = "\x1b[?1049h", "\x1b[?1049l"


def rolls_back(host):
    checks = [
        {
            "name": "api",
            "unit": "belay-check-api.service",
            "state": "failed",
            "message": "HTTP 503",
        }
    ]
    return answer(
        1,
        boot_default="/nix/store/r",
        trial=trial(
            host,
            "rolled-back",
            seconds_left=None,
            checks=checks,
            rollback={"clean": True, "exit": 0, "failed_units": []},
        ),
    )


class Deploy(unittest.TestCase):
    def test_the_report_says_what_failed_why_and_what_to_run(self):
        fake = engine("web-1", statuses=[rolls_back("web-1")])
        run = on_terminal(
            "deploy",
            "canary",
            "web-1",
            "gw",
            "--restart",
            "never",
            size=(40, 60),
            fixture=deploying(web_1=fake),
        )
        self.assertEqual(run.code, 1, run.out)
        look = (
            "belay exec web-1 --sudo -- journalctl -b -u belay-check-api.service -n 50"
        )
        report = run.out[run.out.index("✓ switched     canary") :]
        lines = [line.rstrip() for line in report.splitlines()]
        self.assertEqual(
            lines[:-2],
            [
                "✓ switched     canary",
                "– skipped      gw",
                "    wave 0 failed; nothing changed",
                "✗ rolled back  web-1",
                "    check api: HTTP 503",
                "    runs the old system and boots it next; data changed",
                "    during the trial stays",
                f"    look: {look}",
            ],
        )
        self.assertRegex(
            lines[-2], r"^3 hosts: 1 switched, 1 skipped, 1 rolled back · "
        )
        self.assertEqual(
            lines[-1], "after the fix: belay deploy web-1 gw --restart never"
        )

    def test_a_slow_step_and_the_hosts_each_get_their_live_rows(self):
        slow = {**hosts()["canary"]["engine"], "delay": 1}
        fixture = deploying()
        for host in ("canary", "web-1"):
            fixture[host]["engine"] = slow
        run = on_terminal(
            "deploy", "canary", "web-1", "--restart", "never", fixture=fixture
        )
        self.assertEqual(run.code, 0, run.out)
        self.assertIn("contacting hosts", run.out)
        self.assertIn("Ctrl-C rolls back what is on trial", run.out)
        self.assertNotIn("panicked", run.out)


class Watch(unittest.TestCase):
    def test_it_draws_on_a_screen_of_its_own_and_leaves_the_last_table(self):
        run = on_terminal(
            "status",
            "--watch",
            "gw",
            "web-2",
            answers=[("Ctrl-C stops", "\x03")],
            fixture=hosts(web_2={"unreachable": True}),
        )
        self.assertEqual(run.code, 130, run.out)
        self.assertEqual(run.raw.count(ENTER), 1)
        drawn, left = run.raw.split(LEAVE)
        self.assertIn("web-2", drawn)
        self.assertIn("unreachable: Connection refused", left)
        self.assertNotIn("\x1b[2J", run.raw)


class Errors(unittest.TestCase):
    def test_the_last_json_line_of_a_run_that_failed_is_the_error(self):
        run = belay("deploy", "wbe-1", "--json")
        self.assertEqual(run.code, 2)
        [line] = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual((line["type"], line["exit"]), ("error", 2))
        self.assertIn("wbe-1", line["message"])
        self.assertEqual(line["hint"], "did you mean `web-1`?")


if __name__ == "__main__":
    unittest.main()
