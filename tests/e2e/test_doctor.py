"""End-to-end tests of `belay doctor`, against the stubs (harness.py)."""

import json
import time
import unittest

from harness import (
    awaiting_confirm,
    belay,
    ctrl_c,
    during,
    hosts,
    inventory,
    on_terminal,
    report,
)

MADE = 1798280220


def flake():
    """What `nix flake metadata` says about a flake on GitHub that locks a belay made at MADE."""
    locked = {
        "locked": {"lastModified": MADE},
        "original": {"type": "github", "owner": "o", "repo": "belay"},
    }
    return json.dumps(
        {
            "url": "github:o/r/abc",
            "resolved": {"type": "github", "owner": "o", "repo": "r"},
            "revision": "abc",
            "locks": {
                "root": "root",
                "nodes": {"root": {"inputs": {"belay": "belay"}}, "belay": locked},
            },
        }
    )


NEWEST = {"STUB_METADATA": flake(), "STUB_NEWEST": str(MADE)}


def fleet(**changes):
    """The fixture hosts, all on belay and ready."""
    ready = {
        "exit": 0,
        "report": report(
            boot={"protection": "oneshot", "resolved_from": "auto", "armed": False}
        ),
    }
    fixture = {name: {**host, "engine": ready} for name, host in hosts().items()}
    for name, change in changes.items():
        fixture[name.replace("_", "-")].update(change)
    return fixture


def stays_down(why):
    boot = {"protection": "none", "resolved_from": "auto", "armed": False}
    return {"exit": 0, "report": report(boot={**boot, "warnings": [why]})}


def by_host(run):
    lines = [json.loads(line) for line in run.out.splitlines()]
    return {line["host"]: line for line in lines if line["type"] == "doctor"}


def found(run, host):
    [finding] = by_host(run)[host]["findings"]
    return finding["check"], finding["level"], finding["message"]


class Doctor(unittest.TestCase):
    def test_all_fine_is_short_and_asks_for_no_password(self):
        run = on_terminal("doctor", fixture=fleet(), env=NEWEST)
        self.assertEqual(run.code, 0, run.out)
        report = run.out[run.out.index("✓ ready") :].splitlines()
        self.assertEqual(report[0], "✓ ready  canary, web-1, web-2, gw")
        self.assertRegex(report[1], r"^4 machines: 4 ready · ")
        self.assertTrue(report[2].startswith("checked: newest belay, login, "))
        self.assertFalse([call for call in run.calls if call["program"] == "pw"])
        for call in run.ssh():
            self.assertNotIn("--stdin", call["command"])
            self.assertFalse(call["stdin"])

    def test_problems_come_with_their_fix_and_hide_no_other_host(self):
        why = "no boot protection: extlinux has no one-time entry"
        fixture = fleet(
            canary={"engine": stays_down(why)},
            web_1={"unreachable": True},
            web_2={"holds": 600},
        )
        env = {**NEWEST, "STUB_NEWEST": str(MADE + 2 * 86400)}
        run = on_terminal("doctor", fixture=fixture, env=env)
        self.assertEqual(run.code, 1, run.out)
        for line in [
            "✓ ready       gw",
            "▲ ready       canary",
            "    a failed boot would stay down: extlinux has no one-time entry",
            "✗ not ready   web-1",
            "    cannot be reached over SSH: Connection refused",
            "    look: ssh -v web-1",
            "✗ not ready   web-2",
            "    nobody did what it asked above, so the login was not finished in 2m",
            "to go on without them: belay deploy canary gw",
        ]:
            self.assertIn(line, run.out.splitlines())
        self.assertIn("▲ this belay  ", run.out)
        self.assertIn("    fix: update the input `belay` of ", run.out)
        self.assertLess(
            run.out.index("https://login.example.net"), run.out.index("▲ this belay")
        )

    def test_a_login_that_is_approved_in_time_is_ready(self):
        run = belay("doctor", "web-2", fixture=fleet(web_2={"holds": 60}), env=NEWEST)
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("https://login.example.net", run.err)
        self.assertEqual(run.out.splitlines()[0], "web-2: ready")

    def test_a_missed_approval_is_named_also_when_another_address_refuses_the_key(self):
        fixture = fleet()
        fixture["slow"] = {**fixture["web-2"], "holds": 600}
        fixture["deny"] = {"denies": True}
        two = inventory(web_2={"addresses": ["slow", "deny"]})
        run = belay(
            "doctor", "web-2", "--json", inventory=two, fixture=fixture, env=NEWEST
        )
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("nobody did what it asked above", found(run, "web-2")[2])

    def test_a_host_that_asks_at_every_login_is_not_ready(self):
        fixture = fleet(web_2={"forgets": True}, canary={"forgets": True})
        run = belay("doctor", "web-2", "canary", "--json", fixture=fixture, env=NEWEST)
        self.assertEqual(run.code, 1, run.err)
        for host in ["web-2", "canary"]:
            check, level, message = found(run, host)
            self.assertEqual((check, level), ("login", "problem"))
            self.assertIn("at every login", message)

    def test_a_trial_and_refused_builds_are_problems_and_a_new_host_a_warning(self):
        fixture = fleet(
            canary={"engine": awaiting_confirm()},
            web_1={"trusted": False},
            web_2={"engine": None},
        )
        run = belay("doctor", "--json", fixture=fixture, env=NEWEST)
        self.assertEqual(run.code, 1, run.err)
        lines = by_host(run)
        self.assertEqual(
            {host: line["ready"] for host, line in lines.items()},
            {"canary": False, "web-1": False, "web-2": True, "gw": True},
        )
        fixes = {
            finding["check"]: finding["fix"] for finding in lines["canary"]["findings"]
        }
        self.assertIn(
            "belay confirm canary or belay rollback canary", fixes["open-trial"]
        )
        self.assertEqual(found(run, "web-1")[:2], ("builds", "problem"))
        self.assertEqual(found(run, "web-2")[:2], ("failed-boot", "warning"))
        self.assertEqual(lines["gw"]["findings"], [])

    def test_without_the_newest_belay_the_hosts_are_checked_all_the_same(self):
        env = {"STUB_METADATA": flake()}
        run = belay("doctor", "gw", fixture=fleet(), env=env)
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(
            run.out.splitlines()[:2],
            [
                "belay: this belay could not look up the newest one: Could not resolve hostname",
                "gw: ready",
            ],
        )

    def test_a_flake_without_the_input_does_not_claim_a_look_up(self):
        run = on_terminal("doctor", "gw", fixture=fleet())
        self.assertEqual(run.code, 0, run.out)
        self.assertIn("checked: login, ", run.out)

    def test_verbose_shows_every_check(self):
        engine = "/nix/store/e-belay-host-0.1.0"
        fixture = fleet(web_2={"engine_path": f"{engine}/bin/belay-host"})
        env = {**NEWEST, "STUB_ENGINES": json.dumps({"web-2": engine})}
        run = on_terminal("doctor", "web-2", "-v", fixture=fixture, env=env)
        self.assertEqual(run.code, 0, run.out)
        for line in [
            "  ✓ login        deploy@web-2",
            "  ✓ open trial   none",
            "  ✓ sudo         asks for a password; `sudo.passwordCommand` gives it at the deploy",
            "  ✓ belay        the one your flake locks",
            "  ✓ failed boot  goes back to the old system by itself (oneshot)",
        ]:
            self.assertIn(line, run.out.splitlines())
        self.assertIn("  ✓ builds       ", run.out)

    def test_mistakes_end_the_run_as_elsewhere(self):
        self.assertEqual(belay("doctor", "nope", fixture=fleet()).code, 2)
        self.assertEqual(belay("doctor", "--all").code, 2)
        failed = belay("doctor", env={"STUB_NIX_EXIT": "1"})
        self.assertEqual(failed.code, 1)
        self.assertIn("evaluation failed", failed.err)
        old = inventory(web_1={"unheardOf": 1})
        self.assertEqual(belay("doctor", inventory=old).code, 3)

    def test_an_error_does_not_wait_for_the_look_up(self):
        env = {**NEWEST, "STUB_NEWEST_DELAY": "20"}
        started = time.monotonic()
        run = belay("doctor", fixture=fleet(), settings={"unheardOf": 1}, env=env)
        self.assertEqual(run.code, 3, run.err)
        self.assertLess(time.monotonic() - started, 10)

    def test_ctrl_c_contacts_no_further_host(self):
        # All hosts answered the probe, and one that asks makes belay take them one by one.
        def second_login(calls):
            return any(call.get("command", [])[:1] == ["true"] for call in calls)

        fixture = fleet(canary={"forgets": True}, web_1={"asks": True})
        env = {**NEWEST, "STUB_NEWEST_DELAY": "20"}
        started = time.monotonic()
        run = during("doctor", when=second_login, act=ctrl_c, fixture=fixture, env=env)
        self.assertEqual(run.code, 130, run.err)
        self.assertLess(time.monotonic() - started, 10)
        self.assertFalse([c for c in run.ssh() if c["command"][:1] == ["sudo"]])
        self.assertEqual(run.out, "")

    def test_ctrl_c_ends_the_look_up(self):
        def checked(calls):
            # The last thing done on this host.
            return any("info" in call["argv"] for call in calls)

        def act(process):
            time.sleep(1)
            ctrl_c(process)

        env = {**NEWEST, "STUB_NEWEST_DELAY": "20"}
        started = time.monotonic()
        run = during("doctor", "web-1", when=checked, act=act, fixture=fleet(), env=env)
        self.assertEqual(run.code, 130, run.err)
        self.assertLess(time.monotonic() - started, 10)

    def test_a_refused_deploy_names_the_doctor_of_the_refused_hosts(self):
        fixture = fleet(
            web_1={"unreachable": True}, canary={"engine": awaiting_confirm()}
        )
        run = belay(
            "deploy", "--all", "--file", "x.nix", "--attr", "all", fixture=fixture
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertTrue(
            run.err.endswith(
                "  see: belay doctor canary web-1 --file x.nix --attr all\n"
            ),
            run.err,
        )
        # Doctor looks at the addresses of the flake, so it says nothing about this one.
        run = belay("deploy", "web-1", "--address", "web-1=deny", fixture=fixture)
        self.assertEqual(run.code, 3, run.err)
        self.assertNotIn("belay doctor", run.err)
