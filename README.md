# belay

Safety-first deploys for NixOS hosts you can't afford to lose.

> Pre-release: everything below is built and tested in NixOS VM tests, but has not run on real
> fleets yet. Expect changes before 1.0.

belay tries a new system before keeping it:

- A rollback timer is armed on the host **before** anything changes. If the switch hangs, or the
  new system is never confirmed, the host goes back to the old system by itself.
- The new system must pass its health checks, declared in Nix, for a while without units
  restarting, and outside-in checks from your machine must pass over a **fresh** SSH login, so a
  lockout is caught before it is kept.
- A new kernel or initrd is booted once before it becomes the boot default. A failed boot falls
  back to the old default.
- Deploys log in as a normal user. Sudo passwords reach `sudo --stdin` only, never argv, the
  environment or a file.

## Layers

| Layer | What you use | For |
|---|---|---|
| Engine | `belay.*` options (`nixosModules.engine`) | any host; works with any deploy tool |
| Deploy command | `belay` (`belay.deploy.*` options, `belay.lib.mkDeploy`) | pushing from your machine or CI |
| Shim | `belay.shim.enable` | nixos-rebuild, nh, colmena, clan, comin, wire, `system.autoUpgrade` unchanged; deploy-rs with [one profile change](docs/integrations.md#deploy-rs) |

## Smallest setup

```nix
{
  inputs.belay.url = "github:saanuregh/belay";
  outputs = { nixpkgs, belay, ... }: {
    nixosConfigurations.box = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [ ./configuration.nix belay.nixosModules.default { belay.enable = true; } ];
    };
  };
}
```

```sh
nix run github:saanuregh/belay -- deploy box
```

`box` is reached over SSH by its attribute name. Every `nixosConfigurations` host with
`belay.enable` can be deployed; others are ignored.

## Declaring health and rollout

```nix module
{
  belay = {
    enable = true;
    checks.web.unit = "nginx.service";
    checks.api.script = "curl -fsS http://127.0.0.1:8080/health";
    deploy = {
      addresses = [ "gw.tail.example.net" "192.168.1.1" ];
      user = "deploy";
      wave = 900;
      tags = [ "edge" ];
      checks.https.command = [ "curl" "-fsS" "https://{address}/" ];
      restart.when = "ask";
    };
  };
}
```

- `checks` run on the host; `deploy.checks` run on your machine before the confirm.
- Lower `wave`s go first, and a failure stops later waves: put a canary early and the host whose
  failure cuts your access last.
- `belay.deploy.*` is read only by the deploy command and never changes the system's build.
- A non-root `deploy.user` needs sudo for `env`, with or without a password: belay runs every root
  command as `sudo -k --stdin -- env -- …`, so a sudoers rule for other commands only does not
  count.

Operator settings (sudo passwords, signing key, hooks) live in your own wrapper:

```nix
belay.lib.mkDeploy {
  inherit pkgs;
  settings = {
    sudo.passwordCommand = [ "my-password-helper" ];
    build.signingPublicKeyFile = "/var/lib/nix-cache/key.pub";
    hooks.beforeRun."10-clean-tree" = [ "git" "diff" "--quiet" ];
  };
}
```

## Commands

```text
belay plan    SEL…|--all            what would happen, per wave
belay build   SEL…|--all            build and copy, change nothing
belay deploy  SEL…|--all            build, copy, try, confirm or roll back, wave by wave
belay status  SEL…|--all            what each host runs, boots and owes
belay restart SEL…                  a protected restart into a staged system
belay confirm HOST / rollback HOST  settle a trial by hand
belay exec    SEL… [--sudo] -- CMD  run a command on hosts
```

`SEL` is a host name, a glob with `*`, or `@tag`. `--json` prints one JSON line per host, then a
summary. Exit codes: 0 as wanted (an owed restart is reported, not a failure), 1 failed and
cleanly back, 2 usage, 3 refused before any change, 4 needs a human, 130 interrupted.

## What belay does not do

- A rollback restores the configuration, not data: migrations, written files and other state
  changed during the trial stay.
- Health means what your checks say. With no checks, a trial only proves that the switch finished,
  no unit failed and the host can still be reached.
- A power cut while a new kernel is staged boots the new kernel once; if it fails, the old
  default boots.

## Documentation

- [Boot protection](docs/boot-protection.md): restarts, staging and the boot check.
- [Hooks](docs/hooks.md): operator hooks, host hooks and `belay exec`.
- [Integrations](docs/integrations.md): the engine under other deploy tools.
- [Migrating](docs/migrating.md): from colmena, deploy-rs or nixos-rebuild.

## License

MIT
