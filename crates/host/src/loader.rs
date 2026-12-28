//! Running the boot loaders: the facts protection is resolved from, keeping a confirmed system
//! (committing it as the boot default, or staging it with a one-time entry armed), clearing
//! one-time entries, reading the loader's configuration back, and loading a kexec image.

use std::fs;
use std::path::Path;

use belay_host::Error;
use belay_host::boot::{
    self, FAILED_FILE, FailedBoot, LoaderFacts, LoaderKind, PLAN_FILE, Plan, Resolved, Staged,
    files,
};
use belay_host::config::{BelayConfig, BootLoader};
use belay_host::restart::restart_reasons;
use belay_protocol::{BootReport, Protection};

mod adapters;
mod space;
mod staged;

pub use adapters::{
    armed, clear, default_system, exhausted_entry, given_up, load_kexec, prove_default, rearm,
};
pub use space::shortage;
pub use staged::{remove_staged, staged, write_staged};

use adapters::{counted_entry, drop_exhausted_entry};

use crate::Failure;
use crate::systemd;
use crate::tell::tell;
use crate::trial::profile::{
    PROFILE, generation_target, newest_systems, parent_of, profile_points_at, profile_system,
};
use crate::trial::{real_switch, realpath, switch_command};

const BOOTED: &str = "/run/booted-system";
const EFI_VARS: &str = "/sys/firmware/efi/efivars";
const GRUB_CFG: &str = "/boot/grub/grub.cfg";

pub fn booted() -> String {
    realpath(BOOTED).unwrap_or_default()
}

/// How a restart into `new` would be protected, and whether it changes what boots.
pub struct BootPlan {
    pub wanted: Protection,
    pub resolved: Resolved,
    pub loader: BootLoader,
    pub boot_change: bool,
}

impl BootPlan {
    pub fn report(&self) -> BootReport {
        BootReport {
            protection: self.resolved.protection,
            resolved_from: (self.wanted != self.resolved.protection).then_some(self.wanted),
            staged: None,
            armed: false,
            proof: Vec::new(),
            warnings: self.resolved.warnings.clone(),
        }
    }
}

pub fn plan(new: &str) -> Result<BootPlan, Error> {
    let config = BelayConfig::read(Path::new(new))?;
    let facts = facts(new, &config.boot_loader);
    let booted = booted();
    let reasons = restart_reasons(Path::new(&booted), Path::new(new), &systemd::liveness)?;
    Ok(BootPlan {
        wanted: config.boot_protection,
        resolved: boot::resolve_protection(config.boot_protection, &facts),
        loader: config.boot_loader,
        boot_change: boot::boot_inputs_changed(&reasons),
    })
}

/// The facts about this host and the loader `new` installs.
fn facts(new: &str, loader: &BootLoader) -> LoaderFacts {
    let new = Path::new(new);
    let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();
    let params = read(&new.join("kernel-params"));
    let watchdog = read(&new.join("etc/systemd/system.conf"))
        .lines()
        .filter_map(|line| line.trim().strip_prefix("RuntimeWatchdogSec="))
        .any(|value| !matches!(value.trim(), "" | "0" | "off" | "infinity"));
    let lockdown = read(Path::new("/sys/kernel/security/lockdown"));
    LoaderFacts {
        loader: loader.kind,
        counting_enabled: loader.counting,
        efi_vars_writable: loader.efi_variables && Path::new(EFI_VARS).is_dir(),
        grub_plain_partition: loader.kind == LoaderKind::Grub && grub_plain_partition(),
        grub_users_set: read(Path::new(GRUB_CFG)).contains("set superusers="),
        kexec_supported: Path::new("/sys/kernel/kexec_loaded").exists()
            && (lockdown.is_empty() || lockdown.contains("[none]")),
        initrd_secrets: new.join("append-initrd-secrets").exists(),
        watchdog_or_panic: watchdog || params.split_whitespace().any(|p| p.starts_with("panic=")),
        menu_limit: loader.configuration_limit,
        booted_engine: Path::new(BOOTED).join("belay.json").exists(),
    }
}

/// GRUB writes its environment block by sector, so it needs `/boot` on a plain partition with a
/// file system it can write: no device mapper or RAID below it, not a checksumming one.
fn grub_plain_partition() -> bool {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let Some(mount) = files::mount_of(&mountinfo, "/boot/grub") else {
        return false;
    };
    if !matches!(mount.fstype.as_str(), "ext2" | "ext3" | "ext4" | "vfat") {
        return false;
    }
    let Ok(device) = fs::canonicalize(&mount.source) else {
        return false;
    };
    let Some(name) = device.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let sys = Path::new("/sys/class/block").join(name);
    let stacked = fs::read_dir(sys.join("slaves")).is_ok_and(|mut d| d.next().is_some());
    !name.starts_with("md") && !sys.join("dm").exists() && !stacked
}

/// The system the boot loader starts by default: the old one while a system is staged; else what the
/// running system's loader's files say, when they tell; else the one the host went back to after a
/// failed boot trial, or the one the system profile holds. A tool may point the profile at a system
/// before it switches to it, so the loader's own files come first.
pub fn boot_default() -> Option<String> {
    if let Some(staged) = staged().filter(|staged| !staged.default.is_empty()) {
        return Some(staged.default);
    }
    let kind = BelayConfig::read(Path::new("/run/current-system"))
        .map_or(LoaderKind::Other, |config| config.boot_loader.kind);
    if let Ok(Some(default)) = default_system(kind) {
        return Some(default);
    }
    let profile = profile_system();
    match boot::read_record::<FailedBoot>(FAILED_FILE) {
        Ok(Some(failed)) if profile.as_deref() == Some(failed.target.as_str()) => {
            Some(failed.previous)
        }
        _ => profile,
    }
}

/// Whether the next boot starts `new`, whose system profile target is `target`: it is staged, or,
/// with nothing staged, the loader's default entry starts `new` (or, when the loader cannot be
/// read, the boot default falls back to `target`).
pub fn boots_next(new: &str, target: &str) -> bool {
    if let Some(staged) = staged() {
        return staged.holds(new);
    }
    let kind = BelayConfig::read(Path::new("/run/current-system"))
        .map_or(LoaderKind::Other, |config| config.boot_loader.kind);
    if let Ok(Some(default)) = default_system(kind) {
        return default == new;
    }
    boot_default().as_deref() == Some(target)
}

/// Whether a kept system ran here and passed its checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activated {
    /// A confirmed trial: staged only when its boot inputs changed.
    Yes,
    /// Kept for the next boot only (`--goal boot`, the shim's `boot`, a changed init interface):
    /// staged whenever the protection defers, so the next boot tries it once.
    No,
}

/// What keeping a system did to the boot loader.
pub struct Kept {
    pub boot: BootReport,
    /// Warnings for the confirm record.
    pub message: Option<String>,
}

/// Keeps a system for the next boot. A confirmed system ([`Activated::Yes`]) without a boot input
/// change, or any system without a deferring protection, becomes the boot default now
/// (`counting` arms its tries this way). Otherwise it is staged: `kexec` touches nothing; a
/// one-time entry points the profile at it, installs the loader of the system to fall back to
/// ([`fallback`]) so the default stays old, and arms the entry. When arming fails, it stays staged
/// without the entry: the default stays old and a restart into it is not protected. The loader is
/// read back afterwards; a mismatch is an error.
pub fn keep(
    new: &str,
    target: &str,
    environment: &[(String, String)],
    activated: Activated,
) -> Result<Kept, Error> {
    let plan = plan(new)?;
    let mut report = plan.report();
    let booted = booted();
    let kind = plan.loader.kind;
    let changes_boot = plan.boot_change || activated == Activated::No;
    if changes_boot && plan.resolved.defers {
        let staged = |default: String, armed| Staged {
            system: new.to_string(),
            target: target.to_string(),
            default,
            previous: booted.clone(),
            protection: plan.resolved.protection,
            loader: kind,
            armed,
            staged_at: systemd::unix_seconds(),
        };
        report.staged = Some(new.to_string());
        boot::remove_record(FAILED_FILE)?;
        let record = if plan.resolved.protection == Protection::Kexec {
            staged(boot_default().unwrap_or_else(|| booted.clone()), false)
        } else {
            let default = fallback(kind, new, &booted);
            let unarmed = staged(default.clone(), false);
            match stage(&unarmed, environment) {
                Ok(proof) => {
                    report.armed = true;
                    report.proof = proof;
                    staged(default, true)
                }
                Err(why) => {
                    if let Err(error) = clear(kind) {
                        tell(format!("belay-host: {error}"));
                    }
                    if let Err(wrong) = prove_default(kind, &default) {
                        write_staged(&staged(String::new(), false))?;
                        return Err(Error::Command {
                            command: format!("keep {new} for the next boot"),
                            message: format!("{why}; {wrong}, so do not restart this host"),
                        });
                    }
                    report.warnings.push(format!(
                        "could not arm the one-time boot entry ({why}); {new} is staged without \
                         it, so the boot default stays {default} and a restart into {new} is not \
                         protected"
                    ));
                    unarmed
                }
            }
        };
        write_staged(&record)?;
        return finish(new, report, true);
    }
    let mut previous = booted;
    if plan.resolved.protection == Protection::Counting {
        // systemd-boot goes back to another entry of the menu, so a tested system must stay there.
        previous = fallback(kind, new, &previous);
        let previous_target = generation_target(&previous, target)?;
        set_profile(target)?;
        list_in_menu(&[&previous_target, target], new, kind)?;
    }
    let on_trial = changes_boot && report.protection == Protection::Counting;
    if on_trial {
        // The commit makes it the default. Should nothing after that run any more, its boot check finds
        // here that it is on trial.
        report.staged = Some(new.to_string());
        write_plan(new, &report)?;
    }
    report.proof = commit(new, target, kind, environment)?;
    if on_trial {
        let name = counted_entry(new)?;
        report.armed = name.is_some();
        if let Some(name) = name {
            report
                .proof
                .push(format!("boot entry {name} counts its tries"));
        }
        write_staged(&Staged {
            system: new.to_string(),
            target: target.to_string(),
            default: new.to_string(),
            previous,
            protection: Protection::Counting,
            loader: kind,
            armed: report.armed,
            staged_at: systemd::unix_seconds(),
        })?;
    }
    finish(new, report, changes_boot)
}

fn finish(new: &str, boot: BootReport, boot_change: bool) -> Result<Kept, Error> {
    // The profile link and the loader's files must survive a power cut as the records do.
    // SAFETY: sync has no preconditions.
    unsafe { libc::sync() };
    write_plan(new, &boot)?;
    let message = (boot_change && !boot.warnings.is_empty()).then(|| boot.warnings.join("; "));
    Ok(Kept { boot, message })
}

fn write_plan(new: &str, boot: &BootReport) -> Result<(), Error> {
    let plan = Plan {
        system: new.to_string(),
        boot: boot.clone(),
    };
    boot::write_record(PLAN_FILE, &plan)
}

/// The shim's `boot`: keeps a changed system for the next boot ([`keep`], staged when the
/// protection defers) and returns the caller's exit status; `None` leaves a system that runs and
/// boots next already to the real program.
pub fn shim_boot(toplevel: &Path) -> Result<Option<i32>, Failure> {
    let new = toplevel.to_string_lossy().into_owned();
    let target = profile_target(toplevel);
    if crate::trial::running()? == new && boots_next(&new, &target) {
        return Ok(None);
    }
    if let Some(why) = shortage(&new) {
        return Err(Failure::Refused(why));
    }
    let kept = keep(
        &new,
        &target,
        &crate::trial::recorded_environment(),
        Activated::No,
    )?;
    tell_kept(&new, &kept);
    Ok(Some(belay_protocol::exit::OK))
}

/// What the system profile points at for `toplevel`: tools point it at the parent of a
/// specialisation before they run its program.
pub fn profile_target(toplevel: &Path) -> String {
    parent_of(toplevel).map_or_else(
        || toplevel.to_string_lossy().into_owned(),
        |(parent, _)| parent.to_string_lossy().into_owned(),
    )
}

/// Tells the shim's caller how `new` was kept for the next boot.
pub fn tell_kept(new: &str, kept: &Kept) {
    if let Some(message) = &kept.message {
        tell(format!("belay: {message}"));
    }
    match &kept.boot.staged {
        Some(staged) => tell(format!(
            "belay: staged {staged} for the next boot ({}); the boot default stays the old \
             system until it passes its boot check after a restart",
            boot::name(kept.boot.protection)
        )),
        None => tell(format!(
            "belay: {new} is the boot default from the next boot"
        )),
    }
}

/// Makes `new` the boot default now: profile, room in the menu, its `boot`, readback. Clears what an
/// earlier stage left, since this commit supersedes it, and gives a system that used up its tries new
/// ones. When the loader starts another system, a staged record without a default keeps a restart
/// from starting it.
pub fn commit(
    new: &str,
    target: &str,
    kind: LoaderKind,
    environment: &[(String, String)],
) -> Result<Vec<String>, Error> {
    set_profile(target)?;
    if let Err(error) = clear(kind) {
        tell(format!("belay-host: {error}"));
    }
    if kind == LoaderKind::SystemdBoot {
        drop_exhausted_entry(new)?;
    }
    list_in_menu(&[target], new, kind)?;
    install(new, environment)?;
    boot::remove_record(FAILED_FILE)?;
    let proof = match default_system(kind)? {
        Some(default) if default == new => {
            vec![format!("the boot loader starts {new} by default")]
        }
        Some(default) => {
            write_staged(&Staged {
                system: new.to_string(),
                target: target.to_string(),
                default: String::new(),
                previous: booted(),
                protection: Protection::None,
                loader: kind,
                armed: false,
                staged_at: systemd::unix_seconds(),
            })?;
            return Err(Error::Command {
                command: format!("{new}/bin/switch-to-configuration boot"),
                message: format!(
                    "the boot loader starts {default} by default, not {new}, so do not restart \
                     this host"
                ),
            });
        }
        None => Vec::new(),
    };
    remove_staged()?;
    Ok(proof)
}

/// Whether a restart into `system` boots what the booted system proved to work here: the same kernel,
/// initrd and other boot inputs.
fn tested(system: &str, booted: &str) -> Result<bool, Error> {
    let reasons = restart_reasons(Path::new(booted), Path::new(system), &systemd::liveness)?;
    Ok(!boot::boot_inputs_changed(&reasons))
}

/// [`boot::rollback_leaves_loader`] on this host. `kind` is the loader of `new`.
pub fn rollback_leaves_loader(old: &str, new: &str, kind: LoaderKind) -> bool {
    let booted = booted();
    if old == booted {
        return false;
    }
    let staged = staged().is_some_and(|staged| staged.system == old);
    let untested = || {
        !tested(old, &booted).unwrap_or_else(|error| {
            tell(format!(
                "belay-host: {error}; the rollback takes {old} for untested"
            ));
            false
        })
    };
    let default = default_system(kind).ok().flatten();
    boot::rollback_leaves_loader(default.as_deref(), old, new, staged, untested)
}

/// Whether `system` is known to be kept here: the loader, of the given `kind`, starts it by default, or it
/// waits for the boot that tries it. One that was only tested is not.
pub fn is_kept(system: &str, kind: LoaderKind) -> bool {
    staged().is_some_and(|staged| staged.system == system)
        || default_system(kind).is_ok_and(|default| default.as_deref() == Some(system))
}

/// The system that stays the boot default while `new` is staged, and that a failed boot trial goes
/// back to: what the loader starts now, usually the last system confirmed, when its boot inputs are
/// those of the booted system. Otherwise its kernel or initrd is untested here, and the booted
/// system it is.
pub fn fallback(kind: LoaderKind, new: &str, booted: &str) -> String {
    let confirmed = || -> Result<Option<String>, Error> {
        let Some(system) = default_system(kind)? else {
            return Ok(None);
        };
        if system == new || !real_switch(&system).exists() {
            return Ok(None);
        }
        Ok(tested(&system, booted)?.then_some(system))
    };
    match confirmed() {
        Ok(Some(system)) => system,
        Ok(None) => booted.to_string(),
        Err(error) => {
            tell(format!(
                "belay-host: {error}; the booted system stays the boot default"
            ));
            booted.to_string()
        }
    }
}

/// How many of the newest generations of the system profile the menu lists when `system` installs
/// its own systemd-boot; `None` when it lists all that exist, or for another boot loader. `kind` is the
/// loader of a system whose own settings do not say.
pub fn menu_limit(system: &str, kind: LoaderKind) -> Option<usize> {
    listed_generations(system, kind).filter(|&limit| limit != usize::MAX)
}

/// [`menu_limit`], but `usize::MAX` when systemd-boot lists all; `None` for another boot loader, which
/// gives the system it should start an entry of its own.
fn listed_generations(system: &str, kind: LoaderKind) -> Option<usize> {
    let (kind, limit) = match BelayConfig::read(Path::new(system)) {
        Ok(config) if config.boot_loader.kind != LoaderKind::Other => (
            config.boot_loader.kind,
            config.boot_loader.configuration_limit,
        ),
        Ok(config) => (kind, config.boot_loader.configuration_limit),
        Err(error) => {
            if kind == LoaderKind::SystemdBoot {
                tell(format!(
                    "belay-host: {error}; only the newest generation is sure to be in the menu"
                ));
            }
            (kind, Some(1))
        }
    };
    let limit = limit.filter(|&limit| limit > 0).unwrap_or(usize::MAX);
    (kind == LoaderKind::SystemdBoot).then_some(limit)
}

/// Makes sure that the menu that `installer` writes lists all `targets`: unless it does, each becomes
/// the newest generation in turn, and the profile points at the last. NixOS makes the newest generation
/// the default when its menu lacks the system it should start, and that one may be untested. Without a
/// limit too, because a garbage collection may have deleted a generation.
fn list_in_menu(targets: &[&str], installer: &str, kind: LoaderKind) -> Result<(), Error> {
    let Some(limit) = listed_generations(installer, kind) else {
        return Ok(());
    };
    let listed = newest_systems(limit)?;
    if !targets.iter().all(|target| listed.contains(*target)) {
        for target in targets {
            set_generation(target)?;
        }
    }
    Ok(())
}

/// Stages a system behind its default and arms its one-time entry; the proof, or why not. A power cut
/// may come after any step, so the loader starts a tested system by default throughout, and the
/// record is on disk before anything can start the new system: its boot check finds there what to
/// commit or to go back to.
fn stage(unarmed: &Staged, environment: &[(String, String)]) -> Result<Vec<String>, String> {
    let (new, default, kind) = (&unarmed.system, &unarmed.default, unarmed.loader);
    let text = |error: Error| error.to_string();
    let default_target = generation_target(default, &unarmed.target).map_err(text)?;
    set_profile(&unarmed.target).map_err(text)?;
    let both = [default_target.as_str(), unarmed.target.as_str()];
    // With room for one system, it is the default.
    let one = menu_limit(default, kind) == Some(1);
    let listed = if one { &both[..1] } else { &both };
    list_in_menu(listed, default, kind).map_err(text)?;
    install(default, environment).map_err(text)?;
    let proof = prove_default(kind, default)?;
    // An entry that an earlier stage armed starts a system this record does not name.
    clear(kind).map_err(text)?;
    write_staged(unarmed).map_err(text)?;
    let armed = rearm(kind, new, default).map_err(text)?;
    Ok(vec![proof, armed])
}

fn set_profile(target: &str) -> Result<(), Error> {
    if !profile_points_at(target) {
        set_generation(target)?;
    }
    Ok(())
}

/// Points the profile at `target` in a new generation, or in the newest one when that holds it.
fn set_generation(target: &str) -> Result<(), Error> {
    systemd::run("nix-env", &["--profile", PROFILE, "--set", target]).map(drop)
}

/// Runs a system's real `switch-to-configuration boot`, which makes it the loader's default.
fn install(system: &str, environment: &[(String, String)]) -> Result<(), Error> {
    let ran = systemd::capture(&mut switch_command(system, "boot", environment))?;
    // Both to stderr: stdout carries the JSON report of `start --goal boot`.
    let said = ran.output();
    if !said.is_empty() {
        tell(said);
    }
    if ran.success() {
        Ok(())
    } else {
        Err(systemd::exited(
            format!("{system}/bin/switch-to-configuration boot"),
            &ran,
        ))
    }
}

/// The boot section of a report: the plan of a restart still owed, else the running system's
/// protection now; the staged system; a failed boot trial.
pub fn boot_report() -> Option<BootReport> {
    let booted = booted();
    let staged = staged();
    let failed: Option<FailedBoot> = boot::read_record(FAILED_FILE).ok().flatten();
    // Another tool may have made another system the next one, which the plan knows nothing of.
    let plan = boot::read_record(PLAN_FILE)
        .ok()
        .flatten()
        .filter(|plan: &Plan| match &staged {
            Some(staged) => staged.system == plan.system,
            None => boots_next(&plan.system, &profile_target(Path::new(&plan.system))),
        });
    let on_trial = match (staged, plan.as_ref().and_then(Plan::on_trial)) {
        (Some(staged), _) => Some((staged.system, staged.armed)),
        // Its install was cut short before the staged record, but the loader starts it.
        (None, Some(system)) => {
            // Without root the loader's files mostly look empty, which is no answer.
            let readable = matches!(default_system(LoaderKind::SystemdBoot), Ok(Some(_)));
            let no_tries = readable && matches!(counted_entry(system), Ok(None));
            Some((system.to_string(), !no_tries))
        }
        (None, None) => None,
    };
    let mut report = match plan {
        Some(plan) if plan.system != booted => plan.boot,
        _ => {
            let running = realpath("/run/current-system")?;
            let config = BelayConfig::read(Path::new(&running)).ok()?;
            let facts = facts(&running, &config.boot_loader);
            let resolved = boot::resolve_protection(config.boot_protection, &facts);
            BootPlan {
                wanted: config.boot_protection,
                resolved,
                loader: config.boot_loader,
                boot_change: false,
            }
            .report()
        }
    };
    report.armed = on_trial.as_ref().is_some_and(|(_, armed)| *armed);
    report.staged = on_trial.map(|(system, _)| system);
    if let Some(failed) = failed {
        report.warnings.push(failed.warning());
    }
    Some(report)
}
