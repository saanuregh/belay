# Changelog

## Unreleased

First version.

- Engine (`belay-host`, `belay.*` options): trial switches with a rollback timer from before
  anything changes until the trial is decided, health checks declared in Nix (units, scripts and URLs) judged over a stability
  window, host hooks, a rollback that needs neither the engine nor the new closure, and a reboot
  when the rollback itself fails. When the process that watches a trial dies, the host rolls back at once
  instead of waiting for the timer. The report says what began a rollback, when the host knows it: a request, a time limit, the
  trial itself or the death of that process. A oneshot check's unit is not left running or failed when a
  trial, a boot check or `belay-host check` ends.
- Boot protection: systemd-boot boot counting, one-time entries for systemd-boot, Limine and
  GRUB, opt-in kexec. A system with new boot inputs, or kept for the next boot, is staged and
  committed only after a boot check passes; if the one-time entry cannot be armed, the old default
  stays and the restart is refused as unprotected.
- A new system whose kernel, initrd or device trees do not fit on the boot partition is refused before anything
  changes, with systemd-boot, GRUB, Limine and extlinux.
- Deploy command (`belay`, `belay.deploy.*` options, `belaySettings` flake output): `plan`, `build`,
  `deploy`, `status`, `restart`, `confirm`, `rollback`, `exec`; waves, outside-in checks over a
  fresh login, sudo passwords on stdin only, operator hooks with `belay exec` through
  `BELAY_SESSION`, NDJSON output. A host's addresses are tried in order until SSH connects. A
  login that a server holds open for an approval elsewhere, such as Tailscale SSH's check, is waited for. What
  the health checks say, a passing check's warning included, is shown during the trial, and a
  rollback that nobody asked for names the checks that had not passed. A second Ctrl-C leaves at once and names the hosts that are not decided yet.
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
- `belay doctor` says before a deploy whether each machine is ready for one, and what to do where it is not: logins,
  trials that are not decided, builds from here, what a failed boot does, and whether belay itself is old. A
  deploy that a host refuses names the `belay doctor` to run.
- The question before a restart says in short what changed and what a failed boot does. Its answer `a` also
  restarts the later hosts of the run, except those that need a look first. On a terminal, builds on hosts
  are one live row, and each failing check has a line of its own. The terminal's bell rings with the question.
- A local build shows only the builds and downloads that run now, and Nix's errors and warnings. `-v` shows
  the whole dependency graph, the list of what Nix will build and what the builders print. A package diff ends with
  what it amounts to, in words.
- On a terminal a local switch is one live line and then what it did: the services it restarted, whether a restart is
  needed that was not before, and how to go back. A rollback names its cause and what the failed service said. `-v`
  shows the journal of the trial, now with that of the confirm and the rollback, which the shim shows too. The
  terminal's bell rings before the password when the build took more than a minute.
- `belay status` names the restart that starts the new system also under `boot.protection = "kexec"`.
- Local switch: `belay switch`, and `build` and `rollback` without a host or with its own name, act on the
  machine belay runs on, without SSH or `belaySettings`. Ctrl-C undoes the trial; a closed terminal does not.
  `belay.switch.before` commands run on the caller's terminal first, and `belay.deploy.enable = false`
  keeps such a machine out of deploys.
- CLI & UX:
  - Self-contained single `belay` binary with `rom` (live Nix build dependency graphs) and `dix`
    (structured package version diffs and closure size deltas, with bundled SQLite) compiled
    in-process — no external `rom` or `dix` binaries required. Live build graphs run on local
    switches, local builds, and local-lane fleet builds; package diffs appear on `switch`, `build`,
    `rollback`, `plan --diff`, and `deploy --ask`.
  - Declarative CLI powered by `usage-rs` (`belay <cmd> --help` / `-h`, `belay help [COMMAND]`,
    `--version` / `-V`, POSIX short-flag bundling like `-vw`, typo suggestions for commands, flags,
    host names, and `@tags`, dynamic shell completions across `bash`, `zsh`, `fish`, `nu`,
    `elvish`, and `powershell` including live local generation candidates on `rollback --to <TAB>`
    and cached host/`@tag` candidates on selector arguments, `belay __usage_spec__` KDL export, and
    an automatically installed `man belay` page).
  - On a terminal (`--color auto|always|never`, `NO_COLOR`, `CLICOLOR_FORCE`): live rows for what belay
    waits for and for every host of a deploy, one report at the end with causes and the commands to run
    next, tables that fit the terminal's width, and errors that mark the argument at fault. Colour only
    marks outcomes. Elsewhere a deploy prints a line per host and a summary line, and `--json` ends with
    an error line when the run does.
  - New commands & workflows: `belay generations` (local generation table + `--json` with NixOS
    version, kernel, relative age, and running/booted/next-boot markers), `belay rollback --pick`
    (`-p`), `belay deploy --pick` (`-p`) and `belay restart --pick` (`-p`) interactive fuzzy
    pickers, `belay check` (local and remote
    health check runner + `--json`), `belay status --watch` (`-w`, live 3 s refresh) and richer
    `-v` output, `belay plan --diff`, and `belay deploy --ask` (plan preview + confirmation).
  - `belay-host` gains `--help`, `--version`, and richer human-readable status output (running,
    booted, next boot, boot protection/proof/warnings, boot check, trial checks, restart reasons,
    and failed units) while keeping its dependency graph minimal (`libc`, `serde`, `serde_json`)
    and `MIT`-licensed (`crates/deploy` is `GPL-3.0-only`).
- The engine is a package of its own, `belay-host`. `belay.command.enable = false` leaves the command off a host
  that is only deployed to.
- Shim (`belay.shim.enable`): `switch` and `test` from nixos-rebuild, nh, colmena, clan, comin,
  wire, deploy-rs (`activate.custom`, `autoRollback = false`) and `system.autoUpgrade` become
  trials. A system profile entry that wraps the system, as deploy-rs makes, counts as that
  system.
