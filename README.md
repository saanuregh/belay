# belay

Safety-first deploys for NixOS hosts you can't afford to lose.

> Pre-release: expect changes before 1.0. The trial, its rollback and boot protection on systemd-boot,
> GRUB and Limine are tested in NixOS VMs, and the author's own hosts run belay. The deploy command is
> tested against fake hosts, and once against VMs. Not tested on a real boot: extlinux and device trees.

belay tries a new system before keeping it:

- A rollback timer is armed on the host **before** anything changes. If the switch hangs, or the
  new system is never confirmed, the host goes back to the old system by itself.
- The new system must pass its health checks, declared in Nix, for a while without units
  restarting, and outside-in checks from your machine must pass over a **fresh** SSH login, so a
  lockout is caught before it is kept.
- A new kernel or initrd is booted once before it becomes the boot default. A failed boot falls
  back to the old default. This needs systemd-boot, Limine (both with writable EFI variables, or
  systemd-boot's boot counting) or GRUB; elsewhere a new kernel is kept as plain NixOS keeps it, and belay
  [says so](docs/boot-protection.md#methods).
- Deploys log in as a normal user. Sudo passwords reach `sudo --stdin` only, never argv, the
  environment or a file.

## Layers

| Layer | What you use | For |
|---|---|---|
| Engine | `belay.*` options (`nixosModules.engine`) | any host; works with any deploy tool |
| Local switch | `belay switch` | the machine you sit at, with an automatic undo |
| Deploy command | `belay` (`belay.deploy.*` options, a `belaySettings` flake output) | pushing from your machine or CI |
| Shim | `belay.shim.enable` | nixos-rebuild, nh, colmena, clan, comin, wire, `system.autoUpgrade` unchanged; deploy-rs with [one profile change](docs/integrations.md#deploy-rs) |

## What it needs

- **On the hosts:** NixOS 26.11 or unstable. An older release has no Rust that builds belay; there, set
  `belay.package` and `belay.command.package` to this flake's `belay-host` and `belay` packages.
- **A login over SSH:** root, or a user who may run `sudo env` (see `deploy.user` [below](#declaring-health-and-rollout)).
  Its key must work without a question when you deploy several hosts, or belay asks for one host at a time.
- **Builds from your machine:** a host takes them when the login is root or in its `nix.settings.trusted-users`,
  or when it trusts your [signing key](#operator-settings). Otherwise belay builds on the host.
- **Every selected host reachable:** `deploy` refuses the whole run, before any change, when one is not.
  `belay plan` shows which, and the refusal names the `belay doctor` that says how to fix it.

Before a deploy, `belay doctor` checks the logins and where each host can be built, and says how to fix what is
wrong.

The first deploy of a host has no boot protection yet, so start with one you can reach by console.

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

## Switching the machine you are on

`belay switch` builds this machine's configuration, shows which packages change, asks sudo for your
password, and switches in a trial. A switch that fails goes back to the old system by itself. No SSH
is involved, uncommitted changes are fine, and `belaySettings` are not read.

```nix module
{
  belay = {
    enable = true;
    # Never deployed: `belay deploy --all` leaves this machine out.
    deploy.enable = false;
    # Someone sits here: keep a system whose unrelated service failed, and never reboot by surprise.
    failedUnits = "warn";
    rollbackFailure = "stay";
    # Without checks there is nothing to watch for a while.
    stableSeconds = 0;
    # A laptop that hibernates may use up a one-time boot entry when it wakes up.
    boot.protection = "none";
    # Commands that run before a switch, on your terminal; one that fails stops it.
    switch.before.settings.command = [ "sync-settings" "--ask" ];
  };
}
```

```text
$ belay switch
✓ built desk · 48s · 31 built, 212 downloaded

CHANGED (1)
[U.] firefox  146.0 -> 147.0, +1.2 MiB

  1 upgraded; 27.2 GiB (+1.21 MiB)
[sudo] password for me:
✓ switched to generation 362 (NixOS 27.05) · 6s
    services   restarted home-manager-me, panel (user); started fwupd
    restart    still needed, nothing new: kernel, 11 services changed
    go back    belay rollback (to generation 361)
```

- **While it switches**, one line says what it does and what Ctrl-C does at that moment. **`-v`** shows the
  journal of the trial instead, and so does a run without a terminal. `services` leaves out what only reloads.
- **After a build of more than a minute** the terminal's bell rings before the password, or before the question of
  `--ask`.
- **When it goes back**, belay says why, with the last words of the service that failed and the command for the
  whole log.
- **Ctrl-C** goes back to the old system. With `--goal boot` it may come too late, which belay then says.
  A second Ctrl-C does not wait for the rollback, which goes on by itself. Checks that had not passed by then
  are named, since the time for them may have been up.
  A closed terminal does not go back: the switch finishes or rolls itself back, and `belay status` says
  which. So a switch may restart your desktop.
- **`--ask`** asks after the package diff. **`--goal boot`** uses the new system from the next boot on.
- **`belay rollback`** shows both systems and asks, then goes back to the one before, as a new generation. Run
  it again to return. While a switch runs, it undoes that switch. Inspect available generations with
  **`belay generations`**, pick one interactively with **`belay rollback --pick`** (`-p`), or jump
  directly with **`belay rollback --to GENERATION`**.
- **A service that cannot start rolls back the whole switch.** To run the new system anyway, use the
  `nixos-rebuild` command that belay prints; it does not go through belay.
- **The configuration** is the one named like the machine; `--host NAME` picks another.
- **Options for Nix** go after `--`: `belay switch -- --show-trace`.
- `switch.before` commands are the running system's, so a new one runs from the next switch on.

Exit codes: 0 switched, 1 rolled back or not built, 2 usage, 3 refused before any change, 4 needs a human,
75 the switch goes on without belay, 100 the new system only starts at the next boot, 130 Ctrl-C.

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

- `checks` run on the host; `deploy.checks` run on your machine before the confirm. One that still runs when
  the time to confirm is over is stopped and counts as failed.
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

`belay.enable` installs it. On a machine without that, such as a CI runner, add
`belay.packages.<system>.default` to its packages. A host that is only deployed to can do without the
command (`belay.command.enable = false`): an update of the command alone then gives it no new system.
`belay` is a single self-contained binary with live Nix build graphs (`rom`) and structured package diffs (`dix`)
compiled in — no separate tools are required. Dynamic bash, zsh, and fish completions and the
`man belay` manual page are installed automatically; print or install completions for `bash`,
`zsh`, `fish`, `nu`, `elvish`, or `powershell` with `belay completions <shell> [--install]`. To
use it from any folder, name your flake once:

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

For the machine you are on ([above](#switching-the-machine-you-are-on)):

```text
belay switch      [--goal switch|boot] [--ask]    build, show the changes, try, keep or roll back
belay build                                       build and show the changes, change nothing
belay rollback    [--to GENERATION | --pick]      undo the running switch, or go back a generation
belay generations [--json]                        list system generations with versions and markers
belay check       [--json]                        run this machine's declared health checks once
```

`belay build`, `belay rollback` and `belay check` do the same with this machine's own name. belay
knows it by its host name, so name it as its configuration in the flake.

For every machine:

```text
belay status  [SEL…] [-v] [-w|--watch]  what runs and boots next, and what needs attention
belay check   [SEL…|--all] [--json]     run declared health checks on this machine or remote hosts
belay doctor  [SEL…] [-v] [--json]      is each machine ready for a deploy, and how to fix what is not
```

```text
$ belay status
host         runs      next boot  restart  notes
desk (here)  w3m3jqcx  same       no
gw           k3lfqyzz  same       needed   kernel changed
web-1        -         -          -        unreachable: Connection timed out
```

- It shows the machine you are on first, read without SSH, when that runs belay, then every host belay
  deploys. Other machines that switch themselves are missing, because belay does not reach them.
- `runs` and `next boot` are the start of the system's store path. `-v` adds the full paths (including
  `booted` when it differs from `running`), the last switch and its check results, the boot protection
  and the boot check. On a terminal the commands to run next stand below the table.
- `-w` / `--watch` reads the machines again every 3 seconds, on a screen of its own, until Ctrl-C.
- Several hosts are read at once, so SSH cannot ask for a passphrase or a new host key: load your key
  into an agent, or name one host.
- Without a flake it shows only the machine you are on, and so with one that does not evaluate, but then it
  exits 1, as it does when a machine cannot be read. Naming only this machine reads no flake.

`belay doctor` changes nothing. Machines that stand the same way share a line, the worst last:

```text
▲ this belay  is from 26 Dec, the one your flake locks; the newest is from 28 Dec
    fix: nix flake update belay --flake /home/me/infra
    then: belay switch
✓ ready       web-1, web-2
✗ not ready   gw
    cannot be reached over SSH: Connection refused
    fix: check that it is on and that `belay.deploy.addresses` is right
    look: ssh -v deploy@gw
3 machines: 2 ready, 1 not ready · 4.1s
to go on without them: belay deploy web-1 web-2
```

- `✗` means that a deploy would be refused or fail now: the host cannot be reached, asks for something at every
  login, has a trial that is not decided, has no sudo for a login that needs it, or must take builds from here and does not. Then the exit code is 1.
- `▲` is worth knowing and changes no exit code: a newer belay than the one your flake locks, another belay installed here
  than that one, a warning about the boot, a host on which a failed boot would not go back to
  the old system, or this machine when `belay switch` could not switch it to your flake. `–` is what could not be checked.
- It waits for a login that has to be approved elsewhere as long as a deploy does, so you can approve it beforehand.
- It never asks for a sudo password, so it cannot tell whether the login may use sudo at all. `-v` says which hosts
  need a password, and shows every other check too;
  `belay exec HOST --sudo -- true` tries the password.
- It finds the newest belay through your flake's input named `belay`, at the source that input names. Without a connection,
  or when the input is pinned to one commit, it says so and checks the rest.
- `--json` prints a `belay` line, then a `doctor` line for each machine with `ready` and its `findings`.
- It needs your flake. One that does not evaluate, or that this belay cannot read, ends the run as it ends a deploy.

For other hosts:

```text
belay plan    SEL…|--all [--diff]          what would happen, per wave, and which hosts would change
belay build   SEL…|--all                   build and copy, change nothing
belay deploy  SEL…|--all|--pick [--ask]    build, copy, try, confirm or roll back, wave by wave
belay restart SEL…|--all|--pick            a protected restart into a staged system
belay confirm HOST / rollback HOST         settle a trial by hand
belay exec    SEL… [--sudo] -- CMD         run a command on hosts
```

Utilities & global options:

```text
belay help [COMMAND]                           detailed help (or `belay <cmd> --help` / `-h`, `man belay`)
belay completions <shell> [--install]          print or install dynamic shell completions
belay --version                                print version and protocol number
```

- **Built-in Nix build graphs & package diffs**: `rom` (live build dependency graphs) and `dix`
  (package version diffs and closure size deltas) are compiled directly into `belay`. Local
  switches, local builds, and local-lane fleet builds show the running builds and downloads on a TTY,
  and with `-v` the whole dependency graph, the list of what Nix will build and the build logs; `switch`,
  `build`, `rollback`, `plan --diff`, and `deploy --ask` render structured package diffs (pass `-v`
  for full minor size/count diffs).
- **Interactive prompts & fuzzy pickers**: **`belay deploy --ask`** previews the rollout plan (plus
  package diffs for locally present closures) and confirms before collecting sudo passwords,
  building, or activating. **`belay deploy --pick`** (`-p`), **`belay restart --pick`** (`-p`), and
  **`belay rollback --pick`** (`-p`) open interactive fuzzy pickers.
- **Live progress and colours**: on a terminal belay shows what it waits for, and during a deploy every host with
  the time left until it rolls back. Colour only marks the outcome, so that everything reads on a dark and a
  light background; tables fit the terminal's width. Builds on hosts are one row; a failed one shows all that
  Nix said, and `-v` shows every line. `NO_COLOR`, `CLICOLOR_FORCE`, `TERM=dumb`,
  `CLX_NO_PROGRESS` and `--color auto|always|never` are respected. Piped output and `--json` stay plain.
- **Typo hints & dynamic completions**: mistyped commands, flags, host names, and `@tags` suggest
  the closest match. Dynamic shell completions complete local generation numbers on
  `belay rollback --to <TAB>` and cached hosts/`@tags` on selector arguments across `bash`, `zsh`,
  `fish`, `nu`, `elvish`, and `powershell`, and `belay __usage_spec__` exports the CLI's portable
  KDL spec.

`belay restart` restarts one host at a time. When a host cannot be reached or does not come back, it leaves
the hosts after it alone; `--keep-going` goes on.

With `restart.when = "ask"`, a deploy asks before each restart. The answer `a` also restarts the later hosts
of that run without asking. A host is still asked about when a failed boot would not go back to the old
system by itself, when it has a `restart.message`, or when a restart failed or a host's checks stayed down since that
answer.

`belay plan` says `none` under `change` when a deploy would find nothing to do on the host. It compares
with the flake as it is, or with `requireCommitted` its last commit, without what `beforeBuild` hooks
change. When it cannot tell, it says `unknown` and exits 1, as it does when a deploy would refuse a host now
(it cannot be reached, or a trial runs on it), which it names below the table. `belay check` goes on past such
a host too.

`belay deploy` also takes:

| Option | |
|---|---|
| `--parallel N` | drives up to N hosts of a wave at once (default 1) |
| `--keep-going` | goes on to later waves after one failed |
| `--build-on local\|target\|auto` | builds here or on the hosts, whatever `deploy.buildOn` says |
| `--address HOST=ADDR` | reaches HOST at ADDR this time |
| `--restart ask\|auto\|never` | overrides `deploy.restart.when` |
| `--goal boot` | keeps the new system for the next boot, without activating it |

`SEL` is a host name, a glob (`*`, `?`), or `@tag`. `--json` prints one JSON line per host, then a
summary; a run that ends in an error prints `{"type":"error","message":…,"hint":…,"exit":N}` last.

`belay deploy` ends with one report. Hosts that ended the same way stand together, the worst last, each with the
cause and a command that shows more; below are the counts and the commands to run next:

```text
✓ switched     canary, web-2
– skipped      gw
    wave 0 failed; nothing changed
✗ rolled back  web-1
    check api: HTTP 503 from http://127.0.0.1:8080/health
    runs the old system and boots it next; data changed during the trial stays
    look: belay exec web-1 --sudo -- journalctl -b -u belay-check-api.service -n 50
4 hosts: 2 switched, 1 skipped, 1 rolled back · 1m 12s
after the fix: belay deploy web-1 gw
```

Ctrl-C rolls back every trial that runs, waits for that, and then reports. A second Ctrl-C, a second or more
later, leaves at once: belay says where each host stands that it had started on, and what is not decided yet
goes on without it. A host that did not hear from belay rolls back by its own timer. Hooks that were still to come do not run.

Not on a terminal (or with `NO_COLOR`) it prints a line per host as each one ends, then a `summary:` line.

The most urgent outcome gives the exit code: 4 a host needs a human (also after a Ctrl-C), 130 interrupted,
1 a host was rolled back or not built, 3 a host was refused before anything changed on it (others may have
switched; their lines say so), 2 usage, 0 as wanted. A needed restart is reported and is not a failure.

On a host, `belay-host check` (or `belay check`) runs every check of the running system once, as
root, for example from your monitoring. Its `--json` report lists them under `checks`. It exits 0
when all pass, 75 or 4 when some do not, and 3 while a trial or the boot check runs. `belay-host`
also accepts `--help` and `--version`.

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
- [Troubleshooting](docs/troubleshooting.md): what to do when a deploy or a host needs you, and how to remove
  belay.
- Every option: `nix build github:saanuregh/belay#options-reference`, then read `result`.
- [Contributing](CONTRIBUTING.md) and [reporting a vulnerability](SECURITY.md).

## License

- The `belay` CLI (`crates/deploy`) is licensed under [`GPL-3.0-only`](LICENSE-GPL-3.0) (it embeds
  [`dix`](https://github.com/manic-systems/dix) [`GPL-3.0-only`] and
  [`rom`](https://github.com/manic-systems/rom) [`EUPL-1.2`]).
- The on-host engine (`crates/host`), wire protocol (`crates/protocol`), and NixOS modules are
  licensed under [`MIT`](LICENSE).
