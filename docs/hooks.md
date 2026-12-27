# Hooks

belay knows nothing about your secrets manager, VPN or host roles. You add those through two kinds
of hooks:

- **Operator hooks** run on your machine, around a deploy (the flake's [`belaySettings`](../README.md#operator-settings)).
- **Host hooks** run as root on the host, around a trial (`belay.hooks.*` NixOS options).

## Operator hooks

```nix
belaySettings.x86_64-linux = belay.lib.mkSettings {
  inherit pkgs;
  settings = {
    hooks.beforeBuild."10-enroll" = {
      command = [ "${pkgs.writeShellScript "enroll" (builtins.readFile ./enroll.sh)}" ];
      mayChange = [ "secrets" ];
    };
    hooks.afterRun."10-notify".command = [ "my-notifier" ];
    runtimeInputs = [ pkgs.jq ];
  };
};
```

`command` is a program and its arguments. Hooks at one point run in name order, and only one hook
runs at a time in a run, even when `--parallel` deploys several hosts at once.

| Point | Runs | A non-zero exit |
|---|---|---|
| `beforeRun` | once, before any host is reached | refuses the run (exit 3) |
| `beforeBuild` | per host, before its system is evaluated and built | refuses that host |
| `beforeActivate` | per host, after its system is built and copied | refuses that host |
| `afterHost` | per selected host, once it settled (also refused, skipped and failed hosts) | warning |
| `afterRun` | once, after the summary | warning |

Systems are evaluated after the `beforeBuild` hooks, so a hook that changes the flake (for example,
adding a host's key to a secrets file) is part of the build. `afterRun` does not run when the run
stopped before touching any host.

**Input.** Each hook gets one JSON object on stdin:

```json
{
  "version": 1,
  "point": "beforeActivate",
  "run": { "id": "…", "hosts": [ "gw", "web-1" ] },
  "host": { "name": "gw", "address": "gw.tail.example.net", "user": "deploy",
            "system": "x86_64-linux", "tags": [ "edge" ], "wave": 900 },
  "new": "/nix/store/…-nixos-system-gw",
  "outcome": null
}
```

`host` is null for `beforeRun` and `afterRun`. `new` is set from `beforeActivate` on. `outcome` is
the fields of the host's `--json` line for `afterHost`, and `{"hosts": […], "exit": N}` for `afterRun`.

**Environment.** A hook starts in the flake's folder, wherever you started belay; for a flake that is
not on your machine that is a read-only copy. On its PATH come this belay, then `runtimeInputs`,
then your own PATH. The same goes for the password command and outside-in checks. `BELAY_RUN_DIR` is a directory private to the run, for state shared between
hooks, under any name but `.belay`. `BELAY_SESSION` is the hook's end of a socket into the running deploy. A hook's output goes
to stderr, each line prefixed with its name.

A hook is over when its command ends. It may leave a process in the background, such as a VPN, but what
that prints after the end is lost, and a `belay exec` that still runs loses its connection. When belay is terminated or its terminal closes, the running hook gets
SIGTERM; a Ctrl-C reaches it as it reaches belay. After a second Ctrl-C no further hook runs, `afterHost` and
`afterRun` included.

**Running commands on hosts.** Inside a hook, `belay exec HOST [--sudo] -- CMD…` goes through
`BELAY_SESSION`: the deploy runs the command with the address and sudo password it already holds,
so a hook gets root on a host without ever seeing a password. Several `belay exec` started at
once from one hook take turns. Outside a hook, `belay exec` connects by itself.

`BELAY_SESSION` is a file descriptor number. A hook that starts `belay exec` from a language that
closes inherited descriptors must keep it open, for example Python's
`subprocess.run(…, pass_fds=[int(os.environ["BELAY_SESSION"])])`.

### Hooks that change files

With [`requireCommitted`](../README.md#deploying-only-what-is-committed), a `beforeBuild` hook may
change files only under its `mayChange`, a list of files and folders from the flake's folder.

- What a successful hook changes there is built, for every host of the run. A new file that Git
  ignores refuses the host, because Nix would not see it either.
- A change inside a Git submodule refuses the host, unless the hook commits it there.
- A change anywhere else refuses the host. An editor saving a file while the hook runs looks the
  same; rerun the deploy.
- A file under `mayChange` that something else already changed during the run also refuses the
  host, so a hook that failed halfway for one host never leaves its files in another's system.

Without `requireCommitted` the working tree is built as it is, and `mayChange` has no effect.

### Testing hooks

`belay.lib.fakeHosts` is the real belay in front of fake hosts, for a check that needs neither a
network nor VMs:

```nix
checks.x86_64-linux.enroll = pkgs.runCommand "enroll" {
  nativeBuildInputs = [
    pkgs.git
    (belay.lib.fakeHosts {
      inherit pkgs;
      settings = self.belaySettings.x86_64-linux;
      hosts = { inherit (self.nixosConfigurations) gw; };
      hostPackages = [ pkgs.age ];
    })
  ];
} ''
  export HOME=$TMPDIR
  cp -r --no-preserve=mode ${./tests/infra} infra && cd infra
  git init -q && git add . && git -c user.name=t -c user.email=t@example.invalid commit -qm start
  mkdir -p $BELAY_FAKES/gw/root/var/lib/sops-nix
  echo age1new > $BELAY_FAKES/gw/root/var/lib/sops-nix/recipient

  belay deploy gw --non-interactive

  # Built with the hook's change, and kept.
  grep age1new $BELAY_FAKES/gw/running/secrets/recipients.json
  touch $out
'';
```

belay, Git, your hooks and `nix flake metadata` are real. So are the commands that run on a host:
each host is a folder they see as `/`, with a shell, coreutils, grep and `hostPackages`. The
evaluation, the build and the trial are fakes, and a "system" is the source tree it would have been
built from. `hosts` are your own configurations, of which only `belay.*` and the platform are read.

| In `$BELAY_FAKES/<host>/` | |
|---|---|
| `root/` | the host's files |
| `built/`, `running/` | the source of the last system built for it, and of the one it runs |
| `sudo-password` | create it to make sudo ask for this password |
| `offline` | create it to make SSH fail to connect |
| `unhealthy` | create it to make every trial roll back |

`$BELAY_FAKES/log` has one JSON line per fake `ssh` and `nix` call, with its arguments, environment
and stdin, for example to prove that no secret reached an argument.

- The test repository's `flake.nix` needs no inputs, or a committed lock file.
- The build machine must allow unprivileged user namespaces, because commands on a fake host run in
  bubblewrap. Ubuntu 24.04, which GitHub's runners use, blocks them (`setting up uid map: Permission
  denied`) until you run
  `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`.
- Files on a fake host belong to one real user, so a login can read what only root could read on a
  real host: a forgotten `--sudo` is not caught.

## Host hooks

```nix module
{
  belay.hooks = {
    beforeTrial.snapshot = {
      script = "btrfs subvolume snapshot -r /var/lib /var/lib/.belay-snap";
      path = [ ];
    };
    afterRollback.notify.script = "logger -t belay 'rolled back'";
  };
}
```

Each runs as root in its own oneshot unit, with `path` on its PATH and `timeout` seconds (300 by
default).

| Point | Runs | A failure |
|---|---|---|
| `beforeTrial` | before activation, e.g. a snapshot; `belay.activationTimeout` counts from its end | refuses the trial; nothing changes |
| `afterConfirm` | after a trial is confirmed | warning |
| `afterRollback` | after a rollback | marks the rollback as not clean (exit 4) |

A rollback restores the configuration only. If a trial can change data that the old system cannot
read, take a snapshot in `beforeTrial` and restore it in `afterRollback`.
