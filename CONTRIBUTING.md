# Contributing

[`AGENTS.md`](AGENTS.md) has the rules the code follows; they hold for people too. The most important one: the
boot default is only ever a system that has booted, or one the boot loader can fall back from.

```sh
nix develop          # cargo, clippy, nixfmt, ruff, shellcheck, python3, jq, cargo-audit
cargo test --workspace
nix fmt
nix build .#checks.x86_64-linux.e2e -L          # the deploy command against fake hosts
nix build .#checks.x86_64-linux.vm-trial -L     # one VM test; needs KVM
```

- A bug fix comes with a test that fails without it. `tests/e2e` covers the deploy command, `tests/vm` what
  needs systemd or a boot loader, and unit tests the pure logic.
- Change the README and `docs/` in the same commit as the behaviour.
- The engine and the protocol are MIT, the command is GPL-3.0-only; a contribution takes the licence of the
  crate it changes.
