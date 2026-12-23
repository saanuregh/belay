# Working on belay

belay is a safety-first deploy framework for NixOS: an on-host engine (`belay-host`, the
`belay.*` NixOS options), a deploy command (`belay`, the `belay.deploy.*` options and
the `belaySettings` flake output that `belay.lib.mkSettings` makes), `belay switch` for the machine it
runs on (`crates/deploy/src/local.rs`), and a shim for other deploy tools.

Docs: `README.md` (overview, options, commands), `docs/boot-protection.md`, `docs/hooks.md`,
`docs/integrations.md`, `docs/migrating.md`. Update them in the same change as the behaviour.
A ```` ```nix module ```` block in any of them is evaluated by `checks.<system>.doc-snippets`.

## Rules

- The boot default is only a system that has booted on this machine, or one the loader can fall
  back from. Never make an untested kernel, initrd or device tree the default by another path.
- The rollback must work without the belay binary and without the new closure: it uses only the
  old system's `switch-to-configuration`, `sh`, coreutils, `systemctl`, and the loader's own tools
  (`bootctl`, `grub-editenv`). Its shell lives in `crates/host/src/rollback.sh`, checked by
  `checks.<system>.shellcheck`.
- Secrets never go in argv, environment variables or files: sudo passwords reach `sudo --stdin`
  only, and hooks get a capability (`BELAY_SESSION`), never a password.
- The JSON protocol (`crates/protocol`) only gains fields within a protocol version. The unit-name
  pattern `belay-rollback-*.timer` is a contract between versions.
- A setting in `belaySettings` never changes its type or meaning; it gets a new name. An installed
  belay may be older than the flake: it rejects names it does not know, and takes an absent one for
  off, so `nix/mk-settings.nix` leaves out only off values. The structs of the settings and of
  `belay.deploy` all have `deny_unknown_fields`, for the same reason.
- A local switch reads no `belaySettings` and drives the target's engine only through `start`,
  `status` and `rollback` (`crates/host/src/local.rs`), so an older belay can install a newer one and
  go back to an older engine.
- belay never changes the operator's working tree, index, branches or lock file
  (`crates/deploy/src/snapshot.rs`).
- No product logic: nothing knows about a particular secrets manager, VPN or host role. Setups
  extend belay through checks, hooks and settings.
- Keep source files under about 600 lines. Pure logic (decisions, parsing, ordering, rendering)
  lives apart from code that runs commands, so it is unit-tested without systemd.

## Build and test

```sh
git add -N .                     # flakes only see tracked files
nix fmt
nix flake check -L --max-silent-time 900
nix build .#checks.x86_64-linux.<name> -L   # one check
```

The deploy command's tests (`tests/e2e`) and `lib.fakeHosts` share the fake `ssh` and `nix` in
`testkit/`.

Never use `path:` flake references. VM tests need KVM. The VM that builds a test's disk image
sometimes hangs without output when several run at once; `--max-silent-time` fails it after 15
minutes, and the check passes when rerun.
