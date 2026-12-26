//! The loader adapters: reading each loader's default and entries back, arming and clearing its
//! one-time entry, and loading a kexec image.

use std::fs;
use std::path::Path;
use std::process::Command;

use belay_host::Error;
use belay_host::boot::LoaderKind;
use belay_host::boot::files::{self, SystemdBootEntry};
use belay_host::config::BelayConfig;

use super::{GRUB_CFG, menu_limit};
use crate::systemd;
use crate::trial::profile::profile_system;

const ONESHOT_VAR: &str =
    "/sys/firmware/efi/efivars/LoaderEntryOneShot-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
const GRUBENV: &str = "/boot/grub/grubenv";
/// Where NixOS puts the EFI system partition, most common first.
const ESP_CANDIDATES: [&str; 3] = ["/boot", "/efi", "/boot/efi"];

fn esp_roots() -> Vec<String> {
    let mut roots = Vec::new();
    if let Ok(path) = std::env::var("SYSTEMD_ESP_PATH")
        && !path.is_empty()
    {
        roots.push(path);
    }
    if let Ok(config) = BelayConfig::read(Path::new("/run/current-system"))
        && let Some(path) = config.boot_loader.efi_sys_mount_point
        && !path.is_empty()
        && !roots.contains(&path)
    {
        roots.push(path);
    }
    for candidate in ESP_CANDIDATES {
        if !roots.iter().any(|root| root == candidate) {
            roots.push(candidate.to_string());
        }
    }
    roots
}

fn esp_file(relative: &str) -> Option<String> {
    esp_roots()
        .into_iter()
        .map(|esp| format!("{}/{relative}", esp.trim_end_matches('/')))
        .find(|path| Path::new(path).exists())
}

fn read(path: &str) -> Result<String, Error> {
    fs::read_to_string(path).map_err(Error::io("read", Path::new(path)))
}

const SYSTEMD_BOOT_ENTRIES: &str = "loader/entries";

fn systemd_boot_entries() -> Result<Vec<SystemdBootEntry>, Error> {
    let Some(dir) = esp_file(SYSTEMD_BOOT_ENTRIES) else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir).map_err(Error::io("list", Path::new(&dir)))? {
        let entry = entry.map_err(Error::io("list", Path::new(&dir)))?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if file_name.ends_with(".conf") {
            let text = read(&entry.path().to_string_lossy())?;
            entries.push(SystemdBootEntry { file_name, text });
        }
    }
    entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    Ok(entries)
}

/// The system systemd-boot should start by default and the entry it gave up on for it, when boot
/// counting used up that entry's tries.
pub fn given_up() -> Result<Option<(String, String)>, Error> {
    let Some(conf) = esp_file("loader/loader.conf") else {
        return Ok(None);
    };
    let entries = systemd_boot_entries()?;
    Ok(files::systemd_boot_given_up(&read(&conf)?, &entries)
        .and_then(|entry| Some((entry.system()?, entry.file_name.clone()))))
}

/// The system the loader starts by default, when this loader's files tell.
pub fn default_system(kind: LoaderKind) -> Result<Option<String>, Error> {
    Ok(match kind {
        LoaderKind::SystemdBoot => {
            let Some(conf) = esp_file("loader/loader.conf") else {
                return Ok(None);
            };
            files::systemd_boot_default(&read(&conf)?, &systemd_boot_entries()?)
                .and_then(SystemdBootEntry::system)
        }
        LoaderKind::Limine => match esp_file("limine/limine.conf") {
            Some(conf) => files::limine_entries(&read(&conf)?)
                .into_iter()
                .next()
                .and_then(|entry| entry.system),
            None => None,
        },
        LoaderKind::Grub if Path::new(GRUB_CFG).exists() => {
            let cfg = read(GRUB_CFG)?;
            let entries = files::grub_entries(&cfg);
            files::grub_default(&cfg, &entries).and_then(|entry| entry.system.clone())
        }
        _ => None,
    })
}

/// The one-time entry identifier that starts `system`, outside the default entry.
fn entry_for(kind: LoaderKind, system: &str) -> Result<Option<String>, Error> {
    let starts = |found: &Option<String>| found.as_deref() == Some(system);
    Ok(match kind {
        LoaderKind::SystemdBoot => systemd_boot_entries()?
            .into_iter()
            .filter(|entry| starts(&entry.system()))
            .max_by_key(SystemdBootEntry::version)
            .map(|entry| entry.id()),
        LoaderKind::Limine => match esp_file("limine/limine.conf") {
            Some(conf) => files::limine_entries(&read(&conf)?)
                .into_iter()
                .skip(1)
                .find(|entry| starts(&entry.system))
                .map(|entry| entry.id),
            None => None,
        },
        LoaderKind::Grub => files::grub_entries(&read(GRUB_CFG)?)
            .into_iter()
            .filter(|entry| starts(&entry.system))
            .min_by_key(|entry| entry.top_index.is_some())
            .map(|entry| entry.path),
        _ => None,
    })
}

/// A program of the running system that the engine's PATH may lack.
fn tool(name: &str) -> String {
    let path = format!("/run/current-system/sw/bin/{name}");
    if Path::new(&path).exists() {
        path
    } else {
        name.to_string()
    }
}

fn arm(kind: LoaderKind, entry: &str) -> Result<(), Error> {
    match kind {
        LoaderKind::SystemdBoot | LoaderKind::Limine => {
            systemd::run("bootctl", &["set-oneshot", entry]).map(drop)
        }
        LoaderKind::Grub => {
            let editenv = tool("grub-editenv");
            if !Path::new(GRUBENV).exists() {
                systemd::run(&editenv, &[GRUBENV, "create"])?;
            }
            systemd::run(&editenv, &[GRUBENV, "set", &format!("next_entry={entry}")]).map(drop)
        }
        _ => Err(Error::Command {
            command: "arm".into(),
            message: "this boot loader has no one-time entry".into(),
        }),
    }
}

/// The one-time entry set for the next boot, if any.
pub fn armed(kind: LoaderKind) -> Result<Option<String>, Error> {
    match kind {
        LoaderKind::SystemdBoot | LoaderKind::Limine => {
            let bytes = match fs::read(ONESHOT_VAR) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(Error::io("read", Path::new(ONESHOT_VAR))(error)),
            };
            let units: Vec<u16> = bytes
                .get(4..)
                .unwrap_or_default()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .take_while(|&unit| unit != 0)
                .collect();
            Ok(Some(String::from_utf16_lossy(&units)).filter(|id| !id.is_empty()))
        }
        LoaderKind::Grub if Path::new(GRUBENV).exists() => {
            Ok(files::grubenv_value(&read(GRUBENV)?, "next_entry"))
        }
        _ => Ok(None),
    }
}

/// Clears a one-time entry, so nothing but the default boots next.
pub fn clear(kind: LoaderKind) -> Result<(), Error> {
    if armed(kind)?.is_none() {
        return Ok(());
    }
    match kind {
        LoaderKind::SystemdBoot | LoaderKind::Limine => {
            systemd::run("bootctl", &["set-oneshot", ""]).map(drop)
        }
        LoaderKind::Grub => {
            systemd::run(&tool("grub-editenv"), &[GRUBENV, "unset", "next_entry"]).map(drop)
        }
        _ => Ok(()),
    }
}

/// The systemd-boot entry of `system` when its name carries tries left.
pub(super) fn counted_entry(system: &str) -> Result<Option<String>, Error> {
    Ok(systemd_boot_entries()?
        .into_iter()
        .filter(|entry| entry.system().as_deref() == Some(system))
        .map(|entry| entry.file_name)
        .find(|name| files::systemd_boot_counters(name).is_some_and(|(left, _)| left > 0)))
}

/// The systemd-boot entry of `system` when boot counting gave up on it.
pub fn exhausted_entry(system: &str) -> Result<Option<String>, Error> {
    Ok(systemd_boot_entries()?
        .into_iter()
        .find(|entry| entry.exhausted() && entry.system().as_deref() == Some(system))
        .map(|entry| entry.file_name))
}

/// Removes every entry boot counting gave up on for `system`, because NixOS keeps an entry file
/// that exists: the next install writes it anew, with all its tries.
pub(super) fn drop_exhausted_entry(system: &str) -> Result<(), Error> {
    for entry in systemd_boot_entries()? {
        if entry.exhausted()
            && entry.system().as_deref() == Some(system)
            && let Some(path) = esp_file(&format!("{SYSTEMD_BOOT_ENTRIES}/{}", entry.file_name))
        {
            fs::remove_file(&path).map_err(Error::io("remove", Path::new(&path)))?;
        }
    }
    Ok(())
}

/// Loads a system's kernel for `systemctl kexec`, as its boot entry would start it.
pub fn load_kexec(system: &str) -> Result<String, Error> {
    let root = Path::new(system);
    let params = fs::read_to_string(root.join("kernel-params")).unwrap_or_default();
    let ran = systemd::capture(Command::new(tool("kexec")).args([
        "--load".to_string(),
        root.join("kernel").to_string_lossy().into_owned(),
        format!("--initrd={}", root.join("initrd").display()),
        format!("--append=init={system}/init {}", params.trim()),
    ]))?;
    let loaded = fs::read_to_string("/sys/kernel/kexec_loaded").unwrap_or_default();
    if ran.success() && loaded.trim() == "1" {
        Ok(format!("the kexec image of {system} is loaded"))
    } else {
        Err(Error::Command {
            command: "kexec --load".into(),
            message: format!(
                "exited with {} (kexec_loaded {}): {}",
                systemd::status_text(ran.code),
                loaded.trim(),
                ran.output()
            ),
        })
    }
}

/// Why there is no entry to arm. With one generation in the menu there is never one: the default has
/// it.
fn no_entry(system: &str, default: &str, menu_limit: Option<usize>) -> String {
    let mut message = format!("the boot loader has no entry for {system}");
    if menu_limit == Some(1) {
        message.push_str(&format!(
            ": boot.loader.systemd-boot.configurationLimit = 1 in {default} leaves room for one \
             system; belay needs at least 2 to try a new kernel"
        ));
    }
    message
}

/// Arms a staged system's one-time entry, unless it is armed already; the proof line. `default` is the
/// system whose installer wrote the menu.
pub fn rearm(kind: LoaderKind, system: &str, default: &str) -> Result<String, Error> {
    let entry = entry_for(kind, system)?.ok_or_else(|| Error::Command {
        command: "arm".into(),
        message: no_entry(system, default, menu_limit(default, kind)),
    })?;
    if armed(kind)?.as_deref() != Some(entry.as_str()) {
        arm(kind, &entry)?;
    }
    match armed(kind)? {
        Some(armed) if armed == entry => Ok(format!("the next boot tries {system} once ({entry})")),
        other => Err(Error::Command {
            command: "arm".into(),
            message: format!(
                "the one-time entry reads back as {}, not {entry}",
                other.as_deref().unwrap_or("not set")
            ),
        }),
    }
}

/// A proof line that the loader starts `expected` by default, or why not.
pub fn prove_default(kind: LoaderKind, expected: &str) -> Result<String, String> {
    match default_system(kind) {
        Ok(Some(default)) if default == expected && !Path::new(expected).exists() => Err(format!(
            "the boot loader starts {expected} by default, which is no longer in the Nix store"
        )),
        Ok(Some(default)) if default == expected => {
            Ok(format!("the boot loader starts {expected} by default"))
        }
        Ok(Some(default)) => Err(format!(
            "the boot loader starts {default} by default, not {expected}"
        )),
        Ok(None) if kind == LoaderKind::Other || kind == LoaderKind::Extlinux => Ok(format!(
            "the boot loader's default cannot be read back; the system profile holds {}",
            profile_system().unwrap_or_default()
        )),
        Ok(None) => Err("the boot loader's default cannot be read back".into()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::no_entry;

    #[test]
    fn a_missing_entry_is_blamed_on_a_menu_of_one() {
        let one = no_entry("/nix/store/n", "/nix/store/o", Some(1));
        assert!(
            one.contains("configurationLimit = 1 in /nix/store/o"),
            "{one}"
        );
        for limit in [None, Some(2)] {
            let other = no_entry("/nix/store/n", "/nix/store/o", limit);
            assert_eq!(other, "the boot loader has no entry for /nix/store/n");
        }
    }
}
