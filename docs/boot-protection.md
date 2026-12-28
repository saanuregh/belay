# Boot protection

A switch cannot try a new kernel, initrd, device tree, firmware or init. Those take effect at the
next boot, and a kernel that does not boot leaves a host without a console unreachable. belay
therefore never makes untried boot inputs the boot default: the new system is booted once, judged
by the boot check, and only then committed.

## When a restart is needed

After a confirm, the engine compares the booted system with the new one. A restart is needed when
any of these differ: kernel, initrd, kernel modules, kernel parameters, device trees, init
interface, firmware, `etc/modprobe.d`, `fstab`, `crypttab`, a `system.switch.inhibitors` value, a
`belay.restart.triggers` value, or a running service the switch left alone
(`X-RestartIfChanged=false`) whose unit changed. A system kept for the next boot without being
activated (`belay deploy --goal boot`, the shim's `boot`) needs a restart with the reason
`not-activated`.

The deploy command reports a needed restart with exit 0. `belay.deploy.restart.when` decides what
happens next, and `belay deploy --restart` overrides it:

| `when` | Effect |
|---|---|
| `ask` (default) | asks after the wave settles; without a terminal it only reports the restart |
| `auto` | restarts, but only when the restart is protected or the host set `boot.protection = "none"` |
| `never` | only reports it; `belay restart HOST` does it later |

## Methods

`belay.boot.protection` picks how the first boot of a new system is protected. `auto` resolves on
the host at run time, in this order:

| Method | Needs | How it protects |
|---|---|---|
| `counting` | systemd-boot with `boot.loader.systemd-boot.bootCounting.enable` and a `configurationLimit` other than 1 | the new entry gets tries; a failed boot check marks it bad and reboots once |
| `oneshot` | systemd-boot or Limine (UEFI), `boot.loader.efi.canTouchEfiVariables` | `LoaderEntryOneShot` boots the new entry once; the default stays old |
| `grub-reboot` | GRUB, `/boot` a plain partition, no `boot.loader.grub.users` | GRUB's `next_entry` boots the new entry once; the default stays old |
| `kexec` | only when chosen; no appended initrd secrets | loads the new kernel without touching `/boot` or the profile until the boot check passes |
| `none` | | the new system becomes the default at confirm, as with plain NixOS |

`kexec` is never picked by `auto`: it can fail with some drivers and under Secure Boot. Without
`systemd.settings.Manager.RuntimeWatchdogSec` or a `panic=` kernel parameter, a kexec into a hung
kernel keeps the host down, and evaluation warns about it.

A method the host cannot use resolves to `none` with a warning that says why. On extlinux (U-Boot
boards) there is no one-time entry, so `auto` gives `none`. The first deploy that adds belay is
never protected, because the booted system has no boot check to come back to; it says "this
restart is not protected yet", or why the host cannot be protected at all. The same goes for a new kernel that
another tool installed without the shim, such as `nixos-rebuild`: belay did not stage it, so a failed boot check
does not go back.

`belay status` notes a missing protection only while a restart is needed; `-v` always says why.

## Staging

With `oneshot`, `grub-reboot` or `kexec`, a system is **staged** when it is confirmed with changed
boot inputs, and whenever it is kept for the next boot without being activated (`--goal boot`, the
shim's `boot`, a `switch` whose init interface changed), even with the same kernel. The default
stays the old system. With `oneshot` and `grub-reboot` the new system is
installed in the boot loader and the one-time entry is armed at once, so any reboot after that
tries the new system once, whether it comes from `belay restart`, `system.autoUpgrade.allowReboot`,
`colmena apply --reboot`, a person typing `reboot` or a power cut. With `kexec` nothing is
installed until the boot check passes: only `belay restart` boots the new system, and any other
reboot starts the old one.

The old system is what the boot loader starts by default at that moment, usually the last one you
confirmed. It need not have booted itself: its kernel, initrd and other boot inputs must be those of
the booted system. Otherwise the booted system becomes the default instead.
systemd-boot lists only generations that exist, and of those the newest `configurationLimit`. When the old
system or the new one is not one of them, for example because `nix-collect-garbage -d` deleted the old
generations or another tool went back to an early one, belay makes both the newest generations, the new one last, so `nixos-rebuild list-generations` shows them again. With `counting` the
same keeps a system in the menu that has started here, or that has the kernel of one. If the loader still
starts another system by default than belay asked for, the deploy ends with exit 4, and `belay restart`
refuses.

belay records the staged system before it arms the entry. So a power cut at any moment leaves either
the old system as the next boot, or a boot into the new one that is judged and can go back. While a
system is staged, links in `/nix/var/nix/gcroots` (`belay-staged` and `belay-default`) keep it and the
system to go back to from garbage collection.
`counting` makes the new system the default at once, so belay first records that it is on trial. If the install
is cut short, a failed boot check still goes back.

`configurationLimit = 1` leaves no room for the new system beside the old one; evaluation warns about it.

- The one-time entry of a new system can never be armed. The limit of the old system counts: raise it to 2
  or more in a deploy that needs no restart, before the next new kernel.
- `counting` has nothing to go back to, so it resolves to `none`. `auto` takes `oneshot` there when it can,
  because that at least keeps the old system the default.

If the one-time entry cannot be armed (a full EFI variable store, a read-only `grubenv`), the
system stays staged but unarmed: the default stays the old system, a warning says why, and
`belay restart` tries to arm it again and refuses with exit 3 if it still cannot. `restart.when =
"auto"` does not restart such a host.

`belay-host status` and `belay status -v` show the running and booted systems, the staged system,
whether the one-time entry is armed, the proof lines (what the loader will start), boot warnings,
the boot check state, and the next command to run.

## Room on the boot partition

Before anything changes, the engine compares what the new system boots with, its kernel, initrd and with
extlinux its device trees, with the free space of the boot partition. Without enough room it refuses with
`boot-space` (exit 3) and says how much is needed and how much can be used. A system whose files are there
already needs none.

- extlinux, GRUB and Limine get the new files before their installers delete old ones, so old ones do not
  count as free. systemd-boot's installer first deletes the files of generations that leave the menu, so
  those do.
- belay refuses only when it is certain. With another loader, when it cannot read the partition, or when the new system
  has another `efiSysMountPoint`, it goes on.
- `--goal test` is not checked, because it installs no boot loader. With extlinux and GRUB only `/boot` is
  looked at, and with systemd-boot only the EFI system partition, not `xbootldrMountPoint`. When you add
  that one because the partition is full, deploy it without a new kernel.

[Troubleshooting](troubleshooting.md#a-deploy-that-is-refused) says how to make room.

## The boot check

`belay-boot-check.service` judges every boot once, with the booted system's own engine. Until
it has a verdict, `status` reports it `pending`; a later switch that starts the unit again changes
nothing.

1. It clears any one-time entry, so a failure cannot loop.
2. If a trial is pending, it records `skipped`.
3. It runs the host's `belay.checks` until they pass, or until `belay.bootCheck.timeout` (300 s by
   default), when a check that still runs counts as failed. A check may be `multi-user.target` or a
   unit ordered after it, because the boot does not wait for the boot check. Checks with `required = false` are left out, and other failed units are logged, not
   fatal.
4. If the booted system is the staged one and the checks pass, it commits it: profile, boot
   default, and a readback of the loader configuration.
5. If the checks fail on a boot belay made, it marks a counted entry bad and reboots once into the
   old default; with `counting`, that is the newest entry that is not bad.

With `counting`, the unit is required by `boot-complete.target`, so systemd-boot's own
bless-boot logic agrees with the verdict. belay tells `systemd-bless-boot` where the boot partition is
(`boot.loader.efi.efiSysMountPoint`), so the partition need not be typed as an EFI system partition.

A new system that never gets as far as its boot check, such as a kernel that panics, uses up its
tries, and systemd-boot goes back to the newest entry that still has some or was marked good. That
system's boot check then records the failure: `status` shows it as a warning, and the failed system is
no longer the next boot. NixOS gives every new entry tries, so this also holds for a system that needed
no restart. A kernel that hangs uses up a try only when something resets the machine, so
set `systemd.settings.Manager.RuntimeWatchdogSec` and a `panic=` kernel parameter. Deploying the failed
system again gives it new tries.

`belay restart` waits for the host to answer with a new boot ID, then for the verdict, then for the
checks with `required = false`, which only warn. If the host
comes back on any other system than the one it should boot (the staged system, else the boot
default), it reports that the new system failed and exits 4.

## After a rollback

A tool that uses the shim has already pointed the system profile at the new system. The rollback points
it back and installs the boot loader of the old system. When systemd-boot's `configurationLimit` would
leave the old system out of the menu, or a garbage collection deleted its generation, the rollback makes it
the newest generation, as staging does. An old system that was only tested, as with `nixos-rebuild test`,
gets no generation and does not become the boot default: the profile then stays, and the trial says that
the rollback was not clean. The same goes for one that is not staged when belay cannot read what the boot
loader starts, as on extlinux. When
the old system is a specialisation, the profile goes back to its parent, the system that has it.

The boot loader of the old system is not installed when its kernel or initrd has never booted here and
another system is the default, because that would make them the default. The trial did not change the boot
loader, which goes on to start the system it started before. The old system is installed even then when a
tool made the new system the default before it switched to it, or when the default cannot be read and the
old system is not staged.

## A failing rollback

If the rollback itself cannot activate the old system and `belay.rollbackFailure = "reboot"` (the
default), the host reboots once into the old system, when that is the boot default. When a system is
staged, the rollback first clears the one-time entry and checks that the default is the old system. If it
cannot prove that, or when installing the old system's boot loader failed, it does not reboot and says why.
