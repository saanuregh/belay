"""End-to-end tests of the wait for the health checks that do not decide a trial (`required = false`),
against the stubs and a fake engine (harness.py)."""

import signal
import subprocess
import time
import unittest

from harness import (
    BELAY,
    answer,
    belay,
    calls_in,
    deploying,
    ended,
    engine,
    engine_calls,
    inventory,
    new,
    on_terminal,
    prepared,
    repository,
)

KERNEL = {"needed": True, "reasons": [{"kind": "kernel"}]}
STAGED = {"protection": "oneshot", "armed": True, "staged": new("web-1")}


def waiting(*hosts, timeout=300):
    """The fixture inventory, where `hosts` have a check that is not required."""
    evaluated = inventory()
    for host in hosts:
        evaluated[host]["optionalChecks"] = True
        evaluated[host]["bootCheckTimeout"] = timeout
    return evaluated


def checked(code, **states):
    """An answer of `belay-host check`: a message for each check that does not pass, else None."""
    return answer(
        code,
        checks=[
            {
                "name": name,
                "unit": f"belay-check-{name}.service",
                "state": "pending" if message else "passed",
                **({"message": message} if message else {}),
            }
            for name, message in states.items()
        ],
    )


HEALTHY = checked(0, app=None, drive=None)
DOWN = checked(75, app=None, drive="curl: (22) error: 502")
BUSY = answer(3, result="busy", refusal={"reason": "busy", "output": "a trial"})


class Deploy(unittest.TestCase):
    def test_waits_until_the_checks_pass(self):
        fake = engine("web-1", check=[BUSY, DOWN, HEALTHY])
        run = belay(
            "deploy",
            "web-1",
            fixture=deploying(web_1=fake),
            inventory=waiting("web-1"),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(len(engine_calls(run, "check")), 3)
        self.assertIn("web-1: waiting up to 5m", run.err)
        self.assertIn("drive: curl: (22) error: 502", run.err)
        self.assertIn("web-1: all checks pass after", run.err)
        self.assertNotIn("not passing", run.out)
        self.assertEqual(ended(run)["web-1"].word, "switched")

    def test_a_terminal_shows_each_check_on_its_own_line(self):
        down = checked(
            75,
            app=None,
            drive="belay-check-drive.service ended with exit-code: curl: (22) error: 502",
            samba="samba-smbd.service is inactive (dead)",
        )
        run = on_terminal(
            "deploy",
            "web-1",
            fixture=deploying(web_1=engine("web-1", check=[down, HEALTHY])),
            inventory=waiting("web-1"),
        )
        self.assertEqual(run.code, 0, run.out)
        self.assertIn("web-1 waiting up to 5m for 2 checks", run.out)
        self.assertRegex(run.out, r"\n    drive      curl: \(22\) error: 502 *\n")
        self.assertRegex(run.out, r"\n    samba      samba-smbd.service is inactive")
        self.assertRegex(run.out, r"waiting for 2 checks · \d+s of 5m · drive, samba")
        self.assertRegex(run.out, r"✓ web-1 all checks pass · \d+s")

    def test_a_check_that_stays_down_is_a_warning_and_later_waves_go_on(self):
        fake = engine("canary", check=DOWN)
        run = belay(
            "deploy",
            "canary",
            "web-1",
            fixture=deploying(canary=fake),
            inventory=waiting("canary", timeout=1),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertIn(
            "canary: switched; not passing after 1s: drive: curl: (22) error: 502",
            run.out,
        )
        self.assertEqual(ended(run)["canary"].word, "switched")
        self.assertEqual(ended(run)["web-1"].word, "switched")

    def test_a_host_without_such_checks_is_not_asked(self):
        run = belay("deploy", "web-1", fixture=deploying(), inventory=waiting())
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(engine_calls(run, "check"), [])

    def test_a_kept_system_that_owes_a_restart_is_waited_for(self):
        fake = engine("web-1", restart=KERNEL, boot=STAGED, check=DOWN)
        run = belay(
            "deploy",
            "web-1",
            "--restart",
            "never",
            fixture=deploying(web_1=fake),
            inventory=waiting("web-1", timeout=1),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(ended(run)["web-1"].word, "restart needed")
        self.assertIn("not passing after 1s: drive", run.out)

    def test_a_system_kept_for_the_next_boot_is_not_waited_for(self):
        fake = engine("web-1", start=answer(0, restart=KERNEL, boot=STAGED), check=DOWN)
        run = belay(
            "deploy",
            "web-1",
            "--goal",
            "boot",
            fixture=deploying(web_1=fake),
            inventory=waiting("web-1", timeout=1),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(engine_calls(run, "check"), [])

    def test_an_engine_that_does_not_report_its_checks_is_not_waited_for(self):
        fake = engine("web-1", check=answer(75))
        run = belay(
            "deploy",
            "web-1",
            fixture=deploying(web_1=fake),
            inventory=waiting("web-1"),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(len(engine_calls(run, "check")), 1)
        self.assertNotIn("not passing", run.out)

    def test_ctrl_c_keeps_the_host_and_skips_later_waves(self):
        fixture = deploying(canary=engine("canary", check=DOWN))
        with prepared(fixture=fixture, inventory=waiting("canary")) as (env, log):
            process = subprocess.Popen(
                [BELAY, "deploy", "canary", "web-1"],
                env=env,
                cwd=repository(log),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            deadline = time.monotonic() + 60
            while not any("check" in call.get("command", []) for call in calls_in(log)):
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.1)
            process.send_signal(signal.SIGINT)
            out, err = process.communicate(timeout=60)
            calls = calls_in(log)
        self.assertEqual(process.returncode, 130, err)
        self.assertFalse(any("rollback" in c.get("command", []) for c in calls), err)
        self.assertIn("canary: switched", out)
        self.assertIn("web-1: skipped", out)


class Restart(unittest.TestCase):
    def test_belay_restart_waits_after_the_boot_check(self):
        fixture = deploying()
        fixture["web-1"]["engine"] = answer(0, restart=KERNEL, boot=STAGED)
        fake = fixture["web-1"]["trial"]
        fake["restart"] = answer(0, boot=STAGED)
        fake["status"]["restart"] = [
            answer(0, boot_id="b2", booted=new("web-1"), boot_check={"state": "passed"})
        ]
        fake["check"] = DOWN
        run = belay(
            "restart",
            "web-1",
            fixture=fixture,
            inventory=waiting("web-1", timeout=1),
        )
        self.assertEqual(run.code, 0, run.out + run.err)
        self.assertIn("web-1: restarted", run.out)
        self.assertIn("not passing after 1s: drive", run.out)
