"""Builds one CI job's share of the flake's checks: `checks.py SHARD PASSED`.

SHARD is `quick`, every check without a VM, or `vm-N` of VM_SHARDS. PASSED is a file with the
derivations that passed in an earlier run. A derivation names everything that goes into its check but
the runner's setup, so one that is listed is not built again. Afterwards the file lists those of this
share that passed. NIXPKGS is `unstable`, the locked one, or a release.
"""

import json
import os
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SYSTEM = "x86_64-linux"
# `nix flake check` evaluates every check in one process, which peaks at 15 GB. One check takes up to
# 2.6 GB, and a runner has 16.
EVALUATIONS = 4
# A runner has 4 cores and most tests one VM with 2 of them. `vm-deploy` has four VMs, which take 5 GB but
# mostly wait. The quick checks are mostly two compilations and the end-to-end tests.
JOBS = {"vm": 2, "quick": 3}

nixpkgs = os.environ["NIXPKGS"]
OVERRIDE = (
    []
    if nixpkgs == "unstable"
    else ["--override-input", "nixpkgs", f"github:NixOS/nixpkgs/nixos-{nixpkgs}"]
)
started = time.monotonic()


def say(text):
    print(f"[{time.monotonic() - started:4.0f} s] {text}", flush=True)


def evaluate(attribute, function):
    """What the Nix `function` returns for a flake attribute."""
    ran = subprocess.run(
        ["nix", "eval", "--json", *OVERRIDE, f".#{attribute}", "--apply", function],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    )
    return json.loads(ran.stdout)


def derivations_of(attribute):
    """The derivation of a check, and for a VM test that of its driver, which holds the VMs."""
    return evaluate(
        attribute,
        "check: { check = check.drvPath; driver = check.driver.drvPath or null; }",
    )


def build(derivations, jobs):
    """Whether all of them could be built; one that fails leaves the others to finish."""
    ran = subprocess.run(
        ["nix", "build", "-L", "--no-link", "--keep-going", "--max-jobs", str(jobs)]
        + [f"{derivation}^*" for derivation in derivations],
        check=False,
    )
    return ran.returncode == 0


def is_built(derivation):
    ran = subprocess.run(
        ["nix", "path-info", f"{derivation}^*"],
        check=False,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return ran.returncode == 0


def share(shard):
    """The attributes of this job. The VM tests are dealt out in turn."""
    names = evaluate(f"checks.{SYSTEM}", "builtins.attrNames")
    tests = [name for name in names if name.startswith("vm-")]
    if shard == "quick":
        others = [f"checks.{SYSTEM}.{name}" for name in names if name not in tests]
        return others + [
            f"devShells.{SYSTEM}.default",
            f"formatter.{SYSTEM}",
            f"packages.{SYSTEM}.options-reference",
        ]
    count = int(os.environ["VM_SHARDS"])
    number = int(shard.removeprefix("vm-"))
    assert 1 <= number <= count, f"{shard} of {count}"
    return [f"checks.{SYSTEM}.{name}" for name in tests[number - 1 :: count]]


def main(shard, passed_file):
    attributes = share(shard)
    with ThreadPoolExecutor(EVALUATIONS) as pool:
        found = dict(zip(attributes, pool.map(derivations_of, attributes)))
    passed = passed_file.read_text().split() if passed_file.exists() else []
    left = [name for name in attributes if found[name]["check"] not in passed]
    for name in attributes:
        say(f"{name}: {'to build' if name in left else 'passed in an earlier run'}")
    drivers = [found[name]["driver"] for name in left if found[name]["driver"]]
    if drivers:
        # The VM that builds a test's disk image sometimes hangs when several run at once, so what the
        # tests need is built first, one at a time.
        say("building what the tests need")
        build(drivers, 1)
    failed = []
    if left:
        say(f"building {len(left)} checks")
        checks = [found[name]["check"] for name in left]
        if not build(checks, JOBS["vm" if drivers else "quick"]):
            failed = [name for name in left if not is_built(found[name]["check"])]
            # Nix failed, whatever its store says.
            failed = failed or left
    passed_file.parent.mkdir(parents=True, exist_ok=True)
    passed_file.write_text(
        "".join(
            f"{found[name]['check']}\n" for name in attributes if name not in failed
        )
    )
    say(f"failed: {', '.join(failed)}" if failed else "all passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1], Path(sys.argv[2])))
