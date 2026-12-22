# Hooks

belay knows nothing about your secrets manager, VPN or host roles. You add those through two kinds
of hooks:

- **Operator hooks** run on your machine, around a deploy (`belay.lib.mkDeploy` settings).
- **Host hooks** run as root on the host, around a trial (`belay.hooks.*` NixOS options).

## Operator hooks

```nix
belay.lib.mkDeploy {
  inherit pkgs;
  settings.hooks = {
    beforeRun."10-clean-tree" = [ "git" "diff" "--quiet" "HEAD" ];
    beforeBuild."10-enroll" = [ "${./enroll}" ];
    afterRun."10-notify" = [ "${./notify}" ];
  };
  settings.runtimeInputs = [ pkgs.git pkgs.curl ];
}
```

Each hook is an argv. Hooks at one point run in name order, and only one hook runs at a time in
a run, even when `--parallel` deploys several hosts at once.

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
the host's summary row for `afterHost`, and `{"hosts": […], "exit": N}` for `afterRun`.

**Environment.** `BELAY_RUN_DIR` is a directory private to the run, for state shared between
hooks. `BELAY_SESSION` is the hook's end of a socket into the running deploy. A hook's output goes
to stderr, each line prefixed with its name.

**Running commands on hosts.** Inside a hook, `belay exec HOST [--sudo] -- CMD…` goes through
`BELAY_SESSION`: the deploy runs the command with the address and sudo password it already holds,
so a hook gets root on a host without ever seeing a password. Several `belay exec` started at
once from one hook take turns. Outside a hook, `belay exec` connects by itself.

`BELAY_SESSION` is a file descriptor number. A hook that starts `belay exec` from a language that
closes inherited descriptors must keep it open, for example Python's
`subprocess.run(…, pass_fds=[int(os.environ["BELAY_SESSION"])])`.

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
| `beforeTrial` | before activation, e.g. a snapshot | refuses the trial; nothing changes |
| `afterConfirm` | after a trial is confirmed | warning |
| `afterRollback` | after a rollback | marks the rollback as not clean (exit 4) |

A rollback restores the configuration only. If a trial can change data that the old system cannot
read, take a snapshot in `beforeTrial` and restore it in `afterRollback`.
