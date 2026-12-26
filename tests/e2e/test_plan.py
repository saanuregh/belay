"""End-to-end tests of the plan and the hosts it reads, against the stubs (harness.py)."""

import json
import subprocess
import tempfile
import unittest
from pathlib import Path

from harness import (
    FIXTURES,
    REAL_NIX,
    TOPLEVELS,
    belay,
    hosts,
    inventory,
    plan_rows,
    report,
    table,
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


if __name__ == "__main__":
    unittest.main()
