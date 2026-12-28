# Troubleshooting

Before a deploy, `belay doctor` says which machines are ready for one, and how to fix the others.

After one, start with `belay status -v HOST`: it shows what the host runs and boots next, and how the last switch ended
and why. On the host itself, `belay-host status` says the same.

## A host needs you (exit 4)

| belay says | What it means | What to do |
|---|---|---|
| it lost contact | the trial goes on without belay, and the host's timer undoes it if nobody confirms | wait for the timer, then `belay status HOST` |
| the rollback did not finish cleanly | the old system runs, but some of its units or its boot entry failed | read the journal (below), repair the units, then deploy again |
| the host did not come back from its restart | it still boots, hangs, or lost its network | use its console. When belay said that a failed boot goes back, a reset boots the old system; with boot counting it takes one reset per try |
| do not restart this host | the next boot would start a system that never booted here | deploy again first, and restart only once `belay status -v HOST` shows the next boot you expect |
| the new system runs but is not the boot default | the boot loader did not take it | `belay status -v HOST` says why and what the next boot starts |
| no timer undoes this | the new system was already kept, or it was only kept for the next boot | `belay status -v HOST`, then repair it or deploy again |

## A deploy that you left with a second Ctrl-C

belay names the hosts that were not decided yet, and what it had told each one. None of them needs belay to
finish: a trial that is not kept is rolled back by the host itself. Look a few minutes later with
`belay status HOST`. Only a host that was asked to keep a system for the next boot has nothing that undoes it.

## Reading what happened on a host

```sh
belay exec HOST --sudo -- journalctl -b -u 'belay-*'              # the trials, rollbacks and checks of this boot
belay exec HOST --sudo -- journalctl -b -u belay-check-NAME       # one script or URL check
belay exec HOST --sudo -- belay-host check                        # run every check now
```

## A deploy that is refused

belay names the `belay doctor` that says how to fix what refused the hosts.

- **A trial is in progress.** Wait for it, or settle it with `belay confirm HOST` or `belay rollback HOST`.
- **An inhibitor.** NixOS refuses to replace something it cannot replace at run time, such as D-Bus. Use
  `belay deploy --goal boot HOST` and restart.
- **The boot partition is too full** (`boot-space`). These steps leave only the running system on the host, and delete
  all older generations. First make sure that the profile holds the running system, because `nixos-rebuild` and
  other tools point it at the refused one:

  ```sh
  belay exec HOST --sudo -- sh -c 'nix-env -p /nix/var/nix/profiles/system --set "$(readlink -f /run/current-system)"'
  belay status HOST
  ```

  Go on only when that shows `same` under `next boot` and no needed restart. Otherwise the running system has not booted
  here, and must not become the only one. Then delete the others, and let the installer remove their files:

  ```sh
  belay exec HOST --sudo -- nix-env -p /nix/var/nix/profiles/system --delete-generations old
  belay exec HOST --sudo -- /run/current-system/bin/switch-to-configuration boot
  ```

  When that fails because not a single byte is free, first delete what an interrupted copy left on the partition: files
  or folders whose names contain `.tmp`, in `/boot/nixos`, `/boot/kernels`, `/boot/limine/kernels` or `/boot/EFI/nixos`.

  A lower `configurationLimit` of the boot loader keeps the partition from filling up again. Deploy it before the next
  new kernel; 2 is the least that [boot protection](boot-protection.md#staging) works with.
- **The login may not use sudo.** belay runs `sudo -k --stdin -- env -- …`, so the login needs a rule for `env`,
  or for all commands.
- **The host does not accept builds from here.** belay then builds on the host. To build here, use a root login,
  add the login to the host's `nix.settings.trusted-users`, or set `build.signingPublicKeyFile`.

## A good system is rolled back

- "The checks did not pass in time": a check needs longer than `belay.timeout` (180 s). Raise the timeout, or make it
  `required = false`. A checked service that restarts every few seconds ends the same way, because it has to run for
  `belay.stableSeconds`: look at its log.
- "The activation took longer than its time limit": a service took too long to start. Raise `belay.activationTimeout`.
- "Nobody confirmed it in time": the belay that deployed ended or lost the host, or its new login or a check from
  there did not pass, which it says. With `belay.shim.confirm = "remote"`, nobody ran the `belay-host confirm`
  command that the switch printed.
- "The confirm did not finish in time": the checks passed, but the host could not keep the system.
  `journalctl -b -u 'belay-confirm-*'` shows why.
- A unit that failed for another reason counts too. `belay.failedUnits = "warn"` keeps the system and says so.
- "The process that ran the trial died" means that the host rolled back because nothing watched the new system
  any more. It was killed, for example because memory ran out or somebody ran `systemctl isolate`, or it hit an
  error, which `journalctl -b -u 'belay-trial-*'` shows.
- `users.users.LOGIN.linger = true` helps when the login's own user manager stops during the switch
  ([why](integrations.md#the-shim)).

## belay hangs or asks nothing

With several hosts, SSH may not ask questions, so load your key into an agent. A host that has to ask is
tried again alone. A host whose address does not answer costs ten seconds per address.

A server can also hold a login open until you approve it elsewhere, as Tailscale SSH does in check mode. belay
then shows the server's message, with its link, and waits up to two minutes. `belay status` for several hosts
does not wait: it calls such a host unreachable, because the login was not finished in time. Run
`belay status HOST` to see the message, or `belay doctor`, which waits for every host. A policy that asks for every
connection does not work with belay, which opens several in one deploy; `belay doctor` says when a host has one.

## Removing belay

1. Let every trial end, and restart the hosts that need it: `belay status` shows nothing on trial, no
   staged system and no needed restart.
2. Turn off `belay.shim.enable`, if you use it, and deploy that with belay.
3. Remove `belay.enable` and the other `belay.*` options, and switch with your other tool, such as
   `nixos-rebuild switch --target-host`. belay refuses to try a system without its engine.
4. Delete `/var/lib/belay` on the hosts. `/run/belay` is gone after a reboot.
