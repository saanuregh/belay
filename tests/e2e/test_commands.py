"""End-to-end tests of `belay status`, `confirm`, `rollback`, `restart` and `exec` outside a
deploy, against the stubs and a fake engine (harness.py)."""

import json
import unittest

from harness import (
    TRIAL_ID,
    answer,
    belay,
    deploying,
    engine_calls,
    hosts,
    inventory,
    new,
    rolled_back,
    trial,
)


def pending(host, address=None):
    """The fixture hosts, with a trial on `host` that awaits its confirm."""
    fixture = deploying()
    fixture[address or host]["engine"] = answer(
        0, trial=trial(host, "awaiting-confirm")
    )
    return fixture


def sudo_calls(run):
    return [c for c in run.ssh() if c["command"][:1] == ["sudo"]]


class Status(unittest.TestCase):
    def test_reports_each_host_without_sudo(self):
        fixture = pending("canary")
        run = belay("status", "canary", "web-1", "gw", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        lines = run.out.splitlines()
        self.assertEqual(lines[0], "host    runs          next boot  restart  notes")
        self.assertEqual(
            [line.split()[0] for line in lines[1:]], ["canary", "web-1", "gw"]
        )
        self.assertIn("on trial: waiting for confirm · rolls back in 2m 00s", lines[1])
        self.assertIn("not on belay yet", lines[2])
        self.assertNotIn(TRIAL_ID, run.out)
        self.assertEqual(sudo_calls(run), [])
        self.assertEqual(run.argv("pw"), [])
        self.assertEqual(run.nix("copy"), [])

    def test_without_a_host_it_shows_every_one_in_wave_order(self):
        run = belay("status", "--json")
        self.assertEqual(run.code, 0, run.err)
        hosts_shown = [json.loads(line)["host"] for line in run.out.splitlines()]
        self.assertEqual(hosts_shown, ["canary", "web-1", "web-2", "gw"])
        for selector in ("web-*", "@web"):
            run = belay("status", selector)
            names = [line.split()[0] for line in run.out.splitlines()[1:]]
            self.assertEqual(names, ["web-1", "web-2"], run.err)

    def test_only_one_host_at_a_time_may_ask(self):
        def unattended(*args):
            calls = belay("status", *args).ssh()
            return {"BatchMode=yes" in call["options"] for call in calls}

        self.assertEqual(unattended(), {True})
        self.assertEqual(unattended("gw"), {False})

    def test_verbose_adds_the_trial_and_the_boot_protection(self):
        run = belay("status", "canary", "-v", fixture=pending("canary"))
        self.assertIn(TRIAL_ID, run.out)
        self.assertIn(new("canary"), run.out)
        run = belay("status", "canary", "-v")
        self.assertRegex(run.out, "boot protection +oneshot")

    def test_a_failed_evaluation_fails_without_this_machine(self):
        run = belay("status", env={"STUB_NIX_EXIT": "1"})
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("stub evaluation failed", run.err)
        self.assertEqual(run.out, "")

    def test_json_lines_carry_the_engine_report(self):
        run = belay("status", "canary", "--json", fixture=pending("canary"))
        self.assertEqual(run.code, 0, run.err)
        [line] = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual(line["type"], "status")
        self.assertEqual(line["host"], "canary")
        self.assertEqual(line["report"]["trial"]["phase"], "awaiting-confirm")

    def test_reads_the_status_at_the_next_address(self):
        fixture = hosts()
        fixture["192.168.1.1"] = fixture["gw.tail.example.net"]
        fixture["gw.tail.example.net"] = {"unreachable": True}
        run = belay("status", "gw", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(
            [call["address"] for call in run.ssh()],
            ["gw.tail.example.net", "192.168.1.1"],
        )

    def test_an_unreachable_host_fails_the_status_and_hides_no_other(self):
        run = belay("status", fixture=hosts(web_2={"unreachable": True}))
        self.assertEqual(run.code, 1, run.err)
        lines = {line.split()[0]: line for line in run.out.splitlines()}
        self.assertTrue(
            lines["web-2"].endswith("unreachable: Connection refused"), run.out
        )
        self.assertIn("gw", lines)


class Confirm(unittest.TestCase):
    def test_confirms_after_a_fresh_login_and_the_outside_in_checks(self):
        checked = inventory(
            web_1={"checks": {"http": {"command": ["check", "http", "{host}"]}}}
        )
        run = belay("confirm", "web-1", inventory=checked, fixture=pending("web-1"))
        self.assertEqual(run.code, 0, run.err)
        [(address, _, command, call)] = engine_calls(run, "confirm")
        self.assertEqual(address, "web-1")
        self.assertEqual(
            command,
            [f"{new('web-1')}/bin/belay-host", "confirm", "--id", TRIAL_ID, "--json"],
        )
        self.assertIn("ControlPath=none", call["options"])
        self.assertEqual(call["stdin"], "pw-web-1\n")
        checks = [c for c in run.calls if c["program"] == "check"]
        self.assertEqual([c["argv"] for c in checks], [["http", "web-1"]])
        self.assertLess(run.calls.index(checks[0]), run.calls.index(call))
        self.assertIn("kept", run.out)

    def test_json_prints_structured_confirm(self):
        run = belay("confirm", "web-1", "--json", fixture=pending("web-1"))
        self.assertEqual(run.code, 0, run.err)
        [line] = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual(line["type"], "confirm")
        self.assertEqual(line["host"], "web-1")
        self.assertEqual(line["outcome"], "done")

    def test_a_failing_check_refuses_the_confirm(self):
        checked = inventory(
            web_1={"checks": {"http": {"command": ["check", "http", "{host}"]}}}
        )
        run = belay(
            "confirm",
            "web-1",
            inventory=checked,
            fixture=pending("web-1"),
            env={"STUB_CHECK_FAIL": "web-1"},
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertEqual(engine_calls(run, "confirm"), [])
        self.assertIn("does not answer from outside", run.err)

    def test_the_address_option_picks_the_connection(self):
        fixture = pending("gw", "gw.tail.example.net")
        fixture["192.168.1.1"] = fixture["gw.tail.example.net"]
        run = belay("confirm", "gw", "--address", "192.168.1.1", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual({c["address"] for c in run.ssh()}, {"192.168.1.1"})

    def test_a_confirm_without_an_answer_is_looked_into(self):
        def confirm(*after):
            fixture = pending("web-1")
            fake = fixture["web-1"]["trial"]
            fake["confirm"] = {"exit": 255, "stderr": "Connection reset"}
            fake["status"]["confirm"] = list(after)
            return belay("confirm", "web-1", fixture=fixture)

        run = confirm(answer(0, trial=trial("web-1", "confirmed", seconds_left=None)))
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("web-1: kept", run.out)
        run = confirm(answer(0, trial=trial("web-1", "awaiting-confirm")))
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("not confirmed", run.err)

    def test_a_host_that_forgot_the_trial_is_not_silent(self):
        fixture = pending("web-1")
        fake = fixture["web-1"]["trial"]
        fake["confirm"] = {"exit": 255, "stderr": "Connection reset"}
        fake["status"]["confirm"] = [answer(0, boot_id="b2")]
        run = belay("confirm", "web-1", fixture=fixture)
        self.assertEqual(run.code, 4, run.err)
        self.assertIn("is gone from the host", run.out)

    def test_nothing_to_confirm_is_refused(self):
        fixture = deploying()
        fixture["web-1"]["engine"] = answer(0)
        run = belay("confirm", "web-1", fixture=fixture)
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("no trial", run.err)
        self.assertEqual(engine_calls(run, "confirm"), [])


class Rollback(unittest.TestCase):
    def test_rolls_back_the_pending_trial(self):
        run = belay("rollback", "web-1", fixture=pending("web-1"))
        self.assertEqual(run.code, 0, run.err)
        [(_, _, command, call)] = engine_calls(run, "rollback")
        self.assertEqual(command[0], f"{new('web-1')}/bin/belay-host")
        self.assertIn("ControlPath=none", call["options"])
        self.assertIn("rolled back; runs the old system", run.out)

    def test_a_degraded_rollback_needs_a_human(self):
        fixture = pending("web-1")
        fixture["web-1"]["trial"]["rollback"] = rolled_back("web-1", clean=False)
        run = belay("rollback", "web-1", fixture=fixture)
        self.assertEqual(run.code, 4, run.err)

    def test_json_prints_structured_rollback(self):
        run = belay("rollback", "web-1", "--json", fixture=pending("web-1"))
        self.assertEqual(run.code, 0, run.err)
        [line] = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual(line["type"], "rollback")
        self.assertEqual(line["host"], "web-1")
        self.assertTrue(line["clean"])


class Exec(unittest.TestCase):
    def test_runs_on_each_host_with_sudo(self):
        run = belay(
            "exec", "web-1", "gw", "--sudo", "--", "echo", "hi", fixture=hosts()
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(run.out, "hi\nhi\n")
        [web] = [
            c
            for c in run.ssh()
            if c["command"][-2:] == ["echo", "hi"] and c["address"] == "web-1"
        ]
        self.assertEqual(
            web["command"][:7],
            ["sudo", "-k", "--prompt=", "--stdin", "--", "env", "--"],
        )
        self.assertEqual(web["stdin"], "pw-web-1\n")
        self.assertEqual(len(run.nix("eval")), 1)
        self.assertEqual(run.nix("copy"), [])

    def test_passes_the_exit_status_through_without_sudo(self):
        run = belay("exec", "web-2", "--", "fail", "5", fixture=hosts())
        self.assertEqual(run.code, 5, run.err)
        self.assertEqual(sudo_calls(run), [])
        self.assertEqual(run.argv("pw"), [])
        self.assertIn("failing on purpose", run.err)
        self.assertNotIn("▸", run.err)

    def test_names_each_of_several_hosts_beside_the_output(self):
        run = belay("exec", "web-1", "web-2", "--", "fail", "5", fixture=hosts())
        self.assertEqual(run.code, 5, run.err)
        self.assertEqual(run.out, "")
        said = [line for line in run.err.splitlines() if "web-" in line]
        self.assertEqual(
            said, ["▸ web-1", "✗ web-1 exited 5", "▸ web-2", "✗ web-2 exited 5"]
        )


class Check(unittest.TestCase):
    def test_runs_checks_on_selected_hosts_and_supports_json(self):
        fixture = deploying()
        fixture["web-1"]["engine"] = answer(0)
        fixture["web-2"]["engine"] = answer(0)
        fixture["web-1"]["trial"]["check"] = answer(
            0,
            checks=[
                {
                    "name": "web",
                    "unit": "nginx.service",
                    "state": "passed",
                }
            ],
        )
        fixture["web-2"]["trial"]["check"] = answer(
            75,
            checks=[
                {
                    "name": "web",
                    "unit": "nginx.service",
                    "state": "passed",
                },
                {
                    "name": "api",
                    "unit": "belay-check-api.service",
                    "state": "pending",
                    "message": "503 Service Unavailable",
                },
            ],
        )
        run = belay("check", "web-1", "web-2", fixture=fixture)
        self.assertEqual(run.code, 75, run.err)
        self.assertIn("web-1  (1/1 passed)", run.out)
        self.assertIn("web-2  (1/2 passed)", run.out)
        self.assertIn("503 Service Unavailable", run.out)

        as_json = belay("check", "web-1", "--json", fixture=fixture)
        self.assertEqual(as_json.code, 0, as_json.err)
        [line] = [json.loads(line) for line in as_json.out.splitlines()]
        self.assertEqual(line["type"], "check")
        self.assertEqual(line["host"], "web-1")
        self.assertEqual(line["exit"], 0)
        self.assertEqual(line["checks"][0]["name"], "web")

    def test_a_check_without_a_report_has_its_json_line(self):
        fixture = deploying()
        fixture["web-1"]["engine"] = answer(0)
        fixture["web-1"]["trial"]["check"] = {"exit": 1, "stderr": "sudo: no"}
        run = belay("check", "web-1", "--json", fixture=fixture)
        self.assertEqual(run.code, 4, run.err)
        [line] = [json.loads(line) for line in run.out.splitlines()]
        self.assertEqual((line["type"], line["host"]), ("check", "web-1"))
        self.assertIn("no report", line["error"])

    def test_refuses_host_without_engine(self):
        run = belay("check", "web-1", fixture=deploying())
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("not on belay yet", run.err)

    def test_watch_and_json_exclude_each_other(self):
        run = belay("status", "--watch", "--json")
        self.assertEqual(run.code, 2)
        self.assertIn("--watch", run.err)
