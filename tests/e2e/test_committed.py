"""End-to-end tests of `requireCommitted`: which commit a deploy builds, and what it refuses. Git and
`nix flake metadata` are real; the fakes stand in for the evaluation, the build and the hosts."""

import re
import shutil
import subprocess
import unittest

from harness import (
    BELAY,
    REMOTE,
    Run,
    belay,
    calls_in,
    deploying,
    ended,
    git,
    prepared,
    repository,
)


def shell(script):
    return {"command": ["sh", "-euc", script]}


def committed(**hooks):
    return {"requireCommitted": True, "hooks": hooks}


class Deploy:
    """One deploy, or another `command`, in a repository a test can prepare and look at."""

    def __init__(
        self, *args, settings, prepare=None, env=None, cwd=None, command="deploy"
    ):
        with prepared(settings=settings, fixture=deploying(), env=env) as (
            environment,
            log,
        ):
            self.root = repository(log)
            (self.root / "secrets").mkdir()
            (self.root / "secrets/gw.yaml").write_text("old\n")
            git(self.root, "add", "-A")
            git(self.root, "commit", "-qm", "secrets")
            self.head = git(self.root, "rev-parse", "HEAD").strip()
            cwd = (prepare(self.root) if prepare else None) or self.root
            process = subprocess.run(
                [BELAY, command, *args],
                check=False,
                env=environment,
                cwd=cwd,
                capture_output=True,
                text=True,
            )
            self.run = Run(process, calls_in(log))
            self.code, self.err = process.returncode, process.stderr
            self.kept_head = git(self.root, "rev-parse", "HEAD").strip() == self.head
            self.staged = git(self.root, "diff", "--cached", "--name-only")
            self.status = git(self.root, "status", "--porcelain")
            self.files = {}
            self.reference = None
            evaluated = [argv for argv in self.run.nix("eval") if "drvPath" in argv[-1]]
            if evaluated:
                [argv] = evaluated
                self.argv = argv
                [self.reference] = [
                    w for w in argv if w.endswith("#nixosConfigurations")
                ]
                revision = re.search(r"rev=([0-9a-f]{40})", self.reference)
                if revision:
                    self.revision = revision.group(1)
                    names = git(
                        self.root, "ls-tree", "-r", "--name-only", self.revision
                    )
                    self.files = {
                        name: git(self.root, "show", f"{self.revision}:{name}")
                        for name in names.splitlines()
                    }


ENROLL = {
    **shell("echo new > secrets/gw.yaml; echo added > secrets/web.yaml"),
    "mayChange": ["secrets"],
}


class Committed(unittest.TestCase):
    def refused(self, deploy, *messages):
        self.assertEqual(deploy.code, 3, deploy.err)
        for message in messages:
            self.assertIn(message, deploy.err)

    def test_a_clean_checkout_is_built_at_its_commit(self):
        deploy = Deploy("canary", settings=committed())
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(deploy.revision, deploy.head)
        self.assertIn("--no-update-lock-file", deploy.argv)
        self.assertNotIn("commit or undo them", deploy.err)

    def test_without_the_setting_the_working_tree_is_built(self):
        def edit(root):
            (root / "flake.nix").write_text("{ outputs = _: { a = 1; }; }\n")

        deploy = Deploy("canary", settings={"hooks": {}}, prepare=edit)
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(deploy.reference, ".#nixosConfigurations")

    def test_uncommitted_and_untracked_files_refuse_before_any_host(self):
        def edit(root):
            (root / "secrets/gw.yaml").write_text("edited\n")
            (root / "a note").write_text("x\n")
            git(root, "config", "status.showUntrackedFiles", "no")

        deploy = Deploy("canary", "gw", settings=committed(), prepare=edit)
        self.refused(
            deploy, "canary, gw", " M secrets/gw.yaml", "?? a note", "belay build"
        )
        self.assertEqual(deploy.run.ssh(), [])

    def test_a_plan_compares_with_the_last_commit(self):
        def edit(root):
            (root / "secrets/gw.yaml").write_text("edited\n")

        def forget(root):
            (root / "a note").write_text("x\n")

        for prepare in (None, edit, forget):
            plan = Deploy(
                "canary", settings=committed(), prepare=prepare, command="plan"
            )
            self.assertEqual(plan.code, 0, plan.err)
            self.assertEqual(plan.revision, plan.head)
            said = "without the uncommitted changes" in plan.err
            self.assertEqual(said, prepare is not None, plan.err)

    def test_a_subfolder_flake_and_a_worktree(self):
        def subfolder(root):
            (root / "infra/secrets").mkdir(parents=True)
            (root / "infra/secrets/gw.yaml").write_text("old\n")
            (root / "flake.nix").rename(root / "infra/flake.nix")
            git(root, "add", "-A")
            git(root, "commit", "-qm", "move")
            return root / "infra"

        deploy = Deploy(
            "canary",
            settings=committed(beforeBuild={"10": ENROLL}),
            prepare=subfolder,
        )
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertIn("dir=infra", deploy.reference)
        self.assertEqual(deploy.files["infra/secrets/gw.yaml"], "new\n")
        self.assertEqual(deploy.files["secrets/gw.yaml"], "old\n")

        def worktree(root):
            git(
                root, "worktree", "add", "-q", str(root.parent / "other"), "-b", "other"
            )
            return root.parent / "other"

        deploy = Deploy(
            "canary", settings=committed(beforeBuild={"10": ENROLL}), prepare=worktree
        )
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(deploy.files["secrets/gw.yaml"], "new\n")
        self.assertEqual(deploy.status, "")

    def test_what_a_hook_may_change_is_built_and_left_to_commit(self):
        deploy = Deploy("canary", settings=committed(beforeBuild={"10": ENROLL}))
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertNotEqual(deploy.revision, deploy.head)
        self.assertEqual(deploy.files["secrets/gw.yaml"], "new\n")
        self.assertEqual(deploy.files["secrets/web.yaml"], "added\n")
        self.assertIn("commit or undo them", deploy.err)
        # The operator's branch and index are untouched.
        self.assertTrue(deploy.kept_head)
        self.assertEqual(deploy.staged, "")
        self.assertEqual(
            deploy.status.splitlines(), [" M secrets/gw.yaml", "?? secrets/web.yaml"]
        )

    def test_deletions_renames_and_modes_are_built(self):
        hook = {
            **shell(
                "mv secrets/gw.yaml secrets/moved.yaml; chmod +x secrets/moved.yaml"
            ),
            "mayChange": ["secrets"],
        }
        deploy = Deploy("canary", settings=committed(beforeBuild={"10": hook}))
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(sorted(deploy.files), ["flake.nix", "secrets/moved.yaml"])

    def test_a_change_inside_a_submodule_refuses_the_host(self):
        def with_submodule(repository):
            other = repository.parent / "other"
            shutil.copytree(repository, other)
            git(
                repository,
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "--quiet",
                "add",
                str(other),
                "vendor",
            )
            git(repository, "commit", "-qm", "submodule")
            return repository

        hook = {**shell("echo new > vendor/flake.nix"), "mayChange": ["vendor"]}
        deploy = Deploy(
            "canary",
            settings=committed(beforeBuild={"10": hook}),
            prepare=with_submodule,
        )
        self.assertEqual(deploy.code, 3, deploy.err)
        self.assertIn("Git submodule `vendor`", deploy.err)

    def test_a_file_that_was_only_touched_did_not_change(self):
        hook = shell("sleep 1.1; touch flake.nix")
        deploy = Deploy("canary", settings=committed(beforeBuild={"10": hook}))
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(deploy.revision, deploy.head)

    def test_a_change_outside_may_change_refuses_the_host(self):
        hook = {**shell("echo x >> flake.nix"), "mayChange": ["secrets"]}
        deploy = Deploy("canary", settings=committed(beforeBuild={"10": hook}))
        self.refused(deploy, "`flake.nix` changed while it ran", "mayChange")
        self.assertIsNone(deploy.reference)

    def test_an_edit_between_hooks_is_left_out_and_reported(self):
        # Every host is reached before the first beforeBuild hook, so this edits in between.
        edit = {"beforeRun": {"10": shell("echo x >> flake.nix")}}
        deploy = Deploy("canary", settings=committed(**edit))
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(deploy.revision, deploy.head)
        self.assertIn("not in this deploy", deploy.err)
        self.assertIn("flake.nix", deploy.err)

    def test_a_failed_hooks_leftovers_reach_no_other_host(self):
        # canary's hook succeeds, web-1's fails halfway, web-2's may change the same file.
        hook = {
            "command": [
                "sh",
                "-euc",
                """
                if grep -q '"name":"web-1"'; then echo half > secrets/gw.yaml; exit 1; fi
                echo new > secrets/gw.yaml
                """,
            ],
            "mayChange": ["secrets"],
        }
        deploy = Deploy(
            "canary",
            "web-1",
            "web-2",
            "--keep-going",
            settings={
                **committed(beforeBuild={"10": hook}),
                "sudo": {"passwordCommand": ["pw"]},
            },
        )
        self.assertEqual(deploy.code, 3, deploy.err)
        rows = ended(deploy.run)
        self.assertEqual(rows["canary"].word, "switched")
        self.assertEqual(rows["web-1"].word, "refused")
        self.assertEqual(rows["web-2"].word, "refused")
        self.assertIn("was already changed during this run", deploy.err)
        self.assertEqual(deploy.files["secrets/gw.yaml"], "new\n")

    def test_a_new_file_git_ignores_is_refused(self):
        def ignore(root):
            (root / ".gitignore").write_text("*.key\n")
            (root / "secrets/old.key").write_text("mine\n")
            git(root, "add", "-A")
            git(root, "commit", "-qm", "ignore")

        hook = {**shell("echo k > secrets/web.key"), "mayChange": ["secrets"]}
        deploy = Deploy(
            "canary", settings=committed(beforeBuild={"10": hook}), prepare=ignore
        )
        self.refused(deploy, "`secrets/web.key`", "Git ignores")
        self.assertNotIn("old.key", deploy.err)

    def test_hooks_can_use_any_name_in_the_run_directory(self):
        names = "for name in index settings session.lock; do echo mine > $BELAY_RUN_DIR/$name; done"
        deploy = Deploy(
            "canary",
            settings=committed(
                beforeRun={"10": shell(names)}, beforeBuild={"10": ENROLL}
            ),
        )
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(deploy.files["secrets/gw.yaml"], "new\n")

    def test_a_refused_run_names_what_its_hooks_left(self):
        hooks = {
            "10": ENROLL,
            "20": {
                **shell("echo half > secrets/half.yaml; exit 1"),
                "mayChange": ["secrets"],
            },
        }
        deploy = Deploy("canary", settings=committed(beforeBuild=hooks))
        self.assertEqual(deploy.code, 3, deploy.err)
        for path in ["secrets/gw.yaml", "secrets/web.yaml", "secrets/half.yaml"]:
            self.assertIn(f"  {path}\n", deploy.err)

    def test_a_git_failure_after_the_summary_keeps_the_runs_result(self):
        # The last hook breaks belay's private index, which the closing reminder reads.
        breaks = shell("echo broken > $BELAY_RUN_DIR/.belay/index")
        deploy = Deploy("canary", settings=committed(afterRun={"10": breaks}))
        self.assertEqual(deploy.code, 0, deploy.err)
        self.assertEqual(ended(deploy.run)["canary"].word, "switched")
        self.assertIn("warning: ", deploy.err)

    def test_the_commit_is_fixed_before_the_hosts_are_read(self):
        deploy = Deploy("canary", settings=committed())
        calls = [c["argv"] for c in deploy.run.calls if c["program"] == "nix"]
        self.assertIn("metadata", calls[0])

    def test_a_filtered_file_is_refused(self):
        def crypt(root):
            (root / ".gitattributes").write_text("secrets/* filter=git-crypt\n")
            git(root, "add", "-A")
            git(root, "commit", "-qm", "filter")

        deploy = Deploy("canary", settings=committed(), prepare=crypt)
        self.refused(deploy, "secrets/gw.yaml", "filter=git-crypt")

    def test_a_source_without_a_revision_is_refused(self):
        run = belay(
            "deploy",
            "gw",
            "--file",
            "hosts.nix",
            "--attr",
            "nodes",
            settings=committed(),
        )
        self.assertEqual(run.code, 3, run.err)
        self.assertIn("hosts.nix has no Git revision", run.err)

    def test_a_remote_flake_is_built_at_its_revision(self):
        run = belay(
            "deploy",
            "canary",
            "--flake",
            "github:o/r",
            settings=committed(),
            fixture=deploying(),
            env={"STUB_METADATA": REMOTE},
        )
        self.assertEqual(run.code, 0, run.err)
        [argv] = [argv for argv in run.nix("eval") if "drvPath" in argv[-1]]
        self.assertIn("github:o/r/abc#nixosConfigurations", argv)
