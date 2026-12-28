# shellcheck shell=sh disable=SC2123
#@ SC2123 (assigning PATH) is off because `PATH=@TOOLS@` is filled with the old system's sw/bin.
#@ The rollback script belay-host writes for each trial, rendered by `script::rollback_script`.
#@ Lines starting `#@` are notes for this file only. `#@section NAME` starts a part that the
#@ engine copies into the script, some parts only when the trial needs them, with each `@NAME@`
#@ replaced by a value. All parts together are one valid sh script, so shellcheck reads them as
#@ the engine assembles them.
#@section header
# Rolls back belay trial @TRIAL@ with the old system's tools only. Written by belay-host.
set -u
PATH=@TOOLS@
NIXOS_NO_CHECK=1
export PATH NIXOS_NO_CHECK
id=@ID@
dir=@DIR@
old=@OLD@
switch=@SWITCH@
leave_loader=@LEAVE_LOADER@
# `unknown` once the old system's `boot` did not run to its end: what the loader starts then is unproved.
loader=known
lock=unknown
boot=ok
worker=ended
#@section claim

# The decision link: whoever creates it first decides the trial.
claim() {
  if error=$(ln -s rolling-back "$dir/decision" 2>&1); then
    # Only now: a reload of systemd before `run` makes it forget the timer that started this unit.
    [ -z "${TRIGGER_UNIT-}" ] || echo "$TRIGGER_UNIT" >"$dir/trigger"
    exit 0
  fi
  if ! decision=$(readlink "$dir/decision"); then
    # /run is full or read-only. Nobody else decided: a confirm needs the link too, and one that comes
    # later sees that this unit ran.
    echo "cannot record the decision on trial $id ($error); rolling back anyway" >&2
    exit 0
  fi
  if [ "$decision" = confirmed ]; then
    echo "trial $id was confirmed; nothing to roll back"
    exit 1
  fi
  echo "trial $id is already decided ($decision); not rolling back again" >&2
  exit 255
}
#@section locked-out

# switch-to-configuration refuses at once when another run holds its lock.
locked_out() {
  while IFS= read -r line; do
    case $line in *"Could not acquire lock"*) return 0 ;; esac
  done <"$1"
  return 1
}
#@section uptime

# Whole seconds since boot: unlike the wall clock, they never step.
uptime_seconds() {
  read -r seconds _ </proc/uptime
  echo "${seconds%%.*}"
}
#@section held-system
#@ Only when the script reads the system profile: to restore it, or before a reboot.

# The system a profile entry holds: the entry itself, or the system inside a wrapper that links to
# its files, which deploy-rs makes. Every NixOS system has `nixos-version` at its top.
held_system() {
  version=$(readlink -e "$1/nixos-version") || return 1
  echo "${version%/nixos-version}"
}
#@section restore-profile
#@ Only when the system profile held the new system when the trial started.

# Sets `number` to the number of a generation's link.
generation_number() {
  number=${1##*/system-}
  number=${number%-link}
  case $number in '' | *[!0-9]*) return 1 ;; esac
}

# Points the system profile back at the newest generation that holds the old system, or at a new one
# when it needs one.
restore_profile() {
  # The old system, or the parent whose specialisation it is: a generation holds the parent.
  old_target=@OLD_TARGET@
  # How many of the newest generations the old system's boot menu lists; 0 for all.
  menu_limit=@MENU_LIMIT@
  # Whether the old system is the boot default or staged, and was not only tested.
  old_kept=@OLD_KEPT@
  best=
  best_number=0
  newest_number=0
  for link in /nix/var/nix/profiles/system-*-link; do
    generation_number "$link" || continue
    [ "$number" -gt "$newest_number" ] && newest_number=$number
    [ "$(held_system "$link")" = "$old_target" ] || continue
    if [ "$number" -gt "$best_number" ]; then
      best=$link
      best_number=$number
    fi
  done
  if [ -z "$best" ] && [ "$old_kept" = no ]; then
    echo "no generation of the system profile holds $old_target; the profile stays" >&2
    return 1
  fi
  newer=0
  for link in /nix/var/nix/profiles/system-*-link; do
    generation_number "$link" && [ "$number" -gt "$best_number" ] && newer=$((newer + 1))
  done
  if [ -z "$best" ] || { [ "$menu_limit" -gt 0 ] && [ "$newer" -ge "$menu_limit" ]; }; then
    # The menu would not list the old system, whose generation may have been garbage collected, and
    # would start the newest generation, the rejected one. So the old system becomes the newest, by a
    # link such as nix-env makes.
    holder=$old_target
    [ -z "$best" ] || holder=$(readlink "$best")
    link=/nix/var/nix/profiles/system-$((newest_number + 1))-link
    if ! [ -e "$holder" ] || ! ln -sT "$holder" "$link"; then
      echo "cannot make $old_target the newest generation, which the boot menu needs; the profile stays" >&2
      return 1
    fi
    best=$link
  fi
  ln -sfn "${best##*/}" "/nix/var/nix/profiles/.system-belay-$id" &&
    mv -T "/nix/var/nix/profiles/.system-belay-$id" /nix/var/nix/profiles/system
}
#@section clear-oneshot
#@ Only with `rollbackFailure = "reboot"`: the one-time entry of the staged record's loader,
#@ cleared with the old system's tools.

# A string field of the staged record, which belay-host writes on one line.
staged_field() {
  case $2 in
    *"\"$1\":\""*\"*)
      value=${2##*"\"$1\":\""}
      printf '%s\n' "${value%%\"*}"
      ;;
  esac
}

# Clears the loader's one-time boot entry and checks that none is left.
clear_oneshot() {
  case $1 in
    systemd-boot | limine)
      var=/sys/firmware/efi/efivars/LoaderEntryOneShot-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f
      if [ -e "$var" ]; then
        bootctl set-oneshot '' || return 1
      fi
      [ ! -e "$var" ]
      ;;
    grub)
      env=/boot/grub/grubenv
      [ -e "$env" ] || return 0
      grub-editenv "$env" unset next_entry || return 1
      grub-editenv "$env" list | while IFS= read -r line; do
        case $line in next_entry=?*) exit 1 ;; esac
      done
      ;;
    extlinux) return 0 ;;
    *) return 1 ;;
  esac
}
#@section record-start

# Puts the record in place only when all of it was written: a part reads as a rollback that failed.
write_record() {
  printf '%s\n' "$1" >"$dir/rollback.tmp" && mv "$dir/rollback.tmp" "$dir/rollback"
}

record() {
  [ -e "$dir/rollback" ] && return 0
  # What `claim` could not record then may fit now.
  [ -L "$dir/decision" ] || ln -s rolling-back "$dir/decision"
  hooks=ok
#@section record-hook
#@ Once per afterRollback hook.
  systemd-run @ARGS@ || hooks=failed
#@section record-no-reboot
  reboot=no
#@section reboot-decision
#@ Only with `rollbackFailure = "reboot"`. A failed rollback reboots once, and only when the proof
#@ holds that the boot default is the old system. While a system is staged, the staged record
#@ names the default (read back when it was staged) and the loader, whose one-time entry is
#@ cleared first, so the reboot cannot try the staged system.
  case "$1:$lock" in
    0:acquired | 4:acquired) ;;
    *)
      if [ -e "$dir/rebooted" ]; then
        echo "already rebooted once for trial $id"
      elif [ -e /var/lib/belay/staged.json ]; then
        staged=$(cat /var/lib/belay/staged.json)
        if [ "$(staged_field default "$staged")" != "$old" ]; then
          echo "the rollback failed, and a staged system would boot instead of $old; not rebooting" >&2
        elif [ "$loader" = unknown ]; then
          echo "the rollback failed, and so did the old system's boot; not rebooting" >&2
        elif [ "$(staged_field protection "$staged")" != kexec ] && ! clear_oneshot "$(staged_field loader "$staged")"; then
          echo "the rollback failed, and the one-time boot entry could not be cleared; not rebooting" >&2
        else
          echo "cleared the one-time boot entry; the boot loader starts $old by default"
          reboot=yes
        fi
      elif [ "$(held_system /nix/var/nix/profiles/system)" != "$old" ]; then
        echo "the rollback failed, and the system profile does not hold $old; not rebooting" >&2
      elif [ "$loader" = unknown ] || [ "$leave_loader" = yes ]; then
        echo "the rollback failed, and the boot loader may start another system than $old; not rebooting" >&2
      else
        reboot=yes
      fi
      ;;
  esac
#@section write-record
  text=$(
    echo "exit=$1"
    echo "lock=$lock"
    echo "hooks=$hooks"
    echo "boot=$boot"
    echo "worker=$worker"
    # The first step noted it, unless /run was full.
    trigger=${TRIGGER_UNIT-}
    [ -s "$dir/trigger" ] && read -r trigger <"$dir/trigger"
    [ -n "$trigger" ] && echo "trigger=$trigger"
    # `belay-host rollback` leaves it.
    [ -e "$dir/asked" ] && echo "asked=yes"
    systemctl list-units --state=failed --plain --no-legend --full | cut -d ' ' -f 1 |
      while IFS= read -r unit; do [ -n "$unit" ] && echo "failed=$unit"; done
    echo "reboot=$reboot"
  )
  if ! write_record "$text"; then
    # /run is full. The journal has the log, and the record matters more than the checks' output.
    rm -f "$dir/rollback.log" "$dir/check-output.json" "$dir/check-output.json.tmp"
    if ! write_record "$text"; then
      echo "cannot record how the rollback of trial $id ended:" >&2
      echo "$text" >&2
      # So that `stop-post` does not take this rollback for a killed one, and run the hooks again.
      rm -f "$dir/rollback.tmp" "$dir/rollback-started"
    fi
  fi
  if [ "$reboot" = yes ]; then
    touch "$dir/rebooted"
    echo "the rollback failed; rebooting once into $old" >&2
    systemctl reboot
  fi
}
#@section run-start

run() {
  # Not `: >file`, which ends the script when the file cannot be written.
  touch "$dir/rollback-started"
  echo "rolling back trial $id to $old"
  # Asked before the stop, which makes a worker that still runs a failed one too.
  if systemctl --quiet is-failed @TRIAL_SERVICE@; then
    worker=died
    # For the `stop-post` of a rollback that is killed.
    touch "$dir/worker-died"
    echo "the process that ran the trial died"
  fi
  systemctl stop @TRIAL_SERVICE@ || echo "could not stop the trial's worker" >&2
  # One call for each: a timer that is not loaded keeps systemd from stopping the other.
  systemctl stop @ACTIVATION_TIMER@ 2>/dev/null
  systemctl stop @CONFIRM_TIMER@ 2>/dev/null
  # The oneshot check the worker was running outlives it. Killed and not waited for: a check that
  # ignores SIGTERM must not hold up the rollback, nor fail while the old system is activated.
  check=
  [ -e "$dir/running-check" ] && read -r check <"$dir/running-check"
  if [ -n "$check" ]; then
    systemctl stop --no-block -- "$check"
    systemctl kill --signal=KILL -- "$check" 2>/dev/null
  fi
#@section activate
  status=1
  retry=@RETRY@
  log=$dir/rollback.log
  deadline=$(($(uptime_seconds) + retry))
  while :; do
    held=no
    if [ -n "$log" ]; then
      "$switch" test >"$log" 2>&1
      status=$?
      cat "$log"
      # A switch dies when it cannot write what it prints: run it again without the file.
      if [ "$status" -ne 0 ] && ! echo >>"$log"; then
        log=
        continue
      fi
      locked_out "$log" && held=yes
    else
      output=$("$switch" test 2>&1)
      status=$?
      echo "$output"
      case $output in *"Could not acquire lock"*) held=yes ;; esac
    fi
    if [ "$held" = no ]; then
      lock=acquired
      break
    fi
    if [ "$(uptime_seconds)" -ge "$deadline" ]; then
      lock=never
      echo "the switch lock stayed held for $retry seconds" >&2
      break
    fi
    sleep 1
  done
#@section restore-and-boot
#@ Only when the profile is restored. @INSTALL@ is the caller's NIXOS_INSTALL_BOOTLOADER, if any.
#@ An old system whose kernel never booted here leaves the loader alone, which starts another system:
#@ its `boot` would make its untried kernel the default.
  if [ "$lock" = acquired ]; then
    if restore_profile; then
      if [ "$leave_loader" = yes ]; then
        echo "$old is not known to boot here; the boot loader keeps its default"
      else
        # Stays when `boot` fails, for the `stop-post` of a rollback that is killed.
        touch "$dir/boot-started"
        if @INSTALL@"$switch" boot; then
          rm -f "$dir/boot-started"
        else
          boot=failed
          loader=unknown
          echo "the old system's boot failed; the boot default may still be the new system" >&2
        fi
      fi
    else
      boot=failed
    fi
  fi
#@section run-end
  [ -z "$check" ] || systemctl reset-failed -- "$check" 2>/dev/null
  record "$status"
  exit "$status"
}
#@section dispatch

# A rollback killed before it recorded its result is recorded as failed.
stop_post() {
  [ -e "$dir/rollback-started" ] || exit 0
  [ -e "$dir/rollback" ] && exit 0
  if [ -e "$dir/boot-started" ]; then
    boot=failed
    loader=unknown
  fi
  if [ -e "$dir/worker-died" ]; then
    worker=died
  fi
  record "${EXIT_STATUS:-killed}"
}

case ${1-} in
  claim) claim ;;
  run) run ;;
  stop-post) stop_post ;;
  *)
    echo "usage: $0 claim|run|stop-post" >&2
    exit 2
    ;;
esac
