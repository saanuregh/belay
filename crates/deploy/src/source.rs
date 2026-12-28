//! Which flake belay works on, and what Nix says about it: the folder the operator's programs
//! start in, and the Git revision a committed-only deploy fixes.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use crate::child;
use crate::error::{Error, Result};
use crate::inventory::{Source, fetch_may_ask};
use crate::ui::progress::{self, Step};

/// The environment variable that names the flake to use without `--flake`.
pub const FLAKE_ENV: &str = "BELAY_FLAKE";

/// The source to use when the command line names none: `BELAY_FLAKE`, else the current folder,
/// where Nix searches upwards. The message says which flake the variable chose; `here` is the
/// folder of the flake the caller stands in, and without either there is nothing to work on.
pub fn default_source(
    variable: Option<&OsStr>,
    here: Option<&Path>,
) -> Result<(Source, Option<String>)> {
    let Some(value) = variable.filter(|value| !value.is_empty()) else {
        return match here {
            Some(_) => Ok((Source::default(), None)),
            None => Err(Error::usage(format!(
                "no flake.nix in this folder or above; pass `--flake REF`, or set {FLAKE_ENV} to \
                 your flake's absolute path or URL to use belay from any folder"
            ))
            .with_see("https://github.com/saanuregh/belay#readme")),
        };
    };
    let reference = value
        .to_str()
        .filter(|value| value.starts_with('/') || value.contains(':'))
        .ok_or_else(|| {
            Error::usage(format!(
                "{FLAKE_ENV} must be an absolute path or a flake URL, not `{}`",
                value.display()
            ))
        })?;
    let elsewhere = here.filter(|here| *here != Path::new(reference.trim_end_matches('/')));
    let note = match elsewhere {
        Some(_) => ", not the flake here; pass `--flake .` for that one",
        None => "",
    };
    Ok((
        Source::Flake(reference.to_string()),
        Some(format!("using {reference} ({FLAKE_ENV}){note}")),
    ))
}

/// The nearest folder with a `flake.nix`, from `start` upwards to its Git repository's root, as
/// Nix searches.
pub fn flake_above(start: &Path) -> Option<&Path> {
    for folder in start.ancestors() {
        if folder.join("flake.nix").exists() {
            return Some(folder);
        }
        if folder.join(".git").exists() {
            return None;
        }
    }
    None
}

/// What Nix says about a flake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flake {
    /// The locked reference: with a revision when the flake is a commit or a clean checkout.
    pub url: String,
    pub revision: Option<String>,
    pub place: Place,
    /// Its input named `belay`, as the lock file has it.
    pub belay: Option<Box<LockedInput>>,
}

/// An input of a flake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedInput {
    /// When the locked commit was made, in seconds since 1970.
    pub made: i64,
    /// The source that the flake names, as attributes of a flake reference.
    pub original: serde_json::Value,
}

/// The input `name` of the flake whose locks `nix flake metadata` printed.
fn locked_input(locks: &serde_json::Value, name: &str) -> Option<LockedInput> {
    let root = &locks["nodes"][locks["root"].as_str()?];
    // One that follows another flake's input is a path and not a name.
    let node = &locks["nodes"][root["inputs"][name].as_str()?];
    Some(LockedInput {
        made: node["locked"]["lastModified"].as_i64()?,
        original: node.get("original")?.clone(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A Git checkout on this machine: its root, and the flake's folder below it (`dir`).
    Checkout { root: PathBuf, dir: String },
    /// A folder outside Git.
    Folder(PathBuf),
    /// Anything else, a commit named by its revision included.
    Remote { dir: String },
}

/// Runs `nix flake` with `words` on `reference` and returns what it prints.
fn nix_flake(words: &[&str], reference: &str) -> Result<String> {
    let mut command = Command::new("nix");
    command
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
        ])
        .args(words)
        .arg(reference);
    let label = format!("nix flake {}", words[0]);
    let step = (!fetch_may_ask(reference)).then(|| Step::start("reading the flake"));
    let output = child::capture(command, &label, None, progress::nix_stderr())?;
    drop(step);
    if !output.success() {
        return Err(Error::failed(format!(
            "`{label}` of {reference} failed ({}); its messages are above",
            output.status()
        )));
    }
    Ok(output.stdout)
}

impl Flake {
    /// The flake of `source`; `None` for `--file`.
    pub fn of(source: &Source) -> Result<Option<Flake>> {
        match source {
            Source::Flake(reference) | Source::Commit(reference) => {
                Flake::read(reference).map(Some)
            }
            Source::File { .. } => Ok(None),
        }
    }

    fn read(reference: &str) -> Result<Flake> {
        Flake::parse(&nix_flake(
            &["metadata", "--json", "--no-write-lock-file"],
            reference,
        )?)
    }

    fn parse(json: &str) -> Result<Flake> {
        #[derive(Deserialize)]
        struct Metadata {
            url: String,
            resolved: Resolved,
            revision: Option<String>,
            #[serde(default)]
            locks: serde_json::Value,
        }
        #[derive(Deserialize)]
        struct Resolved {
            #[serde(rename = "type")]
            kind: String,
            url: Option<String>,
            path: Option<String>,
            #[serde(default)]
            dir: String,
            rev: Option<String>,
            #[serde(rename = "ref")]
            reference: Option<String>,
        }
        let Metadata {
            url,
            resolved,
            revision,
            locks,
        } = serde_json::from_str(json).map_err(|source| {
            Error::failed("cannot read the output of `nix flake metadata`").with_source(source)
        })?;
        let named = resolved.rev.is_some() || resolved.reference.is_some();
        let local = resolved
            .url
            .as_deref()
            .and_then(|url| url.strip_prefix("file://"))
            .filter(|_| resolved.kind == "git" && !named);
        let place = match (local, resolved.path) {
            (Some(root), _) => Place::Checkout {
                root: decode(root),
                dir: resolved.dir,
            },
            (None, Some(path)) if resolved.kind == "path" => {
                Place::Folder(Path::new(&path).join(resolved.dir))
            }
            _ => Place::Remote { dir: resolved.dir },
        };
        Ok(Flake {
            url,
            revision,
            place,
            belay: locked_input(&locks, "belay").map(Box::new),
        })
    }

    /// The folder that holds `flake.nix`. A remote flake's is a read-only copy in the store.
    pub fn folder(&self) -> Result<PathBuf> {
        match &self.place {
            Place::Checkout { root, dir } => Ok(root.join(dir)),
            Place::Folder(folder) => Ok(folder.clone()),
            Place::Remote { dir } => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Fetched {
                    store_path: PathBuf,
                }
                let json = nix_flake(&["prefetch", "--json"], &self.url)?;
                let fetched: Fetched = serde_json::from_str(&json).map_err(|source| {
                    Error::failed("cannot read the output of `nix flake prefetch`")
                        .with_source(source)
                })?;
                Ok(fetched.store_path.join(dir))
            }
        }
    }

    /// The same flake at `revision`, whatever branch it is on.
    pub fn at(&self, revision: &str) -> Source {
        let (base, query) = self.url.split_once('?').unwrap_or((&self.url, ""));
        let mut parameters: Vec<String> = query
            .split('&')
            .filter(|parameter| {
                !parameter.is_empty()
                    && !parameter.starts_with("ref=")
                    && !parameter.starts_with("rev=")
            })
            .map(str::to_string)
            .collect();
        parameters.push(format!("rev={revision}"));
        Source::Commit(format!("{base}?{}", parameters.join("&")))
    }

    /// Whether Nix fetches this flake's Git LFS files.
    pub fn fetches_lfs(&self) -> bool {
        self.url
            .split_once('?')
            .is_some_and(|(_, query)| query.split('&').any(|parameter| parameter == "lfs=1"))
    }
}

/// A path from a `file://` URL, whose special characters are percent-encoded.
fn decode(path: &str) -> PathBuf {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        decoded.push(escaped.unwrap_or(bytes[index]));
        index += if escaped.is_some() { 3 } else { 1 };
    }
    PathBuf::from(std::ffi::OsString::from_vec(decoded))
}

#[cfg(test)]
mod tests;
