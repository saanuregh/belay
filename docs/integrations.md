# Integrations

The engine works under any deploy tool. Every NixOS deploy tool ends by running the new system's
`bin/switch-to-configuration`, so that program is where belay hooks in.

You need none of this on a machine you switch by hand: [`belay switch`](../README.md#switching-the-machine-you-are-on)
runs the trial itself.

## The shim

```nix module
{
  belay = {
    enable = true;
    shim.enable = true;
    checks.web.unit = "nginx.service";
  };
}
```

With the shim, the toplevel's `bin/switch-to-configuration` runs belay, and the real program
becomes `bin/switch-to-configuration-direct`, the only bypass.

| Action | With the shim |
|---|---|
| `switch` | a trial; once healthy it is kept and becomes the boot default (staged when its boot inputs changed) |
| `switch`, init interface changed | nothing is activated; the system is kept for the next boot and the shim exits 100 |
| `test` | a trial that is never made the boot default |
| `boot` | the system is kept for the next boot: staged when the protection is `oneshot`, `grub-reboot` or `kexec` ([boot protection](boot-protection.md)), else made the default |
| `dry-activate`, `check` | unchanged |

For a changed system, `switch` and `boot` never reach the real program, which would install the
new system as the boot default before anything is tried.

Exit codes the calling tool sees:

- 0: kept, or awaiting a `remote` confirm;
- 1: refused before any change (for example an inhibitor, or a trial already running);
- the activation's own exit code (usually 1 or 2) when it failed and was rolled back cleanly;
- 4: a health check failed, or the rollback was not clean;
- 100: kept for the next boot (the init interface changed).

`NIXOS_NO_CHECK=1` is passed through. A tool that is
killed during a trial does not stop it: the host's timers still decide.

**Who confirms.** `belay.shim.confirm` decides:

- `self` (default): the host confirms itself once its checks pass. The tool waits for the verdict.
  The host cannot see a lockout this way: add a check that proves access matters to you.
- `remote`: the shim prints a `belay-host confirm --id …` command and returns 0 while the confirm
  window is open. Run that command over a **new** SSH connection; without it the host rolls back.
  Not allowed with `system.autoUpgrade`, which has nobody to confirm.

**Checks that only warn.** The shim judges only required checks. Run `belay-host check` afterwards for
those with `required = false`.

**Keep the login's user manager running.** A switch reloads the user services of everyone who is
logged in, and fails with exit 4 when one of those user managers stops in the middle. That can
happen to a tool that closes its SSH session during the switch, because systemd stops the login's
manager shortly after; belay then rolls back a good system. Set `users.users.<login>.linger = true`
for the login your tool deploys with.

## Per tool

| Tool | Setup | Notes |
|---|---|---|
| nixos-rebuild, nh | the shim | `nixos-rebuild --target-host` reuses its SSH connection for 60 s; for `remote` confirms, connect with `-o ControlPath=none` |
| colmena | the shim | `colmena apply --reboot` reboots plainly; a staged system makes that reboot a protected boot |
| clan | the shim | clan runs `boot` and then `switch`, and retries `switch` once after a non-zero exit, so a rolled-back trial is tried a second time |
| comin | the shim | `postDeploymentCommand` sees the shim's exit code |
| wire | the shim | |
| `system.autoUpgrade` | the shim, `shim.confirm = "self"` | with `allowReboot`, the upgrade's `boot` stages the new kernel and the reboot tries it once |
| deploy-rs | the shim, `activate.custom` ([below](#deploy-rs)) | needs `autoRollback = false` |
| your own scripts | `belay-host` directly | see below |

Only the shim (with nixos-rebuild, a `systemd-run` caller like nh and clan, and deploy-rs's
system profile entries) is covered by belay's VM tests; the other rows follow from how each tool
calls `switch-to-configuration`. The deploy-rs test builds the profile entries the recipe below
makes, but does not run deploy-rs itself.

### deploy-rs

deploy-rs points the system profile at a wrapper around the system rather than at the system
itself. belay looks inside the wrapper, so its rollback restores deploy-rs's previous entry. Use
this profile, with the shim and `shim.confirm = "self"`:

```nix
deploy.nodes.host.profiles.system = {
  user = "root";
  # belay undoes a failed switch; deploy-rs's own undo would step one more system back.
  autoRollback = false;
  path =
    (deploy-rs.lib.x86_64-linux.activate.custom // {
      dryActivate = "$PROFILE/bin/switch-to-configuration dry-activate";
      boot = "$PROFILE/bin/switch-to-configuration boot";
      test = "$PROFILE/bin/switch-to-configuration test";
    })
      self.nixosConfigurations.host.config.system.build.toplevel
      ''
        cd /tmp
        $PROFILE/bin/switch-to-configuration switch
      '';
};
```

- **`autoRollback = false`:** deploy-rs's undo moves the profile back one entry after a failed
  switch. belay has already moved it back, so both together land on the system before the old
  one.
- **Not `activate.nixos`:** on systemd-boot it deletes the `default` line from `loader.conf`.
  systemd-boot then starts the newest entry, so a new kernel that belay staged for a one-time try
  becomes the boot default. The recipe above is `activate.nixos` without that line.
- **`magicRollback` can stay on.** When deploy-rs cannot reach the host after the switch, it
  steps the profile back to the previous entry and switches to it, through the old system's shim
  when it has one.
- **`shim.confirm = "self"`:** deploy-rs has no step that would run belay's confirm command.

## Driving the engine yourself

Every toplevel with `belay.enable` has `bin/belay-host`. A script that deploys `$new` to a host:

```sh
ssh host sudo "$new/bin/belay-host" start --confirm remote --json   # exit 0, a trial id
ssh host "$new/bin/belay-host" status --json                       # exit 75 while it runs
# when the phase is awaiting-confirm, check the host from outside, then over a NEW connection:
ssh -o ControlPath=none host sudo "$new/bin/belay-host" confirm --id "$id" --json
```

`--json` prints one report per call (`crates/protocol`). Exit codes: 0 done, 1 failed and back, 2
usage, 3 refused before any change, 4 needs a human, 75 still running, 100 the new system needs a
reboot (start it with `--goal boot` to stage it). If your script dies, the host's timers decide;
`belay-host rollback` ends a trial at once.
