"""The fake hosts of `belay.lib.fakeHosts`, for the fake `ssh` and `nix` beside this file.

$BELAY_FAKES holds a folder per host:

  root/          the host's files; its commands see this folder as `/`
  built/         the source tree of the last system built for it
  running/       the source tree of the system it runs, once a deploy kept one
  sudo-password  create it to make sudo ask for this password
  offline        create it to make SSH fail to connect
  unhealthy      create it to make every trial roll back

and `log`, one JSON line per call of the fakes. A system is the source tree it was evaluated from:
the commit, or the tracked files as they were.
"""

import fcntl
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit

TRIAL = "20260101T000000Z"
OLD = "/nix/store/00000000000000000000000000000000-nixos-system-before"


def fakes():
    folder = os.environ.get("BELAY_FAKES")
    return Path(folder) if folder else None


def log(record):
    """Appends one call to the log, whole, also when calls run at once."""
    folder = fakes()
    path = folder / "log" if folder else Path(os.environ["STUB_LOG"])
    with open(path, "a") as file:
        fcntl.flock(file, fcntl.LOCK_EX)
        file.write(json.dumps(record) + "\n")


def load(variable):
    with open(os.environ[variable]) as file:
        return json.load(file)


def hosts():
    """The hosts by address, as the fake `ssh` reads them: from STUB_HOSTS, else the fake hosts."""
    if fakes() is None:
        return load("STUB_HOSTS")
    found = {}
    for name, host in load("STUB_NIX_OUTPUT").items():
        if not host["enable"]:
            continue
        folder = fakes() / name
        password = folder / "sudo-password"
        described = {
            "name": name,
            "folder": str(folder),
            "uid": 0 if host["deploy"]["user"] == "root" else 1000,
            "keys": [],
            "trusted": True,
            "sudo": password.read_text().strip() if password.exists() else "nopasswd",
            "unreachable": (folder / "offline").exists(),
        }
        for address in host["deploy"]["addresses"] or [name]:
            found[address] = described
    return found


# Systems: `$BELAY_FAKES/.systems/<hash>-nixos-system-<host>` is a source tree, named like the
# store path it stands for.


def systems():
    return fakes() / ".systems"


def evaluate(reference, apply):
    """The toplevels of the hosts `apply` names, from the source tree `reference` names."""
    names = re.findall(
        r'"([^"]+)"', re.search(r"\[ ((?:\"[^\"]+\" )+)\]", apply).group(1)
    )
    systems().mkdir(exist_ok=True)
    staging = systems() / f"staging-{os.getpid()}"
    staging.mkdir()
    export_tree(reference.split("#")[0], staging)
    digest = hash_tree(staging)
    toplevels = {}
    for name in names:
        system = f"{digest}-nixos-system-{name}"
        if not (systems() / system).exists():
            shutil.copytree(staging, systems() / system, symlinks=True)
        toplevels[name] = {
            "drv": f"/nix/store/{system}.drv",
            "out": f"/nix/store/{system}",
        }
    shutil.rmtree(staging)
    return toplevels


def export_tree(reference, target):
    url = urlsplit(reference)
    revision = re.search(r"(?:^|&)rev=([0-9a-f]+)", url.query)
    folder = unquote(url.path) if url.scheme else reference
    git = ["git", "-C", folder]
    if revision:
        archive = subprocess.run(
            [*git, "archive", revision.group(1)], stdout=subprocess.PIPE, check=True
        ).stdout
        subprocess.run(["tar", "-x", "-C", target], input=archive, check=True)
        return
    root = subprocess.run(
        [*git, "rev-parse", "--show-toplevel"],
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout.rstrip("\n")
    files = subprocess.run(
        ["git", "-C", root, "ls-files", "-z"],
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout
    for file in filter(None, files.split("\0")):
        source = Path(root) / file
        if source.is_symlink() or source.is_file():
            (target / file).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, target / file, follow_symlinks=False)


def hash_tree(folder):
    digest = hashlib.sha256()
    for path in sorted(folder.rglob("*")):
        digest.update(str(path.relative_to(folder)).encode() + b"\0")
        if path.is_symlink():
            digest.update(os.readlink(path).encode())
        elif path.is_file():
            digest.update(path.read_bytes())
    return digest.hexdigest()[:32]


def build(words):
    """The output paths of the `^out` derivations: from STUB_TOPLEVELS, or with fake hosts each
    recorded as its host's `built`."""
    if fakes() is None:
        outs = {top["drv"]: top["out"] for top in load("STUB_TOPLEVELS").values()}
        return [outs[w.removesuffix("^out")] for w in words if w.endswith("^out")]
    outs = []
    for word in words:
        if word.endswith("^out"):
            system = Path(word.removesuffix("^out")).name.removesuffix(".drv")
            link(fakes() / system.split("-nixos-system-", 1)[1] / "built", system)
            outs.append(f"/nix/store/{system}")
    return outs


def link(path, system):
    temporary = path.with_name(f".{path.name}")
    temporary.unlink(missing_ok=True)
    temporary.symlink_to(Path("..") / ".systems" / system)
    temporary.replace(path)


class Engine:
    """A host's `belay-host`: a trial that passes, or rolls back while `unhealthy` exists. Every
    answer is an exit status and a report (belay's crates/protocol)."""

    def __init__(self, host):
        self.folder = Path(host["folder"])
        self.file = self.folder / ".engine.json"
        self.state = (
            json.loads(self.file.read_text())
            if self.file.exists()
            else {"running": OLD, "trial": None}
        )

    def answer(self, code, result="ok"):
        self.file.write_text(json.dumps(self.state))
        running = self.state["running"]
        report = {
            "protocol": 1,
            "engine": "fake",
            "result": result,
            "boot_id": "b",
            "running": running,
            "booted": running,
            "boot_default": running,
            "boot": {"protection": "none", "armed": False},
        }
        if self.state["trial"]:
            report["trial"] = self.state["trial"]
        return code, report

    def status(self):
        trial = self.state["trial"]
        if trial and trial["phase"] == "activating":
            if (self.folder / "unhealthy").exists():
                return self.rollback("trial")
            trial["phase"] = "awaiting-confirm"
        settled = not trial or trial["phase"] != "activating"
        return self.answer(0 if settled else 75)

    def start(self, system):
        self.state["trial"] = {
            "id": TRIAL,
            "phase": "activating",
            "goal": "switch",
            "confirm": "remote",
            "old": self.state["running"],
            "new": system,
            "seconds_left": 120,
        }
        return self.answer(0, "started")

    def confirm(self):
        trial = self.state["trial"]
        trial["phase"] = "confirmed"
        self.state["running"] = trial["new"]
        link(self.folder / "running", Path(trial["new"]).name)
        return self.answer(0)

    def check(self):
        code, report = self.answer(0)
        return code, {**report, "checks": []}

    def rollback(self, cause="request"):
        trial = self.state["trial"]
        trial["phase"] = "rolled-back"
        trial["rollback"] = {
            "clean": True,
            "exit": 0,
            "failed_units": [],
            "cause": cause,
        }
        trial.pop("seconds_left", None)
        return self.answer(1)

    def run(self, program, verb):
        if verb == "start":
            return self.start(str(Path(program).parent.parent))
        if verb in ("status", "confirm", "rollback", "check"):
            return getattr(self, verb)()
        sys.exit(f"fake belay-host: `{verb}` is not supported")


def run_on(host, command, stdin, root):
    """Runs a command on the host for real: its folder is `/`, and `hostPackages` are on PATH."""
    folder = Path(host["folder"]) / "root"
    uid = "0" if root else str(host["uid"])
    arguments = [
        "bwrap",
        "--die-with-parent",
        "--unshare-user",
        "--uid",
        uid,
        "--gid",
        uid,
    ]
    arguments += ["--bind", str(folder), "/", "--ro-bind", "/nix/store", "/nix/store"]
    arguments += ["--proc", "/proc", "--dev", "/dev", "--chdir", "/", "--clearenv"]
    for name, value in {
        "PATH": os.environ["BELAY_FAKE_HOST_PATH"],
        "HOME": "/root" if uid == "0" else "/home/user",
        "USER": "root" if uid == "0" else "user",
    }.items():
        arguments += ["--setenv", name, value]
    sys.stdout.flush()
    ran = subprocess.run(
        [*arguments, "--", *command], input=stdin, text=True, check=False
    )
    sys.exit(ran.returncode)
