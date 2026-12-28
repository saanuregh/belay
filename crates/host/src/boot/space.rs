//! Whether the boot partition has room for what a new system boots with. Pure: the binary's
//! `loader::space` reads the partition.

use std::collections::BTreeSet;
use std::path::Path;

use super::LoaderKind;

/// A file in the installer's folder, or a folder of device trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootFile {
    pub name: String,
    pub bytes: u64,
}

/// What the installer calls its copy of a file of the store. It takes a copy of that name for the file and
/// does not write it again.
pub fn copy_name(kind: LoaderKind, source: &Path) -> Option<String> {
    let inside = source.strip_prefix("/nix/store").ok()?;
    let package = inside.iter().next()?.to_str()?;
    if kind != LoaderKind::SystemdBoot {
        return Some(inside.to_str()?.replace('/', "-"));
    }
    let file = inside.file_name()?.to_str()?;
    Some(if file == package {
        format!("{file}.efi")
    } else {
        format!("{package}-{file}.efi")
    })
}

/// The space on a partition with blocks of `block` bytes that the copies of `files` take, without those
/// that are there already.
pub fn needed(files: &[BootFile], present: &[BootFile], block: u64) -> u64 {
    let missing = files.iter().filter(|file| !holds(present, &file.name));
    missing.map(|file| in_blocks(file.bytes, block)).sum()
}

pub fn holds(present: &[BootFile], name: &str) -> bool {
    present.iter().any(|there| there.name == name)
}

/// The space that the installer makes free before it needs any. systemd-boot's deletes every file but the
/// `kept` ones, those of the systems in its menu. The others delete last, but write over what an
/// interrupted copy of the same file left.
pub fn reclaimed(
    kind: LoaderKind,
    files: &[BootFile],
    present: &[BootFile],
    kept: &BTreeSet<String>,
    block: u64,
) -> u64 {
    let goes = |there: &&BootFile| match kind {
        LoaderKind::SystemdBoot => !kept.contains(&there.name),
        _ => files
            .iter()
            .any(|file| there.name.strip_suffix(".tmp") == Some(&file.name)),
    };
    let goes = present.iter().filter(goes);
    goes.map(|there| in_blocks(there.bytes, block)).sum()
}

/// The other systems in systemd-boot's menu of `limit` generations once a new system is kept, or fewer.
/// `old` is the system to go back to, `held` the new one when a profile points at it already, and
/// `newest` gives the systems in that many of the newest generations.
pub fn listed<E>(
    limit: usize,
    old: Option<&str>,
    held: Option<&str>,
    newest: impl Fn(usize) -> Result<BTreeSet<String>, E>,
) -> Result<BTreeSet<String>, E> {
    let listed = newest(limit.saturating_sub(1))?;
    let Some(old) = old else {
        return Ok(listed);
    };
    let lacks_new = match held {
        Some(new) => !newest(limit)?.contains(new),
        None => false,
    };
    if listed.contains(old) && !lacks_new {
        return Ok(listed);
    }
    // Both become the newest generations then, and the new one may have become one before that.
    let mut listed = newest(limit.saturating_sub(3))?;
    listed.insert(old.to_string());
    Ok(listed)
}

fn in_blocks(bytes: u64, block: u64) -> u64 {
    let block = block.max(1);
    bytes.div_ceil(block).saturating_mul(block)
}

/// Why there is not enough room, or `None` when there is.
pub fn shortage(folder: &str, needed: u64, free: u64) -> Option<String> {
    (needed > free).then(|| {
        format!(
            "the boot partition is too full for the new system: what it boots with needs {} in {folder}, \
             and {} can be used. Make room there first, for example by deleting old generations",
            mebibytes(needed, true),
            mebibytes(free, false)
        )
    })
}

/// Rounded so that a shortage never reads as enough.
fn mebibytes(bytes: u64, up: bool) -> String {
    const MIB: u64 = 1024 * 1024;
    let count = if up { bytes.div_ceil(MIB) } else { bytes / MIB };
    format!("{count} MiB")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn file(name: &str, mib: u64) -> BootFile {
        BootFile {
            name: name.to_string(),
            bytes: mib * MIB,
        }
    }

    #[test]
    fn copies_are_named_as_nixos_names_them() {
        let name = |kind, path| copy_name(kind, Path::new(path));
        let kernel = "/nix/store/abc-linux-7.4/bzImage";
        for (kind, copy) in [
            (LoaderKind::SystemdBoot, "abc-linux-7.4-bzImage.efi"),
            (LoaderKind::Grub, "abc-linux-7.4-bzImage"),
            (LoaderKind::Limine, "abc-linux-7.4-bzImage"),
            (LoaderKind::Extlinux, "abc-linux-7.4-bzImage"),
        ] {
            assert_eq!(name(kind, kernel).as_deref(), Some(copy));
        }
        let alone = "/nix/store/abc-initrd";
        assert_eq!(
            name(LoaderKind::SystemdBoot, alone).unwrap(),
            "abc-initrd.efi"
        );
        assert_eq!(name(LoaderKind::Extlinux, alone).unwrap(), "abc-initrd");
        assert_eq!(name(LoaderKind::Extlinux, "/boot/kernel"), None);
    }

    #[test]
    fn only_what_is_not_there_yet_needs_room() {
        // One that was signed in place is larger, and not copied again.
        let there = [file("kernel", 13), file("initrd.tmp", 20)];
        let new = [file("kernel", 12), file("initrd", 30)];
        assert_eq!(needed(&new, &there, 4096), 30 * MIB);
        assert_eq!(needed(&new, &[], 4096), 42 * MIB);
        assert_eq!(needed(&new[..1], &there, 4096), 0);
    }

    #[test]
    fn a_file_takes_whole_blocks() {
        let small = BootFile {
            name: "a".to_string(),
            bytes: 4097,
        };
        assert_eq!(needed(std::slice::from_ref(&small), &[], 4096), 8192);
        assert_eq!(needed(&[small], &[], 0), 4097);
    }

    #[test]
    fn only_systemd_boot_deletes_before_it_copies() {
        let there = [
            file("kernel", 12),
            file("old", 30),
            file("initrd.tmp", 20),
            file("other.tmp", 7),
        ];
        let new = [file("kernel", 12), file("initrd", 30)];
        let kept = BTreeSet::from(["kernel".to_string(), "initrd".to_string()]);
        let freed = |kind| reclaimed(kind, &new, &there, &kept, 4096);
        assert_eq!(freed(LoaderKind::SystemdBoot), 57 * MIB);
        for kind in [LoaderKind::Grub, LoaderKind::Limine] {
            assert_eq!(freed(kind), 20 * MIB);
        }
    }

    #[test]
    fn the_menu_loses_a_generation_for_each_that_is_added() {
        let menu = |limit, old, held| {
            let newest = |count| {
                let systems = ["5", "4", "3", "2", "1"].iter().take(count);
                Ok::<_, ()>(systems.map(ToString::to_string).collect())
            };
            let listed = listed(limit, old, held, newest).unwrap();
            listed.into_iter().collect::<Vec<_>>().join(" ")
        };
        assert_eq!(menu(3, None, None), "4 5");
        assert_eq!(menu(3, Some("5"), None), "4 5");
        assert_eq!(menu(usize::MAX, Some("1"), None), "1 2 3 4 5");
        // The menu would lack the system to go back to.
        assert_eq!(menu(4, Some("1"), None), "1 5");
        assert_eq!(menu(2, Some("4"), None), "4");
        // The profile points at the new system, whose generation the menu lists, or would lack.
        assert_eq!(menu(4, Some("4"), Some("5")), "3 4 5");
        assert_eq!(menu(4, Some("4"), Some("1")), "4 5");
    }

    #[test]
    fn says_how_much_is_missing() {
        assert_eq!(shortage("/boot/nixos", 5 * MIB, 5 * MIB), None);
        let said = shortage("/boot/nixos", 5 * MIB + 1, 5 * MIB).unwrap();
        assert!(
            said.contains("needs 6 MiB in /boot/nixos, and 5 MiB can be used"),
            "{said}"
        );
    }
}
