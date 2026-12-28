# Helpers of the tests of the machine itself, and its start. The NixOS test driver defines
# `machine` and `values`; switch-common.py runs first.
# ruff: noqa: F821
import json
import shlex

PASSWORD = {"wait": "password for ops:", "send": "ops-sudo-secret\n"}
CTRL_C = "\x03"
# The terminal takes no output from then on.
CTRL_S = "\x13"
FLAKE = "/home/ops/config"
# The test's flake names a store path, which pure evaluation refuses.
SWITCH = ["switch", "--flake", FLAKE]
IMPURE = ["--", "--impure"]


def as_ops(command):
    return f"su - ops -c {shlex.quote(command)}"


def terminal(arguments, *steps, root=False, **options):
    """Runs belay as ops, or as root, on a terminal; returns its exit status and output."""
    job = json.dumps({"argv": ["belay", *arguments], "steps": list(steps), **options})
    command = f"python3 {values['terminal']} {shlex.quote(job)}"
    printed = machine.succeed(command if root else as_ops(command))
    result = json.loads(printed.splitlines()[-1])
    print(result["output"])
    return result["status"], result["output"]


def switch(system, *steps, options=()):
    build_next(system)
    return terminal([*SWITCH, *options, *IMPURE], *steps)


def build_next(system):
    machine.succeed(f"echo -n {system} >{FLAKE}/system")


def generation():
    link = machine.succeed(f"readlink {PROFILE}").strip()
    return int(link.removeprefix("system-").removesuffix("-link"))


def last_trial():
    output = machine.succeed(as_ops("belay status --json"))
    return json.loads(output)["report"]["trial"]


def expect_state(running, boots):
    assert (current(), profile()) == (running, boots), (current(), profile())


machine.start()
machine.wait_for_unit("multi-user.target")
machine.wait_for_unit("belay-boot-check.service")
base = current()
one, two, slow, broken, unready, no_engine, inhibited, init_interface = (
    machine.succeed(f"readlink -f {base}/specialisation/{name}").strip()
    for name in [
        "one",
        "two",
        "slow",
        "broken",
        "unready",
        "no-engine",
        "inhibited",
        "init-interface",
    ]
)
machine.succeed(f"nix-env -p {PROFILE} --set {base}")
machine.succeed(f"install -d -o ops {FLAKE}")
machine.succeed(
    f"""cat >{FLAKE}/flake.nix <<'END'
{{
  outputs = _: {{
    nixosConfigurations.machine.config.system.build.toplevel =
      builtins.storePath (builtins.readFile ./system);
  }};
}}
END"""
)
