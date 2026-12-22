"""Helpers for the end-to-end tests of the built `belay` against stub `nix` and `ssh` first on PATH.

The stubs record their argv, environment and stdin in STUB_LOG and answer from fixtures: the
hosts' SSH behaviour comes from HOSTS (written to STUB_HOSTS per run). Nothing real is evaluated
except the `--apply` function, which runs once with real Nix on a dummy store over fake
configurations.
"""

import contextlib
import json
import os
import subprocess
import tempfile
from pathlib import Path

BELAY = os.environ["BELAY"]
CONFIGURED = os.environ["CONFIGURED"]
SETTINGS_FILE = os.environ["SETTINGS_FILE"]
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
    return {"exit": 75, "report": report(trial=trial)}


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
        return [
            call["argv"]
            for call in self.calls
            if call["program"] == "nix" and verb in call["argv"]
        ]


@contextlib.contextmanager
def prepared(
    inventory="inventory.json", program=BELAY, env=None, fixture=None, settings=None
):
    """A scratch directory with the stubs' inputs; yields the environment and the call log.

    `inventory` names a file in FIXTURES or is the evaluated inventory itself (a dict)."""
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch) / "calls"
        log.touch()
        hosts_file = Path(scratch) / "hosts.json"
        hosts_file.write_text(json.dumps(fixture or hosts()))
        state = Path(scratch) / "state"
        state.mkdir()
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
        }
        if program == BELAY:
            settings_file = Path(scratch) / "settings.json"
            chosen = settings or {
                "schema": 1,
                "build": {"signingPublicKeyFile": str(key)},
                "sudo": {"passwordCommand": ["pw"]},
            }
            settings_file.write_text(json.dumps(chosen))
            environment["BELAY_SETTINGS"] = str(settings_file)
        environment.update(env or {})
        yield environment, log


def calls_in(log):
    return [json.loads(line) for line in log.read_text().splitlines()]


def belay(*args, program=BELAY, stdin=None, **options):
    with prepared(program=program, **options) as (environment, log):
        process = subprocess.run(
            [program, *args],
            check=False,
            env=environment,
            input=stdin,
            stdin=None if stdin is not None else subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )
        calls = calls_in(log)
    return Run(process, calls)


def table(text):
    return [line.split() for line in text.splitlines()]


def summary(run):
    """The deploy's summary table by host: host, build, trial, restart, runs, boots."""
    rows = table(run.out)
    header = rows.index(["host", "build", "trial", "restart", "runs", "boots"])
    return {row[0]: row for row in rows[header + 1 :]}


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
        code = 0 if phase in ("confirmed", "rolled-back") else 75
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


def rolled_back(host, clean=True):
    rollback = {"clean": clean, "exit": 0 if clean else 4, "failed_units": []}
    return answer(
        1 if clean else 4,
        trial=trial(host, "rolled-back", seconds_left=None, rollback=rollback),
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
