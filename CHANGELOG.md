# Changelog

## Unreleased

First version.

- Engine (`belay-host`, `belay.*` options): trial switches with two rollback timers armed before
  anything changes, health checks declared in Nix (units and scripts) judged over a stability
  window, host hooks, a rollback that needs neither the engine nor the new closure, and a reboot
  when the rollback itself fails.
- Boot protection: systemd-boot boot counting, one-time entries for systemd-boot, Limine and
  GRUB, opt-in kexec. A system with new boot inputs, or kept for the next boot, is staged and
  committed only after a boot check passes; if the one-time entry cannot be armed, the old default
  stays and the restart is refused as unprotected.
- Deploy command (`belay`, `belay.deploy.*` options, `belay.lib.mkDeploy`): `plan`, `build`,
  `deploy`, `status`, `restart`, `confirm`, `rollback`, `exec`; waves, outside-in checks over a
  fresh login, sudo passwords on stdin only, operator hooks with `belay exec` through
  `BELAY_SESSION`, NDJSON output.
- Shim (`belay.shim.enable`): `switch` and `test` from nixos-rebuild, nh, colmena, clan, comin,
  wire, deploy-rs (`activate.custom`, `autoRollback = false`) and `system.autoUpgrade` become
  trials. A system profile entry that wraps the system, as deploy-rs makes, counts as that
  system.
