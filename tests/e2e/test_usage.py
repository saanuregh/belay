"""End-to-end tests of usage errors, help, completions, hints and colors, against the stubs (harness.py)."""

import tempfile
import unittest

from harness import (
    belay,
)


class Usage(unittest.TestCase):
    def test_usage_errors_exit_2(self):
        for args in [
            ["--json"],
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
            self.assertIn("--help", run.err)
            self.assertEqual(run.calls, [], args)

    def test_help(self):
        run = belay("--help")
        self.assertEqual(run.code, 0)
        self.assertIn("belay deploy", run.out)
        self.assertIn("The fleet:", run.out)

        # Without anything to do: a mistake, so on stderr, and briefly.
        bare = belay()
        self.assertEqual((bare.code, bare.out), (2, ""))
        self.assertIn("The fleet:", bare.err)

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
        self.assertIn("✗", styled_err.err)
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
        self.assertNotIn("✗", plain_err.err)

        styled_err = belay("--color=always", "deply", "gw")
        self.assertEqual(styled_err.code, 2)
        self.assertIn("✗", styled_err.err)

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


if __name__ == "__main__":
    unittest.main()
