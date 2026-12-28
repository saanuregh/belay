"""Helpers for the end-to-end tests of the built `belay` against the fake `nix` and `ssh` of testkit/,
first on PATH.

The fakes record their argv, environment and stdin in STUB_LOG and answer from fixtures: the
hosts' SSH behaviour comes from HOSTS (written to STUB_HOSTS per run). belay runs in a small Git
repository, whose metadata is read by real Nix; the hosts are not evaluated.
"""

import contextlib
import fcntl
import json
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from collections import namedtuple
from pathlib import Path


def hide_this_machine():
    """Outside the Nix sandbox belay finds the engine of the machine that runs the tests, and counts that
    machine as one more host. Starts the tests again where the folder of the engine is empty; only they
    see that."""
    engine = Path("/run/current-system/bin")
    if not (engine / "belay-host").exists():
        return
    hidden = 'mount -t tmpfs none "$0" && exec setpriv --inh-caps=-all --ambient-caps=-all "$@"'
    namespace = ["unshare", "--user", "--map-current-user", "--keep-caps", "--mount"]
    os.execvp(
        namespace[0], [*namespace, "sh", "-c", hidden, str(engine), *sys.orig_argv]
    )


hide_this_machine()

BELAY = os.environ["BELAY"]
STUBS = os.environ["STUBS"]
FIXTURES = Path(os.environ["FIXTURES"])
REAL_NIX = os.environ["REAL_NIX"]

OPERATOR_KEY = "operator-1:b3BlcmF0b3Iga2V5"
CACHE_KEY = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="
TOPLEVELS = json.loads((FIXTURES / "toplevels.json").read_text())


def report(**extra):
    return {
        "protocol": 1,
        "engine": "1.0.0",
        "result": "ok",
        "boot_id": "b",
        "running": "/nix/store/r",
        "booted": "/nix/store/r",
        **extra,
    }


def awaiting_confirm():
    trial = {
        "id": "20261221T101500Z",
        "phase": "awaiting-confirm",
        "goal": "switch",
        "confirm": "remote",
        "old": "/nix/store/o",
        "new": "/nix/store/n",
        "seconds_left": 120,
    }
    return {"exit": 0, "report": report(trial=trial)}


def hosts(**changes):
    """The fixture hosts by address: canary logs in as root and runs an engine with one-shot
    protection; web-1's login is a trusted Nix user; web-2 logs in as `deploy` and trusts the
    operator's signing key; gw needs no sudo password and has no `nix config`."""
    fixture = {
        "canary": {
            "uid": 0,
            "keys": [CACHE_KEY],
            "engine": {
                "exit": 0,
                "report": report(
                    boot={
                        "protection": "oneshot",
                        "resolved_from": "auto",
                        "armed": False,
                    }
                ),
            },
        },
        "web-1": {
            "uid": 1000,
            "trusted": True,
            "keys": [CACHE_KEY],
            "sudo": "pw-web-1",
        },
        "web-2": {"uid": 1000, "keys": [CACHE_KEY, OPERATOR_KEY], "sudo": "pw-web-2"},
        "gw.tail.example.net": {
            "uid": 1000,
            "keys": None,
            "engine": {
                "exit": 0,
                "report": report(boot={"protection": "none", "armed": False}),
            },
            "sudo": "nopasswd",
        },
    }
    for address, change in changes.items():
        fixture[address.replace("_", "-")] = {
            **fixture[address.replace("_", "-")],
            **change,
        }
    return fixture


def git(repository, *arguments):
    """Runs git in a test repository and returns what it prints."""
    return subprocess.run(
        [
            "git",
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            # A commit starts maintenance in the background, whose lock file breaks a copy.
            "-c",
            "maintenance.auto=false",
            "-C",
            str(repository),
            *arguments,
        ],
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def make_repository(folder):
    folder.mkdir(parents=True)
    (folder / "flake.nix").write_text("{ outputs = _: { }; }\n")
    git(folder, "init", "-q", "-b", "main")
    git(folder, "add", "-A")
    git(folder, "commit", "-qm", "start")


# Copied for every run, which is faster than making one.
REPOSITORY = Path(tempfile.mkdtemp()) / "repository"
make_repository(REPOSITORY)


def reads_settings(call):
    """Whether a `nix` call evaluates the settings or fetches their programs."""
    argv = call["argv"]
    return any("belaySettings" in word for word in argv) or "--out-link" in argv


# What `nix flake metadata` says about a flake on GitHub.
REMOTE = json.dumps(
    {
        "url": "github:o/r/abc",
        "resolved": {"type": "github", "owner": "o", "repo": "r"},
        "revision": "abc",
    }
)


class Run:
    def __init__(self, process, calls):
        self.code = process.returncode
        self.out = process.stdout
        self.err = process.stderr
        self.calls = calls

    def argv(self, program):
        return [call["argv"] for call in self.calls if call["program"] == program]

    def ssh(self):
        return [call for call in self.calls if call["program"] == "ssh"]

    def nix(self, verb):
        """The `nix` calls with `verb`, except those that read the settings."""
        return [
            call["argv"]
            for call in self.calls
            if call["program"] == "nix"
            and verb in call["argv"]
            and not reads_settings(call)
        ]

    def settings_reads(self):
        return [
            call["argv"]
            for call in self.calls
            if call["program"] == "nix" and reads_settings(call)
        ]


@contextlib.contextmanager
def prepared(
    inventory="inventory.json", program=BELAY, env=None, fixture=None, settings=None
):
    """A scratch directory with the stubs' inputs; yields the environment and the call log.

    `inventory` names a file in FIXTURES or is the evaluated inventory itself (a dict). `settings`
    is the value of the flake's settings, `{}` for a flake without any."""
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch) / "calls"
        log.touch()
        hosts_file = Path(scratch) / "hosts.json"
        hosts_file.write_text(json.dumps(fixture or hosts()))
        state = Path(scratch) / "state"
        state.mkdir()
        shutil.copytree(REPOSITORY, Path(scratch) / "repository")
        key = Path(scratch) / "key.pub"
        key.write_text(OPERATOR_KEY + "\n")
        if isinstance(inventory, dict):
            inventory_file = Path(scratch) / "inventory.json"
            inventory_file.write_text(json.dumps(inventory))
        else:
            inventory_file = FIXTURES / inventory
        environment = {
            "PATH": f"{STUBS}:{os.environ['PATH']}",
            "HOME": scratch,
            "STUB_LOG": str(log),
            "STUB_NIX_OUTPUT": str(inventory_file),
            "STUB_HOSTS": str(hosts_file),
            "STUB_STATE": str(state),
            "STUB_TOPLEVELS": str(FIXTURES / "toplevels.json"),
            "STUB_BELAY": program,
            "STUB_SETTINGS": str(Path(scratch) / "settings.json"),
            "REAL_NIX": REAL_NIX,
        }
        if settings is None:
            settings = {
                "build": {"signingPublicKeyFile": str(key)},
                "sudo": {"passwordCommand": ["pw"]},
            }
        declared = {
            "value": settings,
            "drv": "/nix/store/ssssssssssssssssssssssssssssssss-belay-settings.json.drv",
        }
        Path(environment["STUB_SETTINGS"]).write_text(
            json.dumps(declared if settings else {})
        )
        environment.update(env or {})
        yield environment, log


def calls_in(log):
    """The calls so far, also while belay runs: the fakes hold the lock while they write one."""
    with open(log) as file:
        fcntl.flock(file, fcntl.LOCK_SH)
        return [json.loads(line) for line in file]


def repository(log):
    """The test repository of the run with this log."""
    return log.parent / "repository"


def belay(*args, program=BELAY, stdin=None, cwd=None, **options):
    with prepared(program=program, **options) as (environment, log):
        process = subprocess.run(
            [program, *args],
            check=False,
            env=environment,
            cwd=cwd or repository(log),
            input=stdin,
            stdin=None if stdin is not None else subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )
        calls = calls_in(log)
    return Run(process, calls)


def during(*args, when, act, timeout=60, stderr=subprocess.PIPE, **options):
    """Runs belay in its own process group, as a terminal's foreground job, and calls `act` with its
    process once `when` holds for the calls so far."""
    with prepared(**options) as (environment, log):
        process = subprocess.Popen(
            [BELAY, *args],
            env=environment,
            cwd=repository(log),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=stderr,
            text=True,
            start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 60
            while not when(calls_in(log)):
                if time.monotonic() > deadline:
                    raise AssertionError("belay never came to that point")
                time.sleep(0.05)
            act(process)
            process.stdout, process.stderr = process.communicate(timeout=timeout)
        finally:
            if process.returncode is None:
                os.killpg(process.pid, signal.SIGKILL)
                process.communicate()
        calls = calls_in(log)
    return Run(process, calls)


def on_terminal(*args, answers=(), size=(40, 120), timeout=60, **options):
    """Runs belay on a terminal of its own. `answers` are (text, keys): the keys are typed once the text
    is on the screen, one pair after the other; a third value is how many seconds later. Instead of keys, a
    function gets the terminal. `out` is all that was drawn, `raw` with its escape sequences."""
    with prepared(**options) as (environment, log):
        environment = {**environment, "TERM": "xterm-256color"}
        folder = repository(log)
        child, terminal = pty.fork()
        if child == 0:
            os.chdir(folder)
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", *size, 0, 0))
            os.execve(BELAY, [BELAY, *args], environment)
        raw, seen, answers = b"", 0, list(answers)
        deadline = time.monotonic() + timeout
        while True:
            ready, _, _ = select.select([terminal], [], [], 0.2)
            if ready:
                try:
                    chunk = os.read(terminal, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                raw += chunk
            if answers and answers[0][0].encode() in raw[seen:]:
                # A prompt draws its text before it reads keys.
                _, keys, *later = answers.pop(0)
                time.sleep(later[0] if later else 0.3)
                seen = len(raw)
                if callable(keys):
                    keys(terminal)
                else:
                    os.write(terminal, keys.encode())
            if time.monotonic() > deadline:
                os.kill(child, signal.SIGKILL)
                break
        _, status = os.waitpid(child, 0)
        os.close(terminal)
        calls = calls_in(log)
    text = raw.decode(errors="replace").replace("\r\n", "\n")
    run = Run(subprocess.CompletedProcess([], 0), calls)
    run.code, run.raw, run.err = os.waitstatus_to_exitcode(status), text, ""
    run.out = re.sub(
        r"\x1b(\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\))", "", text
    )
    return run


def ctrl_c_while_stalled(terminal):
    """Types Ctrl-C on a terminal that takes no output, as over a stalled connection. After Ctrl-S it would
    take output again."""
    stalled = os.open(os.ptsname(terminal), os.O_RDWR | os.O_NOCTTY)
    termios.tcflow(stalled, termios.TCOOFF)
    os.close(stalled)
    os.write(terminal, b"\x03")


def ctrl_c(process):
    """The terminal's Ctrl-C reaches every process of the foreground group."""
    os.killpg(process.pid, signal.SIGINT)


def table(text):
    """The words of each row, down to the notes below the table."""
    return [line.split() for line in text.partition("\n\n")[0].splitlines()]


def plan_rows(run):
    [line] = run.out.splitlines()
    return {row["host"]: row for row in json.loads(line)["hosts"]}


Ended = namedtuple("Ended", "word build runs boots said")


def ended(run):
    """How the deploy says each host ended, from its lines: `HOST: WORD; …; build B; runs R, boots D`."""
    line = re.compile(r"([^ :]+): ([^;]+)((?:; .*)?); runs (\S+), boots (\S+)")
    hosts = {}
    for found in filter(None, map(line.fullmatch, run.out.splitlines())):
        host, word, said, runs, boots = found.groups()
        *said, build = said.removeprefix("; ").split("; ") if said else [""]
        if not build.startswith("build "):
            said, build = [*said, build], "build -"
        said = "; ".join(filter(None, said))
        hosts[host] = Ended(word, build.removeprefix("build "), runs, boots, said)
    return hosts


# The phases in which the engine's `status` exits 0: nothing goes on by itself.
SETTLED = ("awaiting-confirm", "confirmed", "rolled-back")
TRIAL_ID = "20261221T120000Z"


def new(host):
    return TOPLEVELS[host]["out"]


def answer(code, **report_fields):
    return {"exit": code, "report": report(**report_fields)}


def trial(host, phase, seconds_left=120, **extra):
    return {
        "id": TRIAL_ID,
        "phase": phase,
        "goal": "switch",
        "confirm": "remote",
        "old": "/nix/store/r",
        "new": new(host),
        "seconds_left": seconds_left,
        **extra,
    }


def engine(host, statuses=("awaiting-confirm",), restart=None, boot=None, **extra):
    """A fake engine for `host`'s `trial` object: `start` arms a trial, `status` walks through
    `statuses` (a phase, or a full answer), and `confirm` keeps the new system, reporting
    `restart` and `boot`."""

    def status(phase):
        if isinstance(phase, dict):
            return phase
        code = 0 if phase in SETTLED else 75
        return answer(code, trial=trial(host, phase))

    kept = {"running": new(host), "boot_default": new(host)}
    if restart is not None:
        kept["restart"] = restart
    if boot is not None:
        kept["boot"] = boot
    fake = {
        "start": answer(0, result="started", trial=trial(host, "activating")),
        "status": {
            "start": [status(phase) for phase in statuses],
            "confirm": [answer(0, trial=trial(host, "confirmed"), **kept)],
            "rollback": [rolled_back(host)],
        },
        "confirm": answer(0, trial=trial(host, "confirmed"), **kept),
        "rollback": rolled_back(host),
    }
    fake.update(extra)
    return fake


def rolled_back(host, clean=True, cause=None, **extra):
    """`cause` is absent from the answer of an older engine; `extra` is more of the trial."""
    rollback = {"clean": clean, "exit": 0 if clean else 4, "failed_units": []}
    if cause:
        rollback["cause"] = cause
    ended = trial(host, "rolled-back", seconds_left=None, rollback=rollback, **extra)
    return answer(
        1 if clean else 4,
        trial=ended,
        boot_default="/nix/store/r",
    )


def deploying(**trials):
    """The fixture hosts, each with a fake engine (`hosts()` changes by address)."""
    fixture = hosts()
    names = {"gw": "gw.tail.example.net"}
    for host in ["canary", "web-1", "web-2", "gw"]:
        fixture[names.get(host, host)]["trial"] = engine(host)
    for host, fake in trials.items():
        fixture[names.get(host.replace("_", "-"), host.replace("_", "-"))]["trial"] = (
            fake
        )
    return fixture


def inventory(**changes):
    """The fixture inventory with `deploy` changes per host (dict merge, one level deep)."""
    evaluated = json.loads((FIXTURES / "inventory.json").read_text())
    for host, change in changes.items():
        deploy = evaluated[host.replace("_", "-")]["deploy"]
        for key, value in change.items():
            if isinstance(value, dict) and isinstance(deploy.get(key), dict):
                deploy[key] = {**deploy[key], **value}
            else:
                deploy[key] = value
    return evaluated


def engine_calls(run, verb=None):
    """The fake engine's calls as (address, verb, argv after sudo, stdin)."""
    found = []
    for call in run.ssh():
        command = call["command"]
        if command[:1] == ["sudo"]:
            command = command[7:]
        if (
            command[:1]
            and command[0].endswith("/bin/belay-host")
            and verb in (None, command[1])
        ):
            found.append((call["address"], command[1], command, call))
    return found


def index_of(run, predicate):
    for index, call in enumerate(run.calls):
        if predicate(call):
            return index
    raise AssertionError("no such call")


ALL = ["canary", "web-1", "web-2", "gw"]
# The privileged commands' sudo, which reads the password from stdin.
STDIN_SUDO = ["sudo", "-k", "--prompt=", "--stdin"]


def hook(name, *specs):
    return ["hook", name, *specs]


def settings(password=True, **hooks):
    """Settings with these hooks, each given as its command."""
    chosen = {
        "hooks": {
            point: {name: {"command": command} for name, command in named.items()}
            for point, named in hooks.items()
        }
    }
    if password:
        chosen["sudo"] = {"passwordCommand": ["pw"]}
    return chosen


def hook_calls(run, point=None):
    return [
        call
        for call in run.calls
        if call["program"] == "hook" and point in (None, call["point"])
    ]


def is_engine(verb, address=None):
    def matches(call):
        if call["program"] != "ssh":
            return False
        command = call["command"]
        if command[:1] == ["sudo"]:
            command = command[7:]
        return (
            bool(command)
            and command[0].endswith("/bin/belay-host")
            and command[1] == verb
            and address in (None, call["address"])
        )

    return matches
