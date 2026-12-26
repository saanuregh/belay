//! The operator's side of a run: the settings, the programs they name, and the flake they come
//! from. Commands that need none of it never load it, so broken settings block neither
//! `belay status` nor a rollback on a host whose login is root.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::build;
use crate::child::{self, Stderr};
use crate::error::{Error, Result};
use crate::hooks::{self, RunDir};
use crate::inventory::Source;
use crate::programs::Programs;
use crate::settings::{self, Declared, Settings};
use crate::source::Flake;

#[derive(Debug, Default)]
pub struct Setup {
    /// The defaults when the source declares none.
    pub settings: Settings,
    /// Whether the source declares settings.
    pub declared: bool,
    pub programs: Programs,
    /// `None` for `--file`.
    pub flake: Option<Flake>,
}

impl Setup {
    /// Reads the settings of `source`, whose `flake` was read before, and makes their programs ready
    /// to run. `run_dir` keeps those programs from being garbage-collected during the run.
    pub fn load(source: &Source, flake: Option<Flake>, run_dir: &RunDir) -> Result<Setup> {
        let declared = settings::read(source)?;
        let folder = match (&flake, source) {
            (Some(flake), _) => Some(flake.folder()?),
            (None, Source::File { path, .. }) => Some(folder_of(path)),
            (None, _) => None,
        };
        if let Some(Declared { drv, .. }) = &declared {
            fetch(drv, run_dir)?;
        }
        let is_declared = declared.is_some();
        let settings = declared.map_or_else(Settings::default, |declared| declared.settings);
        Ok(Setup {
            programs: Programs::new(folder, &settings.path)?,
            settings,
            declared: is_declared,
            flake,
        })
    }
}

/// The setup of a command that may do without one, loaded once, when a host first needs it.
pub struct OnDemand<'a> {
    source: &'a Source,
    without: Setup,
    loaded: OnceCell<(Setup, RunDir)>,
}

impl<'a> OnDemand<'a> {
    pub fn new(source: &'a Source) -> OnDemand<'a> {
        OnDemand {
            source,
            without: Setup::default(),
            loaded: OnceCell::new(),
        }
    }

    /// The setup, or one without settings when none of it is `needed`.
    pub fn get(&self, needed: bool) -> Result<&Setup> {
        if !needed {
            return Ok(&self.without);
        }
        if let Some((setup, _)) = self.loaded.get() {
            return Ok(setup);
        }
        let run_dir = RunDir::create(&hooks::run_id())?;
        let setup = Setup::load(self.source, Flake::of(self.source)?, &run_dir)?;
        Ok(&self.loaded.get_or_init(|| (setup, run_dir)).0)
    }
}

/// The folder of a `--file` argument.
pub fn folder_of(path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_dir() {
        return path.to_path_buf();
    }
    match path.parent() {
        Some(parent) if parent.is_dir() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Builds the settings' derivation, which brings every program they name into the store.
fn fetch(drv: &str, run_dir: &RunDir) -> Result<()> {
    let link = run_dir.own().join("settings");
    let argv = build::nix(&["build", &format!("{drv}^out"), "--out-link"]);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).arg(link);
    let output = child::capture(command, "nix build", None, Stderr::Inherit)?;
    if output.success() {
        return Ok(());
    }
    Err(Error::failed(format!(
        "building the programs belaySettings names failed ({}); nix's messages are above",
        output.status()
    )))
}
