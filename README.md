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
| Deploy command | `belay` (`belay.deploy.*` options, a `belaySettings` flake output) | pushing from your machine or CI |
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
    checks.api.url = "http://127.0.0.1:8080/health";
    checks.search = {
      url = "http://127.0.0.1:9200/";
      required = false;
    };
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
- A check is a `unit` that must stay up, or a oneshot run again every round; a `script`, with the
  packages it needs in `path`; or a `url`, through a `unixSocket` if you like, which passes on a
  status below 400.
- A check decides: when it does not pass, the host rolls back. One with `required = false` only
  warns, for a service that starts slowly or needs something outside the host. belay keeps the new
  system, waits up to `belay.bootCheck.timeout` (300 s) for the check to pass, and names it if it
  does not. Ctrl-C ends that wait and the run; the host stays on the new system.
- A unit that fails to start *during* the switch fails the switch, whatever its check says.
- Lower `wave`s go first, and a failure stops later waves: put a canary early and the host whose
  failure cuts your access last.
- `belay.deploy.*` is read only by the deploy command and never changes the system's build.
- A non-root `deploy.user` needs sudo for `env`, with or without a password: belay runs every root
  command as `sudo -k --stdin -- env -- …`, so a sudoers rule for other commands only does not
  count.

## Operator settings

Sudo passwords, your signing key and hooks are settings of the machine you deploy from. They are
an optional output of the same flake, one per system you deploy from:

```nix
belaySettings.x86_64-linux = belay.lib.mkSettings {
  pkgs = nixpkgs.legacyPackages.x86_64-linux;
  settings = {
    requireCommitted = true;
    sudo.passwordCommand = [ "my-password-helper" ];
    build.signingPublicKeyFile = "/var/lib/nix-cache/key.pub";
  };
};
```

| Setting | Default | What it does |
|---|---|---|
| `requireCommitted` | `false` | [deploys only what is committed](#deploying-only-what-is-committed) |
| `sudo.passwordCommand` | `null` | reads host names on stdin, prints `host=password` lines |
| `build.signingPublicKeyFile` | `null` | hosts that trust this key accept systems built here |
| `hooks.<point>.<name>` | none | [programs around a deploy](docs/hooks.md) |
| `runtimeInputs` | `[ ]` | packages on PATH for all of these programs and for outside-in checks |

belay reads them from the flake on every run that needs them, so an installed `belay` always acts
on the current ones. `belay status` never does. `nix flake check` warns about an unknown output
`belaySettings`; that is harmless.

The settings name programs that belay runs on your machine, so `belay --flake REF` trusts `REF` as
`nix run REF` does.

### Installing the command

Add `belay.packages.<system>.default` to your machine's packages. To use it from any folder, name
your flake once:

```nix
environment.variables.BELAY_FLAKE = "/home/me/infra";
```

belay uses `--flake`, else `BELAY_FLAKE` (an absolute path or a flake URL), else the flake in the
current folder or above; with none of them, it stops and says so. When the variable decides, belay
says so, because it also wins inside another checkout of your flake; there, pass `--flake .`.

When the installed belay does not know a setting, a `belay.deploy` option or the hosts' engine, it stops before
changing anything and prints the command that runs the belay your flake locks.

### Deploying only what is committed

With `requireCommitted`, `belay deploy` refuses a checkout with uncommitted or untracked files, then
builds exactly the commit it started from. What you edit during the run is left out, and named.

A `beforeBuild` hook that changes files on purpose names them in its `mayChange`
([hooks](docs/hooks.md#hooks-that-change-files)). Those changes become part of the deploy, and belay
reminds you to commit them. Your branch, index and history stay as they are: belay builds a commit
object that no branch names, so `self.rev` in that system is not a commit of your history.

It needs a flake in Git. A repository whose files go through Git filters, such as git-crypt, is
refused, because Nix reads a commit without them.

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

On a host, `belay-host check` runs every check of the running system once, as root, for example
from your monitoring. Its `--json` report lists them under `checks`. It exits 0 when all pass, 75
or 4 when some do not, and 3 while a trial or the boot check runs.

## What belay does not do

- A rollback restores the configuration, not data: migrations, written files and other state
  changed during the trial stay.
- Health means what your checks say. With no checks, a trial only proves that the switch finished,
  no unit failed and the host can still be reached.
- A power cut while a new kernel is staged boots the new kernel once; if it fails, the old
  default boots.

## Documentation

- [Boot protection](docs/boot-protection.md): restarts, staging and the boot check.
- [Hooks](docs/hooks.md): operator hooks, host hooks, `belay exec`, and testing hooks.
- [Integrations](docs/integrations.md): the engine under other deploy tools.
- [Migrating](docs/migrating.md): from colmena, deploy-rs or nixos-rebuild.

## License

MIT
