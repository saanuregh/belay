"""End-to-end tests of what the settings make `belay deploy` run (harness.py): hooks, `belay exec`
from a hook, and the sudo password command."""

import json
import time
import unittest

from harness import (
    STDIN_SUDO,
    belay,
    deploying,
    ended,
    engine_calls,
    hook,
    hook_calls,
    settings,
)


class Hooks(unittest.TestCase):
    def test_before_run_failure_refuses_the_run(self):
        run = belay(
            "deploy",
            "--all",
            fixture=deploying(),
            settings=settings(beforeRun={"10": hook("gate", "--fail", "beforeRun")}),
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertEqual(run.ssh(), [])
        self.assertIn("gate", run.err)

    def test_before_build_failure_refuses_the_host_and_stops_later_waves(self):
        chosen = settings(
            beforeBuild={"10": hook("enroll", "--fail", "beforeBuild:web-1")}
        )
        run = belay("deploy", "--all", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 3, run.err)
        rows = ended(run)
        self.assertEqual(rows["web-1"].word, "refused")
        self.assertEqual(rows["gw"].word, "skipped")
        self.assertEqual(rows["web-2"].word, "switched")
        [toplevels] = [a for a in run.nix("eval") if "drvPath" in a[-1]]
        self.assertNotIn('"web-1"', toplevels[-1])
        self.assertEqual(
            [a for a, *_ in engine_calls(run, "start")], ["canary", "web-2"]
        )
        run = belay(
            "deploy", "--all", "--keep-going", fixture=deploying(), settings=chosen
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertEqual(ended(run)["gw"].word, "switched")

    def test_before_activate_failure_refuses_the_host(self):
        chosen = settings(
            beforeActivate={"10": hook("snap", "--fail", "beforeActivate:canary")}
        )
        run = belay("deploy", "--all", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 3, run.err)
        self.assertEqual(engine_calls(run, "start"), [])
        self.assertEqual(ended(run)["canary"].word, "refused")
        self.assertEqual(ended(run)["web-1"].word, "skipped")

    def test_hooks_of_hosts_driven_in_parallel_run_one_at_a_time(self):
        chosen = settings(beforeActivate={"10": hook("slow", "--sleep", "1")})
        run = belay(
            "deploy",
            "web-1",
            "web-2",
            "--parallel",
            "2",
            fixture=deploying(),
            settings=chosen,
        )
        self.assertEqual(run.code, 0, run.err)
        first, second = sorted(
            hook_calls(run, "beforeActivate"), key=lambda call: call["started"]
        )
        self.assertNotEqual(first["host"], second["host"])
        self.assertLessEqual(first["ended"], second["started"])

    def test_after_hooks_only_warn(self):
        chosen = settings(
            afterHost={"10": hook("note", "--fail", "afterHost")},
            afterRun={"10": hook("remind", "--fail", "afterRun")},
        )
        run = belay("deploy", "canary", "web-1", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("note", run.err)
        self.assertIn("remind", run.err)
        self.assertEqual(len(engine_calls(run, "confirm")), 2)


class Password(unittest.TestCase):
    def test_a_password_command_that_prints_too_much_is_refused(self):
        floods = {
            "hooks": {},
            "sudo": {"passwordCommand": ["head", "-c", "400000", "/dev/zero"]},
        }
        started = time.monotonic()
        run = belay("deploy", "web-1", fixture=deploying(), settings=floods)
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("more than 65536 bytes", run.err)
        self.assertLess(time.monotonic() - started, 30)
        self.assertEqual(engine_calls(run, "start"), [])


class Session(unittest.TestCase):
    def test_exec_sudo_from_a_hook_goes_through_the_session(self):
        chosen = settings(
            beforeRun={"10": hook("early", "--exec", "beforeRun:web-1")},
            beforeActivate={"10": hook("snap", "--exec", "beforeActivate:web-1")},
            afterRun={"10": hook("late", "--exec", "afterRun:web-1")},
        )
        run = belay("deploy", "web-1", "web-2", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 0, run.err)
        [snap] = [c for c in hook_calls(run, "beforeActivate") if c["host"] == "web-1"]
        [execed] = snap["exec"]
        self.assertEqual(execed, {"code": 0, "stdout": "from-snap\n", "stderr": ""})
        # The spec execs on web-1 from both hosts' beforeActivate: web-1's password stays
        # until its afterHost, after the whole wave.
        remotes = [c for c in run.ssh() if c["command"][-2:] == ["echo", "from-snap"]]
        self.assertEqual(len(remotes), 2)
        for remote in remotes:
            self.assertEqual(remote["address"], "web-1")
            self.assertEqual(
                remote["command"][:7],
                ["sudo", "-k", "--prompt=", "--stdin", "--", "env", "--"],
            )
            self.assertEqual(remote["stdin"], "pw-web-1\n")
            self.assertNotIn("BELAY_SESSION", remote["env"])
        self.assertEqual(len(run.nix("eval")), 2)

        [early] = hook_calls(run, "beforeRun")
        self.assertEqual(early["exec"][0]["code"], 3)
        self.assertIn("not available", early["exec"][0]["stderr"])
        [late] = hook_calls(run, "afterRun")
        self.assertEqual(late["exec"][0]["code"], 3)
        self.assertIn("afterHost", late["exec"][0]["stderr"])

        for call in hook_calls(run):
            self.assertNotIn("pw-web-1", json.dumps(call))
            self.assertNotIn("pw-web-2", json.dumps(call))
        for call in run.calls:
            self.assertNotIn("pw-web-1", json.dumps(call.get("argv")))
            self.assertNotIn("pw-web-1", json.dumps(call.get("env")))

    def test_an_exec_that_outlives_its_hook_does_not_hold_the_deploy(self):
        leaves = "$STUB_BELAY exec web-1 -- hang 60 >/dev/null 2>&1 & sleep 1"
        started = time.monotonic()
        run = belay(
            "deploy",
            "web-1",
            fixture=deploying(),
            settings=settings(beforeActivate={"10": ["sh", "-c", leaves]}),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertIn(["hang", "60"], [call["command"] for call in run.ssh()])
        self.assertLess(time.monotonic() - started, 30)

    def test_execs_started_at_once_from_one_hook_get_their_own_answers(self):
        chosen = settings(
            beforeActivate={
                "10": hook("many", "--exec-many", "4", "beforeActivate:web-1")
            }
        )
        run = belay("deploy", "web-1", fixture=deploying(), settings=chosen)
        self.assertEqual(run.code, 0, run.err)
        [many] = hook_calls(run, "beforeActivate")
        self.assertEqual(
            many["exec"],
            [{"code": 0, "stdout": f"from-many-{n}\n", "stderr": ""} for n in range(4)],
        )

    def test_a_process_a_hook_leaves_behind_does_not_hold_up_the_deploy(self):
        daemon = ["sh", "-c", "echo up; sleep 60 &"]
        started = time.monotonic()
        run = belay(
            "deploy",
            "canary",
            fixture=deploying(),
            settings=settings(beforeActivate={"vpn": daemon}),
        )
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("[vpn] up", run.err)
        self.assertLess(time.monotonic() - started, 40)


class Passwords(unittest.TestCase):
    def test_a_login_without_sudo_rights_is_told_so(self):
        fixture = deploying()
        fixture["web-1"]["sudo_error"] = "deploy is not in the sudoers file."
        run = belay("deploy", "web-1", fixture=fixture, settings=settings())
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("not in the sudoers file", run.err)
        self.assertNotIn("rejected the password", run.err)

    def test_one_password_command_run_for_the_whole_deploy(self):
        run = belay("deploy", "--all", fixture=deploying(), settings=settings())
        self.assertEqual(run.code, 0, run.err)
        [pw] = [c for c in run.calls if c["program"] == "pw"]
        self.assertEqual(pw["stdin"], "web-1\nweb-2\n")
        for call in run.calls:
            for secret in ["pw-web-1", "pw-web-2"]:
                self.assertNotIn(secret, json.dumps(call.get("argv")))
                self.assertNotIn(secret, json.dumps(call.get("env")))
        for address in ["web-1", "web-2"]:
            inputs = {
                c["stdin"].split("\n")[0]
                for c in run.ssh()
                if c["address"] == address and c["command"][:4] == STDIN_SUDO
            }
            self.assertEqual(inputs, {f"pw-{address}"})
        for call in run.ssh():
            if call["command"][:4] != STDIN_SUDO:
                self.assertNotIn("pw-web", call["stdin"])

    def test_non_interactive_refuses_a_missing_password(self):
        run = belay(
            "--non-interactive",
            "deploy",
            "--all",
            fixture=deploying(),
            settings=settings(),
            env={"STUB_PW_MISSING": "web-2"},
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("web-2", run.err)
        self.assertEqual(engine_calls(run, "start"), [])
        self.assertEqual(run.nix("copy"), [])
