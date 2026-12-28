# Helpers of the trial and shim tests. The NixOS test driver defines `machine`.
# ruff: noqa: F821
PROFILE = "/nix/var/nix/profiles/system"
PENDING = (
    "test -z \"$(systemctl list-units --plain --no-legend --state=active 'belay-rollback-*.timer')\" "
    "&& test -z \"$(systemctl list-jobs --plain --no-legend 'belay-*')\""
)


def current():
    return machine.succeed("readlink -f /run/current-system").strip()


def profile():
    return machine.succeed(f"readlink -f {PROFILE}").strip()


def no_pending():
    machine.succeed(PENDING)


def wait_until_settled():
    machine.wait_until_succeeds(PENDING, timeout=120)


def wait_for_running(system, timeout=150):
    machine.wait_until_succeeds(
        f'test "$(readlink -f /run/current-system)" = {system}', timeout=timeout
    )


def bring_timer_near(seconds):
    """Lets the confirm timer of the trial that runs fire `seconds` from now, instead of after the 60 or
    more that belay allows. It is the engine's own timer: systemd counts `OnActiveSec=` anew after a
    reload (`timer` in crates/host/src/script.rs)."""
    timer = machine.succeed(
        "ls /run/systemd/system/belay-rollback-*-confirm.timer"
    ).strip()
    assert len(timer.split()) == 1, timer
    machine.succeed(
        f"sed -i 's/^OnActiveSec=.*/OnActiveSec={seconds}/' {timer}",
        "systemctl daemon-reload",
    )
