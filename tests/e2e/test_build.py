"""End-to-end tests of reaching the hosts, where a system is built, and building and copying it, against
the stubs (harness.py)."""

import json
import tempfile
import unittest
from pathlib import Path

from harness import (
    ALL,
    CACHE_KEY,
    TOPLEVELS,
    awaiting_confirm,
    belay,
    hosts,
    on_terminal,
    plan_rows,
)


class Reach(unittest.TestCase):
    def test_plan_reaches_every_host_over_a_fresh_connection(self):
        run = belay("plan", "--all", "--json")
        self.assertEqual(run.code, 0, run.err)
        names = {**{host: host for host in ALL}, "gw.tail.example.net": "gw"}
        # A login may take two minutes, for an approval elsewhere.
        base = ["ConnectTimeout=10", "ServerAliveInterval=5", "ServerAliveCountMax=24"]
        # Several at once, so none may ask.
        fresh = base + ["ControlMaster=no", "ControlPath=none", "BatchMode=yes"]
        calls = sorted(run.ssh(), key=lambda call: ALL.index(names[call["address"]]))
        self.assertEqual(
            [call["address"] for call in calls],
            ["canary", "web-1", "web-2", "gw.tail.example.net"],
        )
        for call in calls:
            self.assertEqual(call["options"], fresh)
            self.assertEqual(call["command"][:2], ["sh", "-c"])
        self.assertEqual([call["user"] for call in calls], [None, None, "deploy", None])
        self.assertEqual(run.nix("build"), [])
        self.assertEqual(run.nix("copy"), [])

    def test_plan_shows_the_build_side_reason_and_protection(self):
        rows = plan_rows(belay("plan", "--all", "--json"))
        self.assertEqual(rows["canary"]["build"], "local")
        self.assertIn("root", rows["canary"]["build_reason"])
        self.assertEqual(rows["canary"]["protection"], "oneshot")
        self.assertEqual(rows["web-1"]["build"], "local")
        self.assertIn("buildOn = local", rows["web-1"]["build_reason"])
        self.assertIsNone(rows["web-1"]["protection"])
        self.assertIn("signing key", rows["web-2"]["build_reason"])
        self.assertEqual(rows["gw"]["build"], "target")
        self.assertIn("buildOn = target", rows["gw"]["build_reason"])
        self.assertEqual(rows["gw"]["protection"], "none")

    def test_trust_probe_decisions(self):
        def side(fixture, **kwargs):
            row = plan_rows(
                belay("plan", "web-2", "--json", fixture=fixture, **kwargs)
            )["web-2"]
            return row["build"], row["build_reason"]

        self.assertEqual(side(hosts(web_2={"uid": 0}))[0], "local")
        build, reason = side(hosts(web_2={"trusted": True, "keys": []}))
        self.assertEqual(build, "local")
        self.assertIn("trusted user", reason)
        build, reason = side(hosts(web_2={"keys": [CACHE_KEY]}))
        self.assertEqual(build, "target")
        self.assertIn("does not accept", reason)
        build, reason = side(hosts(), settings={})
        self.assertEqual(build, "target")
        self.assertIn("does not accept", reason)
        build, reason = side(hosts(), env={"STUB_NIX_SYSTEM": "aarch64-linux"})
        self.assertEqual(build, "target")
        self.assertIn("x86_64-linux", reason)

    def test_the_trust_probe_asks_the_daemon_as_the_login_user(self):
        run = belay("plan", "web-2", fixture=hosts(web_2={"keys": [CACHE_KEY]}))
        [info] = run.nix("info")
        self.assertIn("ssh-ng://deploy@web-2", info)
        self.assertIn("--json", info)
        [call] = [c for c in run.calls if c["program"] == "nix" and "info" in c["argv"]]
        self.assertIn("ServerAliveInterval=5", call["env"]["NIX_SSHOPTS"])
        self.assertEqual(belay("plan", "canary").nix("info"), [])

    def test_a_pending_trial_refuses_before_any_build(self):
        run = belay(
            "build", "--all", fixture=hosts(canary={"engine": awaiting_confirm()})
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("20261221T101500Z", run.err)
        self.assertIn("belay confirm canary", run.err)
        self.assertEqual(run.out, "")
        self.assertEqual(run.nix("build"), [])
        self.assertEqual(run.nix("copy"), [])
        self.assertEqual(
            belay(
                "plan", "canary", fixture=hosts(canary={"engine": awaiting_confirm()})
            ).code,
            3,
        )

    def test_a_host_unreachable_at_its_first_address_is_reached_at_the_next(self):
        fixture = hosts()
        fixture["192.168.1.1"] = fixture["gw.tail.example.net"]
        fixture["gw.tail.example.net"] = {"unreachable": True}
        run = belay("build", "gw", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        addresses = [call["address"] for call in run.ssh()]
        self.assertEqual(addresses[0], "gw.tail.example.net")
        self.assertEqual(set(addresses[1:]), {"192.168.1.1"})

    def test_a_host_unreachable_at_every_address_names_them(self):
        fixture = hosts()
        fixture["gw.tail.example.net"] = {"unreachable": True}
        run = belay("build", "gw", fixture=fixture)
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("gw.tail.example.net", run.err)
        self.assertIn("192.168.1.1", run.err)

    def test_an_unreachable_host_refuses_before_any_build(self):
        run = belay("build", "--all", fixture=hosts(web_1={"unreachable": True}))
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("web-1", run.err)
        self.assertIn("Connection refused", run.err)
        self.assertEqual(run.nix("build"), [])
        self.assertEqual(run.nix("eval")[1:], [])

    def test_a_login_that_asks_is_tried_again_alone(self):
        run = belay("plan", "--all", fixture=hosts(web_1={"asks": True}))
        self.assertEqual(run.code, 0, run.err)
        logins = [
            "BatchMode=yes" in call["options"]
            for call in run.ssh()
            if call["address"] == "web-1"
        ]
        self.assertEqual(logins, [True, False])

    def test_a_login_that_waits_for_an_approval_elsewhere_is_waited_for(self):
        run = belay("plan", "--all", fixture=hosts(web_1={"holds": 60}))
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("web-1 | # To authenticate, visit: https://", run.err)
        self.assertIn("web-1 has not answered yet", run.err)
        self.assertEqual(run.err.count("To authenticate"), 1)
        # Nobody approves it: one attempt says so.
        run = belay("plan", "web-1", fixture=hosts(web_1={"holds": 600}))
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("the login was not finished in time", run.err)
        self.assertEqual(len([c for c in run.ssh() if c["address"] == "web-1"]), 1)
        # Only the address where ssh may want to ask is tried again.
        fixture = hosts()
        gw = fixture["gw.tail.example.net"]
        fixture["192.168.1.1"] = {**gw, "asks": True}
        fixture["gw.tail.example.net"] = {**gw, "holds": 600}
        run = belay("plan", "gw", fixture=fixture)
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(
            [call["address"] for call in run.ssh()][:3],
            ["gw.tail.example.net", "192.168.1.1", "192.168.1.1"],
        )

    def test_a_plan_leaves_out_the_hosts_a_deploy_would_refuse(self):
        fixture = hosts(web_1={"unreachable": True})
        run = belay("plan", "--all", "--json", fixture=fixture)
        self.assertEqual(run.code, 1, run.err)
        self.assertEqual(sorted(plan_rows(run)), ["canary", "gw", "web-2"])
        [refused] = json.loads(run.out)["refused"]
        self.assertEqual(refused["host"], "web-1")
        run = belay("plan", "web-1", fixture=fixture)
        self.assertEqual(run.code, 3, run.err)


class Build(unittest.TestCase):
    def test_builds_locally_once_and_copies_each_closure(self):
        run = belay("build", "--all")
        self.assertEqual(run.code, 0, run.err)
        [build] = run.nix("build")
        drvs = [word.removesuffix("^out") for word in build if word.endswith("^out")]
        self.assertEqual(
            sorted(drvs),
            sorted(TOPLEVELS[host]["drv"] for host in ["canary", "web-1", "web-2"]),
        )
        self.assertIn("--no-link", build)
        self.assertIn("--print-out-paths", build)
        copies = {argv[argv.index("--to") + 1]: argv for argv in run.nix("copy")}
        self.assertEqual(
            sorted(copies),
            [
                "ssh-ng://canary",
                "ssh-ng://deploy@web-2",
                "ssh-ng://gw.tail.example.net",
                "ssh-ng://web-1",
            ],
        )
        for url in ["ssh-ng://canary", "ssh-ng://web-1"]:
            self.assertIn("--no-check-sigs", copies[url])
        self.assertNotIn("--no-check-sigs", copies["ssh-ng://deploy@web-2"])
        for url in ["ssh-ng://canary", "ssh-ng://web-1", "ssh-ng://deploy@web-2"]:
            self.assertIn("--substitute-on-destination", copies[url])
        for host in TOPLEVELS:
            self.assertIn(TOPLEVELS[host]["out"], run.out)
        for call in run.calls:
            if call["program"] == "nix" and "copy" in call["argv"]:
                self.assertIn("ServerAliveCountMax=3", call["env"]["NIX_SSHOPTS"])

    def test_a_local_build_shows_what_runs_and_with_v_all_of_it(self):
        drv, runs = (
            f"/nix/store/{letter * 32}-{name}.drv"
            for letter, name in (("a", "etc-1.2"), ("b", "kernel"))
        )
        events = [
            *(
                {
                    "action": "start",
                    "id": id,
                    "level": 3,
                    "parent": 0,
                    "type": 105,
                    "text": f"building '{path}'",
                    "fields": [path, "", 1, 1],
                }
                for id, path in ((1, drv), (2, runs))
            ),
            {"action": "result", "id": 1, "type": 101, "fields": ["compiling a.c"]},
            {"action": "msg", "level": 1, "msg": "warning: the cache is slow"},
            {
                "action": "msg",
                "level": 0,
                "msg": f"error: Cannot build '\x1b[35;1m{drv}\x1b[0m'.\nReason: builder failed with exit code 1.",
            },
        ]
        log = "\n".join(f"@nix {json.dumps(event)}" for event in events)
        build = ("build", "canary", "web-1")
        run = on_terminal(*build, env={"STUB_NIX_BUILD_LOG": log})
        self.assertIn("1 building", run.out)
        self.assertRegex(run.out, r"⏵\s+kernel")
        self.assertNotIn("etc-1.2> compiling a.c", run.out)
        # Nix leaves out the builder's lines when root builds without a daemon.
        self.assertRegex(run.out, r"failed with exit code 1\.\s+Last 1 log lines:")
        self.assertEqual(run.out.count("> compiling a.c"), 1)
        self.assertIn("warning: the cache is slow", run.out)
        self.assertRegex(run.out, r"canary +here +✓")
        run = on_terminal(*build, "-v", env={"STUB_NIX_BUILD_LOG": log})
        self.assertIn("etc-1.2> compiling a.c", run.out)

    def test_builds_on_a_host_are_one_row_on_a_terminal(self):
        log = (
            "building '/nix/store/hash-etc.drv'...\n"
            "warning: the cache is slow\n"
            "building '/nix/store/hash-system.drv'...\n"
        )

        def build(*hosts_, options=(), **gw):
            fixture = hosts(**{"gw.tail.example.net": {"build_log": log, **gw}})
            return on_terminal("build", *hosts_, *options, fixture=fixture)

        for selected in (["gw"], ["gw", "web-1"]):
            run = build(*selected, build_delay=2)
            self.assertEqual(run.code, 0, run.out)
            self.assertIn("2 started", run.out)
            self.assertIn("gw | warning: the cache is slow", run.out)
            self.assertNotIn("gw | building", run.out)
        run = build("gw", build_exit=1)
        self.assertNotEqual(run.code, 0)
        self.assertIn("gw | building '/nix/store/hash-etc.drv'", run.out)
        self.assertEqual(run.out.count("the cache is slow"), 1)
        run = build("gw", options=["-v"])
        self.assertIn("gw | building '/nix/store/hash-system.drv'", run.out)
        # A log has every line as it comes.
        fixture = hosts(**{"gw.tail.example.net": {"build_log": log}})
        run = belay("build", "gw", fixture=fixture)
        self.assertIn("gw | building '/nix/store/hash-etc.drv'", run.err)

    def test_the_target_lane_copies_the_derivation_and_builds_there(self):
        run = belay("build", "gw")
        self.assertEqual(run.code, 0, run.err)
        [copy] = run.nix("copy")
        self.assertIn("--derivation", copy)
        self.assertEqual(copy[-1], TOPLEVELS["gw"]["drv"])
        remote = run.ssh()[-1]
        self.assertEqual(remote["address"], "gw.tail.example.net")
        self.assertNotIn("ControlMaster=no", remote["options"])
        self.assertEqual(remote["command"][0], "nix")
        self.assertIn(TOPLEVELS["gw"]["drv"] + "^out", remote["command"])
        self.assertIn("buildOn = target", run.err)
        self.assertIn(TOPLEVELS["gw"]["out"], run.out)

    def test_untrusted_host_is_built_on_the_target_with_the_reason(self):
        run = belay("build", "web-2", fixture=hosts(web_2={"keys": [CACHE_KEY]}))
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("web-2", run.err)
        self.assertIn("does not accept", run.err)
        self.assertEqual(run.nix("build"), [])
        [copy] = run.nix("copy")
        self.assertIn("--derivation", copy)

    def test_signature_rejection_falls_back_to_a_target_build(self):
        run = belay("build", "web-2", fixture=hosts(web_2={"rejects_signatures": True}))
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("signature", run.err)
        copies = run.nix("copy")
        self.assertEqual(len(copies), 2)
        self.assertNotIn("--derivation", copies[0])
        self.assertIn("--derivation", copies[1])
        remote = run.ssh()[-1]
        self.assertIn(TOPLEVELS["web-2"]["drv"] + "^out", remote["command"])
        self.assertIn(TOPLEVELS["web-2"]["out"], run.out)

    def test_nothing_is_activated_and_no_password_is_asked(self):
        password_log = None
        with tempfile.TemporaryDirectory() as scratch:
            password_log = Path(scratch) / "password-command-ran"
            settings = {
                "sudo": {"passwordCommand": ["touch", str(password_log)]},
            }
            run = belay("build", "--all", settings=settings)
            self.assertEqual(run.code, 0, run.err)
            self.assertFalse(password_log.exists())
        for call in run.ssh():
            words = " ".join(call["command"])
            self.assertNotIn("sudo", words)
            self.assertNotIn("belay-host start", words)
            self.assertNotIn("switch-to-configuration", words)

    def test_json(self):
        run = belay("build", "gw", "web-1", "--json")
        self.assertEqual(run.code, 0, run.err)
        [line] = run.out.splitlines()
        built = json.loads(line)
        self.assertEqual(built["type"], "build")
        by_host = {host["host"]: host for host in built["hosts"]}
        self.assertEqual(by_host["gw"]["toplevel"], TOPLEVELS["gw"]["out"])
        self.assertEqual(by_host["gw"]["build"], "target")
        self.assertEqual(by_host["web-1"]["build"], "local")

    def test_a_failed_build_fails_only_its_host(self):
        run = belay("build", "web-1", "web-2", env={"STUB_NIX_BUILD_FAIL": "web-1"})
        self.assertEqual(run.code, 1, run.err)
        [line] = [line for line in run.out.splitlines() if line.startswith("web-1")]
        self.assertTrue(line.endswith("failed"), run.out)
        self.assertIn(TOPLEVELS["web-2"]["out"], run.out)
        [copied] = run.nix("copy")
        self.assertIn(TOPLEVELS["web-2"]["out"], copied)

    def test_a_failed_build_exits_1(self):
        run = belay("build", "web-1", env={"STUB_NIX_BUILD_EXIT": "1"})
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("web-1", run.err)
        self.assertEqual(run.nix("copy"), [])


if __name__ == "__main__":
    unittest.main()
