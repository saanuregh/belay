//! Whether the boot loader's installer finds room for a new system on the boot partition. A partition
//! without it is noticed only when the new system already runs, so this is asked before. Whatever is not
//! known counts as enough room.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use belay_host::Error;
use belay_host::boot::LoaderKind;
use belay_host::boot::space::{self, BootFile};
use belay_host::config::BelayConfig;
use belay_protocol::Protection;

use super::{BootPlan, booted, fallback, menu_limit, plan};
use crate::trial::profile::{generation_target, newest_systems};

/// Why `new` does not fit on the boot partition, when that is certain.
pub fn shortage(new: &str) -> Option<String> {
    look(new).unwrap_or_else(|error| {
        eprintln!("belay-host: {error}; the room on the boot partition is not known");
        None
    })
}

fn look(new: &str) -> Result<Option<String>, Error> {
    let plan = plan(new)?;
    let kind = plan.loader.kind;
    let Some(folder) = folder(&plan)? else {
        return Ok(None);
    };
    let files = boot_files(new, kind)?;
    let present = present(&folder)?;
    // Where the booted system's copies are not known by their names, the new one's would not be either.
    let booted = booted();
    let known = boot_files(&booted, kind)?;
    if known.is_empty() || !known.iter().all(|file| space::holds(&present, &file.name)) {
        return Ok(None);
    }
    let mut kept = BTreeSet::new();
    if kind == LoaderKind::SystemdBoot {
        for system in listed(new, &plan, &booted)? {
            kept.extend(boot_files(&system, kind)?.into_iter().map(|file| file.name));
        }
    }
    let (block, free) = room(&folder)?;
    let free = free.saturating_add(space::reclaimed(kind, &files, &present, &kept, block));
    let needed = space::needed(&files, &present, block);
    Ok(space::shortage(&folder.display().to_string(), needed, free))
}

/// The systems in systemd-boot's menu once `new` is kept, or fewer.
fn listed(new: &str, plan: &BootPlan, booted: &str) -> Result<BTreeSet<String>, Error> {
    let kind = plan.loader.kind;
    let goes_back = matches!(
        plan.resolved.protection,
        Protection::Oneshot | Protection::Counting
    )
    .then(|| fallback(kind, new, booted));
    // A staged system is put into the menu by the installer of the system to go back to.
    let installer = match &goes_back {
        Some(old) if plan.resolved.defers => old,
        _ => new,
    };
    let limit = menu_limit(installer, kind).unwrap_or(usize::MAX);
    let mut listed = newest_systems(limit - 1)?;
    if let Some(old) = goes_back {
        let old = generation_target(&old, new)?;
        if !listed.contains(&old) {
            // `list_in_menu` makes both the newest generations then, after `new` became one already.
            listed = newest_systems(limit.saturating_sub(3))?;
            listed.insert(old);
        }
    }
    listed.insert(new.to_string());
    Ok(listed)
}

/// Where the installer copies the files to; `None` when it copies none, or that is not known.
fn folder(plan: &BootPlan) -> Result<Option<PathBuf>, Error> {
    let esp = plan.loader.efi_sys_mount_point.as_deref();
    let on_esp = |folder: &str| Some(Path::new(esp?).join(folder));
    let folder = match plan.loader.kind {
        LoaderKind::SystemdBoot | LoaderKind::Limine if moves(esp) => None,
        LoaderKind::SystemdBoot => on_esp("EFI/nixos"),
        LoaderKind::Limine => on_esp("limine/kernels"),
        LoaderKind::Extlinux => Some(PathBuf::from("/boot/nixos")),
        // GRUB reads them from the store when `/boot` is on the same file system.
        LoaderKind::Grub if device(Path::new("/boot"))? != device(Path::new("/nix/store"))? => {
            Some(PathBuf::from("/boot/kernels"))
        }
        LoaderKind::Grub | LoaderKind::Other => None,
    };
    Ok(folder.filter(|folder| folder.is_dir()))
}

/// Whether the new system has its boot partition elsewhere than the running one.
fn moves(esp: Option<&str>) -> bool {
    BelayConfig::read(Path::new("/run/current-system"))
        .is_ok_and(|running| running.boot_loader.efi_sys_mount_point.as_deref() != esp)
}

fn device(path: &Path) -> Result<u64, Error> {
    let metadata = fs::metadata(path).map_err(Error::io("inspect", path))?;
    Ok(metadata.dev())
}

/// What the installer copies for `system`; without Xen, whose files have other names.
fn boot_files(system: &str, kind: LoaderKind) -> Result<Vec<BootFile>, Error> {
    let system = Path::new(system);
    let mut names = vec!["kernel"];
    // With secrets systemd-boot's installer makes another file of it, whose name does not tell.
    if kind != LoaderKind::SystemdBoot || !system.join("append-initrd-secrets").exists() {
        names.push("initrd");
    }
    if kind == LoaderKind::Extlinux {
        names.push("dtbs");
    }
    let mut files = Vec::new();
    for name in names {
        let Ok(source) = fs::canonicalize(system.join(name)) else {
            continue;
        };
        if let Some(name) = space::copy_name(kind, &source) {
            let bytes = size(&source)?;
            files.push(BootFile { name, bytes });
        }
    }
    Ok(files)
}

fn present(folder: &Path) -> Result<Vec<BootFile>, Error> {
    let mut present = Vec::new();
    for entry in fs::read_dir(folder).map_err(Error::io("list", folder))? {
        let entry = entry.map_err(Error::io("list", folder))?;
        present.push(BootFile {
            name: entry.file_name().to_string_lossy().into_owned(),
            bytes: size(&entry.path())?,
        });
    }
    Ok(present)
}

/// The bytes of a file, or of all files in a folder.
fn size(path: &Path) -> Result<u64, Error> {
    let metadata = fs::symlink_metadata(path).map_err(Error::io("inspect", path))?;
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }
    let mut bytes = 0;
    for entry in fs::read_dir(path).map_err(Error::io("list", path))? {
        bytes += size(&entry.map_err(Error::io("list", path))?.path())?;
    }
    Ok(bytes)
}

/// The block size of the file system that holds `folder`, and the bytes that root can still use.
#[allow(clippy::unnecessary_cast)]
fn room(folder: &Path) -> Result<(u64, u64), Error> {
    let failed = |source| Error::io("read the free space of", folder)(source);
    let path = CString::new(folder.as_os_str().as_bytes())
        .map_err(|source| failed(std::io::Error::other(source)))?;
    // SAFETY: an all-zero statvfs is a valid value of the plain C struct.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a C string and `stat` a statvfs, and both outlive the call.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) } != 0 {
        return Err(failed(std::io::Error::last_os_error()));
    }
    let block = stat.f_frsize as u64;
    let blocks = (stat.f_bfree as u64).saturating_sub(kept_by_ext4(device(folder)?));
    Ok((block, blocks.saturating_mul(block)))
}

/// The free blocks that ext4 gives to nobody, root included; 0 on another file system.
fn kept_by_ext4(device: u64) -> u64 {
    let (major, minor) = (libc::major(device), libc::minor(device));
    let name = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}"));
    let kept = name.ok().and_then(|name| {
        let file = Path::new("/sys/fs/ext4").join(name.file_name()?);
        fs::read_to_string(file.join("reserved_clusters")).ok()
    });
    kept.and_then(|kept| kept.trim().parse().ok()).unwrap_or(0)
}
