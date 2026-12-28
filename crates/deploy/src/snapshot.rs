//! Committed-only deploys (`requireCommitted`): a deploy starts only from a checkout without
//! changes, and builds one fixed commit, so nothing edited during the run can reach a host.
//!
//! A `beforeBuild` hook may change files on purpose, such as re-encrypting secrets for a new host.
//! What it changes under its `mayChange` is added to a private copy of the Git index, and the
//! deploy then builds a commit object of that index, which no branch or tag names. The operator's
//! branch, index and working tree stay as they are; Git prunes the object later.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::child::{self, Output, Stderr};
use crate::error::{Error, Result};
use crate::inventory::Source;
use crate::source::{Flake, Place};
use crate::ui::{errln, notice};

/// The commit a deploy builds.
#[derive(Debug)]
pub enum Pinned {
    /// A flake that is not a checkout here, such as `github:org/infra`.
    Remote(Source),
    Checkout(Snapshot),
}

/// The checkout's commit plus what the hooks changed on purpose.
#[derive(Debug)]
pub struct Snapshot {
    flake: Flake,
    root: PathBuf,
    /// The flake's folder below the root, as a prefix: empty or `infra/`.
    prefix: String,
    revision: String,
    /// The private index.
    index: PathBuf,
    /// What hooks changed, from the root.
    changed: Mutex<BTreeSet<String>>,
}

/// Fixes the commit of `flake` for a deploy of `hosts`, or refuses it. Changes nothing outside
/// `run_dir`.
pub fn pin(flake: Option<&Flake>, source: &Source, hosts: &str, run_dir: &Path) -> Result<Pinned> {
    let no_revision = || {
        Error::refused(format!(
            "belaySettings has requireCommitted, which needs a flake in Git; {source} has no \
             Git revision"
        ))
    };
    let flake = flake.ok_or_else(no_revision)?;
    let (root, dir) = match (&flake.place, &flake.revision) {
        (Place::Checkout { root, dir }, _) => (root, dir),
        (Place::Remote { .. }, Some(_)) => {
            return Ok(Pinned::Remote(Source::Commit(flake.url.clone())));
        }
        _ => return Err(no_revision()),
    };
    let git = Git { root, index: None };
    let changes = git.changes()?;
    if !changes.is_empty() {
        return Err(Error::refused(format!(
            "not deploying {hosts}: belaySettings has requireCommitted, and {} has uncommitted \
             changes:\n{}\nCommit or stash them (`git stash -u`), then rerun; `belay build` \
             accepts uncommitted changes",
            root.display(),
            changes.join("\n")
        )));
    }
    let revision = flake.revision.clone().ok_or_else(no_revision)?;
    if git.read(&["rev-parse", "HEAD"])?.trim() != revision {
        return Err(Error::refused(format!(
            "{}'s commit changed while the deploy started; rerun it",
            root.display()
        )));
    }
    if let Some((path, filter)) = filtered(&git.attributes()?, flake.fetches_lfs()) {
        return Err(Error::refused(format!(
            "requireCommitted cannot deploy `{path}`: Git filters it (filter={filter}), and Nix \
             reads a commit without its filters"
        )));
    }
    let index = run_dir.join("index");
    let theirs = git.read(&["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
    let theirs = theirs.trim_end_matches('\n');
    std::fs::copy(theirs, &index).map_err(|source| {
        Error::failed(format!("cannot copy the Git index {theirs}")).with_source(source)
    })?;
    Ok(Pinned::Checkout(Snapshot {
        flake: flake.clone(),
        root: root.clone(),
        prefix: match dir.trim_matches('/') {
            "" => String::new(),
            dir => format!("{dir}/"),
        },
        revision,
        index,
        changed: Mutex::default(),
    }))
}

/// The commit [`pin`] fixes once nothing is uncommitted, and says what it leaves out until then.
/// `None` for a flake without commits.
pub fn last_commit(flake: &Flake) -> Result<Option<Source>> {
    let root = match (&flake.place, &flake.revision) {
        (Place::Checkout { root, .. }, _) => root,
        (Place::Remote { .. }, Some(_)) => return Ok(Some(Source::Commit(flake.url.clone()))),
        _ => return Ok(None),
    };
    let git = Git { root, index: None };
    let head = git.read(&["rev-parse", "HEAD"])?;
    let head = head.trim();
    if !git.changes()?.is_empty() {
        notice!(
            Info,
            None,
            "comparing with commit {}, without the uncommitted changes",
            &head[..head.len().min(8)]
        );
    }
    Ok(Some(flake.at(head)))
}

impl Pinned {
    pub fn snapshot(&self) -> Option<&Snapshot> {
        match self {
            Pinned::Remote(_) => None,
            Pinned::Checkout(snapshot) => Some(snapshot),
        }
    }

    /// The commit to build, once every `beforeBuild` hook ran.
    pub fn source(&self) -> Result<Source> {
        match self {
            Pinned::Remote(source) => Ok(source.clone()),
            Pinned::Checkout(snapshot) => snapshot.commit(),
        }
    }
}

impl Snapshot {
    fn git(&self) -> Git<'_> {
        Git {
            root: &self.root,
            index: Some(&self.index),
        }
    }

    /// Runs one hook, and adds what it changed under `may_change` to the deploy. A change it may
    /// not make is an error, and so is a file it may change that something else already changed:
    /// belay could not tell whose content it would deploy.
    pub fn around(&self, may_change: &[String], run: impl FnOnce() -> Result<()>) -> Result<()> {
        let may_change: Vec<String> = may_change
            .iter()
            .map(|path| {
                let normalized = path.trim_start_matches("./").trim_end_matches('/');
                format!("{}{normalized}", self.prefix)
            })
            .filter(|path| !path.is_empty())
            .collect();
        let before = self.git().differing()?;
        if let Some(path) = before.iter().find(|path| is_under(path, &may_change)) {
            return Err(Error::refused(format!(
                "`{path}`, which it may change, was already changed during this run, by an edit \
                 or by a hook that failed; commit or undo that, then rerun"
            )));
        }
        let ignored_before = self.git().ignored(&may_change)?;
        run()?;
        let ignored = self.git().ignored(&may_change)?;
        if let Some(path) = ignored.iter().find(|path| !ignored_before.contains(path)) {
            return Err(Error::refused(format!(
                "it made `{path}`, which Git ignores, so it would be missing from the system"
            )));
        }
        let after = self.git().differing()?;
        let changed: Vec<String> = after
            .into_iter()
            .filter(|path| !before.contains(path))
            .collect();
        if let Some(path) = changed.iter().find(|path| !is_under(path, &may_change)) {
            return Err(Error::refused(format!(
                "`{path}` changed while it ran, and is not under its `mayChange`"
            )));
        }
        if changed.is_empty() {
            return Ok(());
        }
        let mut arguments = vec!["--literal-pathspecs", "add", "-A", "--"];
        arguments.extend(changed.iter().map(String::as_str));
        self.git().read(&arguments)?;
        // `git add` takes a submodule's commit, not what is uncommitted in it, and says nothing.
        let left = self.git().differing()?;
        if let Some(path) = changed.iter().find(|path| left.contains(path)) {
            return Err(Error::refused(if self.root.join(path).is_dir() {
                format!(
                    "it changed files in the Git submodule `{path}`, which belay cannot deploy; let \
                     it commit them there"
                )
            } else {
                format!("`{path}` changed again right after it ended; rerun the deploy")
            }));
        }
        self.changed().extend(changed);
        Ok(())
    }

    fn changed(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.changed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The commit to build: the checkout's own, or an unnamed one on top of it with the hooks'
    /// changes. Says what is in it and what is not.
    fn commit(&self) -> Result<Source> {
        let short = &self.revision[..self.revision.len().min(8)];
        let left_out = self.git().differing()?;
        if !left_out.is_empty() {
            notice!(
                Warning,
                None,
                "not in this deploy, changed since it started: {}",
                left_out.join(", ")
            );
        }
        let changed = self.changed().clone();
        if changed.is_empty() {
            return Ok(self.flake.at(&self.revision));
        }
        notice!(
            Info,
            None,
            "building {short} plus what its hooks changed: {}",
            Vec::from_iter(changed).join(", ")
        );
        let tree = self.git().read(&["write-tree"])?;
        let message = format!("belay: {short} plus what its hooks changed");
        let commit = self.git().read(&[
            "commit-tree",
            tree.trim(),
            "-p",
            &self.revision,
            "-m",
            &message,
        ])?;
        Ok(self.flake.at(commit.trim()))
    }

    /// Names the files that changed during the run, by its hooks or not, once it is over: they
    /// refuse the next deploy until they are committed or undone.
    pub fn remind(&self) -> Result<()> {
        let mut changed = self.changed().clone();
        changed.extend(self.git().differing()?);
        if changed.is_empty() {
            return Ok(());
        }
        notice!(
            Warning,
            None,
            "these files changed during this run; commit or undo them, or the next deploy \
             is refused:"
        );
        for path in changed {
            errln!("  {path}");
        }
        Ok(())
    }
}

/// Git in the checkout, with its own index or the private one.
struct Git<'a> {
    root: &'a Path,
    index: Option<&'a Path>,
}

impl Git<'_> {
    /// Every uncommitted change and untracked file, as `git status` prints them.
    fn changes(&self) -> Result<Vec<String>> {
        Ok(status_lines(&self.read(&[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ])?))
    }

    fn run(&self, arguments: &[&str], stdin: Option<&[u8]>) -> Result<Output> {
        let mut command = Command::new("git");
        command.arg("-C").arg(self.root).args(arguments);
        for variable in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
            command.env_remove(variable);
        }
        if let Some(index) = self.index {
            command.env("GIT_INDEX_FILE", index);
        }
        // `commit-tree` needs a name, also on a machine where none is configured.
        for role in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{role}_NAME"), "belay")
                .env(format!("GIT_{role}_EMAIL"), "belay@localhost");
        }
        child::capture(command, "git", stdin, Stderr::Capture)
    }

    fn read(&self, arguments: &[&str]) -> Result<String> {
        self.read_with(arguments, None)
    }

    fn read_with(&self, arguments: &[&str], stdin: Option<&[u8]>) -> Result<String> {
        let output = self.run(arguments, stdin)?;
        if output.success() {
            return Ok(output.stdout);
        }
        let verb = arguments
            .iter()
            .find(|word| !word.starts_with('-'))
            .unwrap_or(&"");
        Err(Error::refused(format!(
            "`git {verb}` in {} failed ({}): {}",
            self.root.display(),
            output.status(),
            output.stderr.trim()
        )))
    }

    /// The `filter` attribute of every tracked file, as `git check-attr -z` prints it.
    fn attributes(&self) -> Result<String> {
        let files = self.read(&["ls-files", "-z"])?;
        self.read_with(
            &["check-attr", "-z", "--stdin", "filter"],
            Some(files.as_bytes()),
        )
    }

    /// The files under `folders` that Git ignores, and Nix with it.
    fn ignored(&self, folders: &[String]) -> Result<Vec<String>> {
        if folders.is_empty() {
            return Ok(Vec::new());
        }
        let mut arguments = vec![
            "--literal-pathspecs",
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--",
        ];
        arguments.extend(folders.iter().map(String::as_str));
        Ok(nul_separated(&self.read(&arguments)?))
    }

    /// The files, from the root, whose content or existence differs from the index.
    fn differing(&self) -> Result<Vec<String>> {
        // Settles files that were only touched. It exits 1 when some do differ.
        self.run(&["update-index", "-q", "--refresh"], None)?;
        let mut paths = nul_separated(&self.read(&[
            "diff-files",
            "--name-only",
            "-z",
            "--ignore-submodules=none",
        ])?);
        paths.extend(nul_separated(&self.read(&[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ])?));
        Ok(paths)
    }
}

fn nul_separated(text: &str) -> Vec<String> {
    text.split('\0')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// `git status --porcelain=v1 -z` as the lines it prints without `-z`, with unquoted paths. A
/// rename is followed by its old path.
fn status_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut entries = text.split('\0').filter(|entry| !entry.is_empty());
    while let Some(entry) = entries.next() {
        let renamed = entry.get(..2).is_some_and(|code| code.contains(['R', 'C']));
        let old = if renamed { entries.next() } else { None };
        match old {
            Some(old) => lines.push(format!("  {entry} (from {old})")),
            None => lines.push(format!("  {entry}")),
        }
    }
    lines
}

/// The first file with a Git filter in `git check-attr -z filter` output, except LFS files that
/// Nix fetches itself.
fn filtered(attributes: &str, fetches_lfs: bool) -> Option<(String, String)> {
    let fields: Vec<&str> = attributes.split('\0').collect();
    let (files, _) = fields.as_chunks::<3>();
    files
        .iter()
        .map(|[path, _, filter]| (path, *filter))
        .find(|(_, filter)| match *filter {
            "unspecified" | "unset" => false,
            "lfs" => !fetches_lfs,
            _ => true,
        })
        .map(|(path, filter)| (path.to_string(), filter.to_string()))
}

/// Whether `path` is one of `allowed` or below one of them.
fn is_under(path: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|allowed| {
        path.strip_prefix(allowed.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

#[cfg(test)]
mod tests;
