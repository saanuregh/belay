//! The staged record, and the garbage collection roots of the systems it names: while it exists,
//! `nix-collect-garbage -d` may delete neither the system that waits nor the one to go back to.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use belay_host::Error;
use belay_host::boot::{self, STAGED_FILE, Staged};

use crate::tell::tell;

const SYSTEM_ROOT: &str = "/nix/var/nix/gcroots/belay-staged";
const DEFAULT_ROOT: &str = "/nix/var/nix/gcroots/belay-default";

/// The staged record: a system waiting for the boot that tries it.
pub fn staged() -> Option<Staged> {
    boot::read_record(STAGED_FILE).ok().flatten()
}

/// Writes the staged record, its roots first, so no moment has a record without them. A root that
/// cannot be made costs only the protection from a garbage collection, so it is no error.
pub fn write_staged(staged: &Staged) -> Result<(), Error> {
    for (root, system) in [
        (SYSTEM_ROOT, staged.system.as_str()),
        (DEFAULT_ROOT, staged.goes_back_to()),
    ] {
        if let Err(error) = set_root(root, system) {
            tell(format!(
                "belay-host: {error}; a garbage collection may delete {system}"
            ));
        }
    }
    boot::write_record(STAGED_FILE, staged)
}

/// Removes the staged record, and then its roots.
pub fn remove_staged() -> Result<(), Error> {
    boot::remove_record(STAGED_FILE)?;
    for root in [SYSTEM_ROOT, DEFAULT_ROOT] {
        if let Err(error) = boot::remove_record(root) {
            tell(format!("belay-host: {error}"));
        }
    }
    Ok(())
}

/// Points a root at `system`, or removes it when there is none.
fn set_root(root: &str, system: &str) -> Result<(), Error> {
    if system.is_empty() {
        return boot::remove_record(root);
    }
    let temporary = format!("{root}.tmp");
    boot::remove_record(&temporary)?;
    let (root, temporary) = (Path::new(root), Path::new(&temporary));
    symlink(system, temporary).map_err(Error::io("create", temporary))?;
    fs::rename(temporary, root).map_err(Error::io("replace", root))
}
