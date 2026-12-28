# The NixOS test driver defines `machine` and `subtest`; switch-common.py and local.py run first.
# ruff: noqa: F821
GO_BACK = "Go back to generation \\d+\\? \\[y/N\\]"

with subtest("a system to go back to"):
    status, output = switch(one, PASSWORD)
    assert status == 0, (status, output)

with subtest(
    "a second switch is refused before it builds, and rollback undoes the first"
):
    status, output = switch(two, PASSWORD)
    assert status == 0, (status, output)
    build_next(slow)
    machine.succeed(
        f"systemd-run --quiet --unit=first --setenv=PATH=/run/current-system/sw/bin belay switch --flake {FLAKE} -- --impure"
    )
    machine.wait_until_succeeds(
        'belay status --json | grep -q \'"phase":"activating"\'', timeout=20
    )
    status, output = switch(one)
    assert status == 3 and "belay rollback" in output, (status, output)
    status, output = terminal(["rollback", "--to", "1"])
    assert status == 3 and "still runs" in output, (status, output)
    status, output = terminal(["rollback"], PASSWORD)
    assert status == 0 and "rolled back: generation" in output, (status, output)
    assert "[y/N]" not in output, output
    wait_until_settled()
    expect_state(two, two)
    first = "journalctl --unit=first --output=cat"
    machine.wait_until_succeeds(f"{first} | grep -q 'why: someone asked for it'")

with subtest("a third system"):
    status, output = switch(slow, PASSWORD)
    assert status == 0, (status, output)

with subtest("rollback asks, goes back to the previous system, and returns"):
    before = generation()
    status, output = terminal(["rollback"], {"wait": GO_BACK, "send": "n\n"})
    assert status == 3 and generation() == before, (status, output)
    machine.succeed("rm -f /tmp/before-steps")
    status, output = terminal(["rollback"], {"wait": GO_BACK, "send": "y\n"}, PASSWORD)
    assert status == 0, (status, output)
    assert f"went back to generation {before - 1}" in output, output
    assert f"now also generation {generation()}" in output, output
    assert "/nix/store/" not in output, output
    expect_state(two, two)
    machine.succeed("test -e /tmp/before-steps")
    status, output = terminal(["rollback"], {"wait": GO_BACK, "send": "y\n"}, PASSWORD)
    assert status == 0, (status, output)
    expect_state(slow, slow)

with subtest("rollback after a failed switch says that it was rolled back already"):
    status, output = switch(broken, PASSWORD)
    assert status == 1, (status, output)
    wait_until_settled()
    status, output = terminal(["rollback"], {"wait": GO_BACK, "send": "\n"})
    assert status == 3 and "already rolled back" in output, (status, output)
    expect_state(slow, slow)

with subtest(
    "--goal boot keeps the system for the next boot, and rollback takes it back"
):
    status, output = switch(one, PASSWORD, options=["--goal", "boot"])
    assert status == 0 and "next boot" in output, (status, output)
    expect_state(slow, one)
    output = machine.succeed(as_ops("belay status"))
    [_, row] = output.splitlines()
    assert row.split()[:2] == ["machine", "(here)"] and " needed " in row, output
    status, output = terminal(["rollback"], {"wait": GO_BACK, "send": "y\n"}, PASSWORD)
    assert status == 0, (status, output)
    assert "boots next again" in output, output
    expect_state(slow, slow)
    [_, row] = machine.succeed(as_ops("belay status")).splitlines()
    assert row.split()[3:5] == ["same", "no"], row

with subtest("rollback from a tested system goes to the profile's"):
    machine.succeed(f"{broken}/bin/switch-to-configuration test || true")
    assert current() == broken, current()
    status, output = terminal(["rollback"], {"wait": GO_BACK, "send": "y\n"}, PASSWORD)
    assert status == 0, (status, output)
    expect_state(slow, slow)

with subtest("a broken flake does not stop a rollback"):
    machine.succeed("rm -f /tmp/before-steps", "install -d -o ops /home/ops/broken")
    machine.succeed("echo '{' >/home/ops/broken/flake.nix")
    status, output = terminal(
        ["rollback", "--flake", "/home/ops/broken"],
        {"wait": GO_BACK, "send": "y\n"},
        PASSWORD,
    )
    assert status == 0 and "in this folder instead" in output, (status, output)
    machine.succeed("test -e /tmp/before-steps")

with subtest(
    "status shows this machine also with a broken flake, or named and with none"
):
    status, output = terminal(["status", "--flake", "/home/ops/broken"])
    assert status == 1 and "showing only this machine" in output, (status, output)
    assert "machine (here)" in output, output
    status, output = terminal(["status"])
    assert status == 0 and "no flake.nix" in output, (status, output)
    status, output = machine.execute(as_ops("BELAY_FLAKE=config belay status 2>&1"))
    assert status == 2 and "absolute path" in output, (status, output)
    status, output = terminal(["status", "machine", "--flake", "/home/ops/broken"])
    assert status == 0 and "error" not in output, (status, output)
    status, output = terminal(["status", "--flake", FLAKE])
    assert status == 0 and "showing only" not in output, (status, output)

with subtest("--to names a generation and does not ask"):
    status, output = terminal(["rollback", "machine", "--to", "1"], PASSWORD)
    assert status == 0 and "[y/N]" not in output, (status, output)
    expect_state(base, base)
    status, output = terminal(["rollback", "--to", "999"])
    assert status == 2 and "no generation 999" in output, (status, output)

with subtest("a generation without an engine is refused with the plain commands"):
    machine.succeed(f"nix-env -p {PROFILE} --set {no_engine}")
    number = generation()
    machine.succeed(f"nix-env -p {PROFILE} --set {base}")
    status, output = terminal(["rollback"])
    assert status == 3, (status, output)
    assert f"--switch-generation {number}" in output, output
    expect_state(base, base)

with subtest("generations lists system generations and check runs local checks"):
    gens_out = machine.succeed(as_ops("belay generations"))
    assert "running" in gens_out and "no belay" in gens_out, gens_out
    gens_json = json.loads(machine.succeed(as_ops("belay generations --json")))
    assert gens_json["type"] == "generations", gens_json
    assert any(g["running"] for g in gens_json["generations"]), gens_json
    assert any(not g["has_engine"] for g in gens_json["generations"]), gens_json
    status, output = terminal(["check"], PASSWORD)
    assert status == 0 and "machine" in output, (status, output)
    check_json = json.loads(machine.succeed("belay check --json"))
    assert check_json["type"] == "check" and check_json["exit"] == 0, check_json
