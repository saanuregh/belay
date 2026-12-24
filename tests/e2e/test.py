"""End-to-end tests of `belay plan`, `build`, the settings and the choice of flake, against the fakes
(harness.py).

Nothing real is evaluated except the hosts' `--apply` function, which runs once with real Nix on a
dummy store over fake configurations.
"""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from harness import (
    BELAY,
    CACHE_KEY,
    FIXTURES,
    REAL_NIX,
    TOPLEVELS,
    awaiting_confirm,
    belay,
    calls_in,
    deploying,
    hosts,
    inventory,
    prepared,
    report,
    repository,
    table,
)

# What `nix flake metadata` says about a flake on GitHub.
REMOTE = json.dumps(
    {
        "url": "github:o/r/abc",
        "resolved": {"type": "github", "owner": "o", "repo": "r"},
        "revision": "abc",
    }
)


class Plan(unittest.TestCase):
    def test_orders_waves_and_defaults_addresses(self):
        run = belay("plan", "--all")
        self.assertEqual(run.code, 0, run.err)
        rows = table(run.out)
        self.assertEqual(rows[0][:4], ["wave", "host", "change", "address"])
        self.assertEqual(
            [row[:4] for row in rows[1:]],
            [
                ["-1", "canary", "yes", "canary"],
                ["0", "web-1", "yes", "web-1"],
                ["0", "web-2", "yes", "web-2"],
                ["900", "gw", "yes", "gw.tail.example.net"],
            ],
        )
        self.assertEqual(
            [row[-1] for row in rows[1:]], ["oneshot", "unknown", "unknown", "none"]
        )
        self.assertNotIn("laptop", run.out)

    def test_says_which_hosts_would_change(self):
        def running(host, **more):
            system = TOPLEVELS[host]["out"]
            found = report(running=system, **{"boot_default": system, **more})
            return {"engine": {"exit": 0, "report": found}}

        fixture = hosts(
            canary=running("canary"),
            web_1=running("web-1", boot_default="/nix/store/old"),
        )
        rows = plan_rows(belay("plan", "--all", "--json", fixture=fixture))
        self.assertEqual(
            {name: row["change"] for name, row in rows.items()},
            {"canary": "none", "web-1": "yes", "web-2": "yes", "gw": "yes"},
        )

    def test_a_host_the_last_commit_lacks_hides_no_other(self):
        fixture = inventory()
        fixture["new-1"] = fixture["web-1"]
        known = {**hosts(), "new-1": hosts()["web-1"]}
        run = belay(
            "plan", "web-1", "new-1", "--json", inventory=fixture, fixture=known
        )
        self.assertEqual(run.code, 1, run.err)
        changes = {name: row["change"] for name, row in plan_rows(run).items()}
        self.assertEqual(changes, {"web-1": "yes", "new-1": None})

    def test_systems_that_do_not_evaluate_leave_the_change_unknown(self):
        run = belay("plan", "gw", env={"STUB_TOPLEVELS": "/dev/null"})
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("cannot tell what would change", run.err)
        self.assertEqual(table(run.out)[1][:3], ["900", "gw", "unknown"])

    def test_selectors(self):
        cases = {
            ("gw", "web-2"): ["web-2", "gw"],
            ("web-*",): ["web-1", "web-2"],
            ("@eu",): ["web-1"],
            ("@web", "canary"): ["canary", "web-1", "web-2"],
        }
        for selectors, names in cases.items():
            run = belay("plan", *selectors)
            self.assertEqual(run.code, 0, run.err)
            self.assertEqual([row[1] for row in table(run.out)[1:]], names, selectors)

    def test_only_named_hosts_are_evaluated(self):
        [argv, _] = belay("plan", "gw", "web-2").nix("eval")
        self.assertIn(".#nixosConfigurations", argv)
        apply = argv[argv.index("--apply") + 1]
        self.assertIn("intersectAttrs", apply)
        self.assertIn('"gw"', apply)
        self.assertIn('"web-2"', apply)
        for selectors in (["@web"], ["web-*"], ["--all"]):
            [argv, _] = belay("plan", *selectors).nix("eval")
            self.assertNotIn("intersectAttrs", argv[argv.index("--apply") + 1])

    def test_sources(self):
        [argv] = belay("plan", "gw", "--flake", "github:o/r").nix("eval")
        self.assertIn("github:o/r#nixosConfigurations", argv)
        run = belay("--file", "hosts.nix", "--attr", "nodes", "plan", "gw")
        [argv, _] = run.nix("eval")
        index = argv.index("--file")
        self.assertEqual(argv[index + 1 : index + 3], ["hosts.nix", "nodes"])

    def test_json(self):
        run = belay("plan", "gw", "--json")
        self.assertEqual(run.code, 0, run.err)
        [line] = run.out.splitlines()
        plan = json.loads(line)
        self.assertEqual(plan["type"], "plan")
        [gw] = plan["hosts"]
        self.assertEqual(gw["address"], "gw.tail.example.net")
        self.assertEqual(gw["wave"], 900)
        self.assertEqual(gw["build"], "target")
        self.assertEqual(gw["protection"], "none")

    def test_host_without_belay_enable(self):
        run = belay("plan", "laptop")
        self.assertEqual(run.code, 2)
        self.assertIn("belay.enable", run.err)
        self.assertEqual(run.out, "")

    def test_no_selector_lists_hosts(self):
        run = belay("plan")
        self.assertEqual(run.code, 2)
        self.assertIn("canary, gw, web-1, web-2", run.err)

    def test_selector_matching_nothing(self):
        for selector in ["nope", "db-*", "@db"]:
            run = belay("plan", "gw", selector)
            self.assertEqual(run.code, 2, selector)
            self.assertIn(selector, run.err)

    def test_protocol_mismatch(self):
        run = belay("plan", "--all", inventory="inventory-old-engine.json")
        self.assertEqual(run.code, 3)
        self.assertIn("`gw` speaks 7, 8", run.err)
        self.assertIn("this belay speaks 1", run.err)
        self.assertEqual(run.out, "")
        self.assertEqual(run.ssh(), [])
        self.assertEqual(
            belay("plan", "web-1", inventory="inventory-old-engine.json").code, 0
        )

    def test_failed_evaluation(self):
        run = belay("plan", "gw", env={"STUB_NIX_EXIT": "1"})
        self.assertEqual(run.code, 1)
        self.assertIn("stub evaluation failed", run.err)
        self.assertIn("nix eval", run.err)

    def test_apply_reads_only_deploy_facts(self):
        [argv, _] = belay("plan", "--all").nix("eval")
        apply = argv[argv.index("--apply") + 1]
        with tempfile.TemporaryDirectory() as scratch:
            evaluated = subprocess.run(
                [
                    REAL_NIX,
                    "--store",
                    "dummy://",
                    "--extra-experimental-features",
                    "nix-command",
                    "eval",
                    "--impure",
                    "--json",
                    "--expr",
                    f"({apply}) (import {FIXTURES / 'configurations.nix'})",
                ],
                check=False,
                env={
                    "HOME": scratch,
                    "NIX_STATE_DIR": scratch,
                    "NIX_CONF_DIR": scratch,
                },
                capture_output=True,
                text=True,
            )
            self.assertEqual(evaluated.returncode, 0, evaluated.stderr)
            evaluated_file = Path(scratch) / "inventory.json"
            evaluated_file.write_text(evaluated.stdout)
            fixture = hosts()
            fixture["gw-a"] = fixture["gw.tail.example.net"]
            run = belay(
                "plan",
                "--all",
                env={"STUB_NIX_OUTPUT": str(evaluated_file)},
                fixture=fixture,
            )
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(
            [[row[0], row[1], row[3]] for row in table(run.out)[1:]],
            [["0", "web-1", "web-1"], ["900", "gw", "gw-a"]],
        )


def plan_rows(run):
    [line] = run.out.splitlines()
    return {row["host"]: row for row in json.loads(line)["hosts"]}


class Reach(unittest.TestCase):
    def test_plan_reaches_every_host_over_a_fresh_connection(self):
        run = belay("plan", "--all", "--json")
        self.assertEqual(run.code, 0, run.err)
        base = ["ConnectTimeout=10", "ServerAliveInterval=5", "ServerAliveCountMax=3"]
        fresh = base + ["ControlMaster=no", "ControlPath=none"]
        calls = run.ssh()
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

    def test_a_failed_build_exits_1(self):
        run = belay("build", "web-1", env={"STUB_NIX_BUILD_EXIT": "1"})
        self.assertEqual(run.code, 1, run.err)
        self.assertIn("web-1", run.err)
        self.assertEqual(run.nix("copy"), [])


class Usage(unittest.TestCase):
    def test_usage_errors_exit_2(self):
        for args in [
            [],
            ["frobnicate"],
            ["plan", "--bogus"],
            ["plan", "--all", "gw"],
            ["plan", "gw", "--flake", ".", "--file", "x.nix", "--attr", "a"],
            ["deploy", "gw", "--restart", "sometimes"],
            ["confirm"],
            ["exec", "gw"],
        ]:
            run = belay(*args)
            self.assertEqual(run.code, 2, (args, run.err))
            self.assertIn("belay --help", run.err)
            self.assertEqual(run.calls, [], args)

    def test_help(self):
        run = belay("--help")
        self.assertEqual(run.code, 0)
        self.assertIn("belay deploy", run.out)
        self.assertIn("belay generations", run.out)
        self.assertIn("belay check", run.out)

        for cmd in (
            "deploy",
            "switch",
            "status",
            "check",
            "generations",
            "completions",
        ):
            sub = belay(cmd, "--help")
            self.assertEqual(sub.code, 0, (cmd, sub.err))
            self.assertIn(f"belay {cmd}", sub.out)
            via_help = belay("help", cmd)
            self.assertEqual(via_help.code, 0, (cmd, via_help.err))
            self.assertEqual(sub.out, via_help.out)

    def test_version_and_completions(self):
        ver = belay("--version")
        self.assertEqual(ver.code, 0, ver.err)
        self.assertRegex(ver.out.strip(), r"^belay \S+ \(protocol 1\)$")
        self.assertEqual(belay("-V").out, ver.out)

        for shell, marker in [
            ("bash", "belay __complete_word__ --shell bash"),
            ("zsh", "#compdef belay"),
            ("fish", "belay __complete_word__ --shell fish"),
            ("nu", "belay __complete_word__ --shell nu"),
            ("elvish", "edit:completion:arg-completer[belay]"),
            ("powershell", "Register-ArgumentCompleter"),
        ]:
            comp = belay("completions", shell)
            self.assertEqual(comp.code, 0, (shell, comp.err))
            self.assertIn(marker, comp.out)
            self.assertEqual(comp.calls, [])

        spec = belay("__usage_spec__")
        self.assertEqual(spec.code, 0, spec.err)
        self.assertIn("cmd deploy", spec.out)

    def test_typo_hints_for_commands_options_and_hosts(self):
        cmd_typo = belay("deply", "web-1")
        self.assertEqual(cmd_typo.code, 2)
        self.assertIn("did you mean `belay deploy`?", cmd_typo.err)

        styled_err = belay("deply", "web-1", env={"CLICOLOR_FORCE": "1"})
        self.assertEqual(styled_err.code, 2)
        self.assertIn("belay::usage", styled_err.err)
        self.assertIn("did you mean `belay deploy`?", styled_err.err)

        opt_typo = belay("deploy", "--parralel", "2", "web-1")
        self.assertEqual(opt_typo.code, 2)
        self.assertIn("did you mean `--parallel`?", opt_typo.err)

        host_typo = belay("plan", "wbe-1")
        self.assertEqual(host_typo.code, 2)
        self.assertIn("did you mean `web-1`?", host_typo.err)

        tag_typo = belay("plan", "@wbe")
        self.assertEqual(tag_typo.code, 2)
        self.assertIn("did you mean `@web`?", tag_typo.err)

    def test_color_flag_controls_ansi_sequences(self):
        plain = belay("status", "gw")
        self.assertEqual(plain.code, 0, plain.err)
        self.assertNotIn("\x1b[", plain.out)

        forced = belay("--color", "always", "status", "gw")
        self.assertEqual(forced.code, 0, forced.err)
        self.assertIn("\x1b[", forced.out)

        suppressed = belay(
            "--color", "never", "status", "gw", env={"CLICOLOR_FORCE": "1"}
        )
        self.assertEqual(suppressed.code, 0, suppressed.err)
        self.assertNotIn("\x1b[", suppressed.out)

        plain_err = belay("--color=never", "deply", "gw", env={"CLICOLOR_FORCE": "1"})
        self.assertEqual(plain_err.code, 2)
        self.assertNotIn("\x1b[", plain_err.err)
        self.assertNotIn("belay::usage", plain_err.err)

        styled_err = belay("--color=always", "deply", "gw")
        self.assertEqual(styled_err.code, 2)
        self.assertIn("belay::usage", styled_err.err)

    def test_plan_diff_pick_refusal_wildcards_and_dynamic_completions(self):
        # Single-character `?` glob selects web-1 and web-2.
        globbed = belay("plan", "web-?")
        self.assertEqual(globbed.code, 0, globbed.err)
        self.assertIn("web-1", globbed.out)
        self.assertIn("web-2", globbed.out)
        self.assertNotIn("gw", globbed.out)

        # `plan --diff` runs cleanly and reports closures not yet in local store.
        diff_plan = belay("plan", "--diff", "canary")
        self.assertEqual(diff_plan.code, 0, diff_plan.err)
        self.assertIn("canary", diff_plan.out)
        self.assertIn("not in local store yet", diff_plan.out)

        # `--pick` refuses cleanly without an interactive terminal (exit 3).
        for cmd in (["deploy", "--pick"], ["restart", "--pick"]):
            refused = belay(*cmd, "--non-interactive")
            self.assertEqual(refused.code, 3, refused.err)
            self.assertIn("--pick", refused.err)
            self.assertEqual(refused.ssh(), [])

        # Inventory evaluation populates completion cache for `__complete_word__`.
        with tempfile.TemporaryDirectory() as cache_dir:
            env = {"XDG_CACHE_HOME": cache_dir}
            plan_run = belay("plan", "--all", env=env)
            self.assertEqual(plan_run.code, 0, plan_run.err)
            comp = belay(
                "__complete_word__",
                "--shell",
                "zsh",
                "--line",
                "belay deploy @",
                "--cursor",
                "14",
                env=env,
            )
            self.assertEqual(comp.code, 0, comp.err)
            self.assertIn("@web", comp.out)

            host_comp = belay(
                "__complete_word__",
                "--shell",
                "zsh",
                "--line",
                "belay confirm w",
                "--cursor",
                "15",
                env=env,
            )
            self.assertEqual(host_comp.code, 0, host_comp.err)
            host_values = [
                line.split("\t", 1)[0] for line in host_comp.out.splitlines()
            ]
            self.assertIn("web-1", host_values)
            self.assertNotIn("@web", host_values)


class Settings(unittest.TestCase):
    def test_every_run_reads_the_flakes_settings(self):
        run = belay("plan", "gw")
        self.assertEqual(run.code, 0, run.err)
        self.assertIn(".#.", run.settings_reads()[0])

    def test_status_reads_no_settings(self):
        run = belay("status", "gw", settings={"unknown": True})
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(run.settings_reads(), [])
        self.assertEqual(run.nix("flake"), [])

    def test_no_evaluation_writes_the_lock_file(self):
        for command in (["status", "canary"], ["deploy", "canary"]):
            run = belay(*command, fixture=deploying())
            self.assertEqual(run.code, 0, run.err)
            evaluations = run.nix("eval") + [
                a for a in run.settings_reads() if "eval" in a
            ]
            for argv in evaluations:
                self.assertIn("--no-write-lock-file", argv)

    def test_an_unknown_deploy_option_names_the_belay_to_use(self):
        for change in (
            {"newRule": 1},
            {"restart": {"newRule": 1}},
            {"checks": {"x": {"command": ["true"], "newRule": 1}}},
        ):
            run = belay("deploy", "canary", inventory=inventory(canary=change))
            self.assertEqual(run.code, 3, run.err)
            self.assertIn("newRule", run.err)
            self.assertIn("nix run --inputs-from . belay -- deploy canary", run.err)
            self.assertEqual(run.ssh(), [])

    def test_plan_fetches_a_signing_key_that_nix_builds(self):
        run = belay("plan", "gw")
        self.assertTrue([a for a in run.settings_reads() if "--out-link" in a])

    def test_a_rollback_as_root_needs_no_settings(self):
        fixture = deploying()
        fixture["canary"]["engine"] = awaiting_confirm()
        run = belay("rollback", "canary", fixture=fixture, settings={"unknown": True})
        self.assertEqual(run.code, 0, run.err)
        self.assertEqual(run.settings_reads(), [])

    def test_an_unknown_setting_stops_the_run_and_names_the_belay_to_use(self):
        for command in (["plan", "gw"], ["deploy", "gw"]):
            run = belay(
                *command,
                "--flake",
                "github:o/r",
                settings={"requireSomething": True},
                env={"STUB_METADATA": REMOTE},
            )
            self.assertEqual(run.code, 3, run.err)
            self.assertIn("requireSomething", run.err)
            self.assertIn("nix run --inputs-from github:o/r belay --", run.err)
            self.assertIn(" ".join(command), run.err)
            self.assertEqual(run.ssh(), [])

    def test_programs_start_in_the_flakes_folder_and_find_this_belay_first(self):
        settings = {
            "hooks": {"beforeRun": {"where": {"command": ["hook", "where"]}}},
            "path": ["/tools/bin"],
        }
        with prepared(settings=settings, fixture=deploying()) as (environment, log):
            below = repository(log) / "hosts"
            below.mkdir()
            process = subprocess.run(
                [BELAY, "deploy", "canary"],
                check=False,
                env=environment,
                cwd=below,
                capture_output=True,
                text=True,
            )
            calls = calls_in(log)
            root = os.path.realpath(repository(log))
        self.assertEqual(process.returncode, 0, process.stderr)
        [hook] = [call for call in calls if call["program"] == "hook"]
        self.assertEqual(hook["cwd"], root)
        path = hook["env"]["PATH"].split(":")
        self.assertEqual(path[:2], [str(Path(BELAY).resolve().parent), "/tools/bin"])

    def test_without_settings_a_deploy_uses_the_defaults(self):
        run = belay("deploy", "canary", fixture=deploying(), settings={})
        self.assertEqual(run.code, 0, run.err)
        self.assertIn("sets no belaySettings", run.err)


class Flake(unittest.TestCase):
    def test_the_variable_names_the_flake_from_any_folder(self):
        run = belay("status", "gw", cwd="/", env={"BELAY_FLAKE": "/srv/infra"})
        self.assertEqual(run.code, 0, run.err)
        [argv] = run.nix("eval")
        self.assertIn("/srv/infra#nixosConfigurations", argv)
        self.assertIn("using /srv/infra (BELAY_FLAKE)\n", run.err)

    def test_without_a_flake_the_error_says_how_to_name_one(self):
        run = belay("status", "gw", cwd="/")
        self.assertEqual(run.code, 2)
        self.assertIn("--flake", run.err)
        self.assertIn("BELAY_FLAKE", run.err)
        self.assertEqual(run.calls, [])

    def test_the_variable_wins_over_another_flake_and_says_so(self):
        run = belay("status", "gw", env={"BELAY_FLAKE": "/srv/infra"})
        [argv] = run.nix("eval")
        self.assertIn("/srv/infra#nixosConfigurations", argv)
        self.assertIn("not the flake here; pass `--flake .`", run.err)

    def test_the_option_wins_over_the_variable(self):
        run = belay("status", "gw", "--flake", ".", env={"BELAY_FLAKE": "/srv/infra"})
        [argv] = run.nix("eval")
        self.assertIn(".#nixosConfigurations", argv)
        self.assertNotIn("BELAY_FLAKE", run.err)

    def test_a_relative_variable_is_a_usage_error(self):
        run = belay("status", "gw", env={"BELAY_FLAKE": "infra"})
        self.assertEqual(run.code, 2)
        self.assertIn("absolute path", run.err)
        self.assertEqual(run.calls, [])
