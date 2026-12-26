"""End-to-end tests of the settings and which flake belay uses, against the stubs (harness.py)."""

import json
import os
import subprocess
import unittest
from pathlib import Path

from harness import (
    BELAY,
    awaiting_confirm,
    belay,
    calls_in,
    deploying,
    inventory,
    prepared,
    repository,
)

# What `nix flake metadata` says about a flake on GitHub.
REMOTE = json.dumps(
    {
        "url": "github:o/r/abc",
        "resolved": {"type": "github", "owner": "o", "repo": "r"},
        "revision": "abc",
    }
)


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


if __name__ == "__main__":
    unittest.main()
