# Changelog

## Unreleased

First version.

- Engine (`belay-host`, `belay.*` options): trial switches with two rollback timers armed before
  anything changes, health checks declared in Nix (units, scripts and URLs) judged over a stability
  window, host hooks, a rollback that needs neither the engine nor the new closure, and a reboot
  when the rollback itself fails. A oneshot check's unit is not left running or failed when a
  trial, a boot check or `belay-host check` ends.
- Boot protection: systemd-boot boot counting, one-time entries for systemd-boot, Limine and
  GRUB, opt-in kexec. A system with new boot inputs, or kept for the next boot, is staged and
  committed only after a boot check passes; if the one-time entry cannot be armed, the old default
  stays and the restart is refused as unprotected.
- Deploy command (`belay`, `belay.deploy.*` options, `belaySettings` flake output): `plan`, `build`,
  `deploy`, `status`, `restart`, `confirm`, `rollback`, `exec`; waves, outside-in checks over a
  fresh login, sudo passwords on stdin only, operator hooks with `belay exec` through
  `BELAY_SESSION`, NDJSON output. A host's addresses are tried in order until SSH connects. What
  the health checks say, a passing check's warning included, is shown during the trial, and a
  rollback names the checks that had not passed.
- A check with `required = false` never rolls back a trial or a boot: the deploy command waits for it
  after the new system is kept, and warns. `belay-host check --json` reports every check.
- Operator settings are the flake output `belaySettings.<system>`, made by `belay.lib.mkSettings` and
  read on every run, so the command can be installed. `BELAY_FLAKE` names the flake to use from any
  folder. Hooks, the password command and outside-in checks start in the flake's folder.
- `requireCommitted` deploys exactly one commit, plus what `beforeBuild` hooks change under their
  `mayChange`.
- `belay.lib.fakeHosts` tests hooks with the real belay against fake hosts.
- `belay status` shows every machine in one table, the one belay runs on included; `belay plan` says which
  hosts a deploy would change.
- Local switch: `belay switch`, and `build` and `rollback` without a host or with its own name, act on the
  machine belay runs on, without SSH or `belaySettings`. Ctrl-C undoes the trial; a closed terminal does not.
  `belay.switch.before` commands run on the caller's terminal first, and `belay.deploy.enable = false`
  keeps such a machine out of deploys.
- Shim (`belay.shim.enable`): `switch` and `test` from nixos-rebuild, nh, colmena, clan, comin,
  wire, deploy-rs (`activate.custom`, `autoRollback = false`) and `system.autoUpgrade` become
  trials. A system profile entry that wraps the system, as deploy-rs makes, counts as that
  system.
