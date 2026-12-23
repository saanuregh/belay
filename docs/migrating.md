# Migrating

belay reads hosts from your normal `nixosConfigurations`; there is no separate hive or node list.
Import `belay.nixosModules.default`, set `belay.enable = true`, and move each tool's per-host
settings into `belay.deploy.*`. To keep your current tool, use the [shim](integrations.md)
instead.

## From colmena

| colmena | belay |
|---|---|
| `deployment.targetHost` | `belay.deploy.addresses` (a list, tried in order; default: the attribute name) |
| `deployment.targetUser` | `belay.deploy.user` (a non-root user deploys through sudo) |
| `deployment.tags`, `--on @tag` | `belay.deploy.tags`, `belay deploy @tag` |
| `deployment.buildOnTarget` | `belay.deploy.buildOn = "target"` |
| `deployment.keys` | not supported: belay uploads no secrets; use sops-nix or agenix |
| `deployment.allowLocalDeployment` | `belay switch` for the machine you sit at (`belay deploy` reaches remote hosts) |
| `colmena apply --parallel 10` | `belay deploy --parallel N` (default 1) and `belay.deploy.wave` |
| `colmena apply --reboot` | `belay.deploy.restart.when` or `belay deploy --restart`, only when needed |
| `colmena exec` | `belay exec` |

## From deploy-rs

| deploy-rs | belay |
|---|---|
| `deploy.nodes.<n>.hostname` | `belay.deploy.addresses` in host `<n>` |
| `sshUser` | `belay.deploy.user` |
| `remoteBuild` | `belay.deploy.buildOn = "target"` |
| `magicRollback`, `autoRollback` | always on: the trial |
| `activationTimeout` | `belay.activationTimeout` (300 s) |
| `confirmTimeout` | `belay.timeout` (180 s, the confirm window) |
| `sshOpts` | your SSH configuration |
| profiles other than `system` | not supported |

## From nixos-rebuild

| nixos-rebuild | belay |
|---|---|
| `--target-host user@host` | `belay.deploy.addresses`, `belay.deploy.user` |
| `--use-remote-sudo` / `--ask-sudo-password` | a non-root `user`, and `sudo.passwordCommand` in `belaySettings` or a prompt |
| `--build-host` | `belay.deploy.buildOn` |
| `switch` | `belay switch` for the machine you are on, `belay deploy` for others |
| `build`, `--rollback` | `belay build`, `belay rollback` |
| `boot` | `belay switch --goal boot` for the machine you are on, `belay deploy --goal boot` for others (tried once at the next boot when the protection allows) |

## From nh

| nh | belay |
|---|---|
| `nh os switch`, `nh os boot` | `belay switch`, `belay switch --goal boot` |
| `nh os build` | `belay build` |
| `--ask`, `--hostname` | `--ask`, `--host` |
| `nh os rollback` | `belay rollback` |
| `NH_FLAKE` | `BELAY_FLAKE` |
| Nix's options | after `--` |
| `nh os test`, `--specialisation` | `nixos-rebuild test`, with or without `--specialisation` |
| `nh clean` | NixOS's `services.angrr` with `nix.gc.automatic` |

nh leaves the new system running when one of its services fails to start; belay goes back to the old
one.

## What changes in behaviour

- A deploy succeeds only after the new system passed its checks and was confirmed over a fresh
  login. A deploy that used to "succeed" with a broken service now rolls back and exits 1, unless
  the service's check has `required = false`.
- One host at a time by default, wave by wave; a failed host stops later waves unless
  `--keep-going`.
- A new kernel is not the boot default after the deploy. It is staged and committed after its
  first successful boot; `belay status` shows what each host runs and boots next, and whether it
  needs a restart.
