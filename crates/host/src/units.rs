//! systemd unit files with their `<unit>.d/*.conf` drop-ins, parsed the way
//! `switch-to-configuration` parses them to decide which units it leaves running.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::Error;

/// A unit's main file and drop-ins as bytes, in the order systemd applies them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSource {
    pub main: Vec<u8>,
    /// `(file name, content)` of `<unit>.d/*.conf`, sorted by file name.
    pub dropins: Vec<(OsString, Vec<u8>)>,
}

impl UnitSource {
    /// Reads the unit at `path`; `Ok(None)` when it does not exist.
    pub fn read(path: &Path) -> Result<Option<UnitSource>, Error> {
        let main = match fs::read(path) {
            Ok(main) => main,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io("read", path)(error)),
        };
        let mut dropins = Vec::new();
        for file in dropin_paths(path)? {
            let content = fs::read(&file).map_err(Error::io("read", &file))?;
            dropins.push((file.file_name().unwrap_or_default().to_os_string(), content));
        }
        Ok(Some(UnitSource { main, dropins }))
    }

    /// The merged settings: drop-ins after the main file, the last assignment of a key wins, and
    /// an empty assignment unsets it.
    pub fn parse(&self) -> UnitFile {
        let mut unit = UnitFile::default();
        unit.apply(&String::from_utf8_lossy(&self.main));
        for (_, content) in &self.dropins {
            unit.apply(&String::from_utf8_lossy(content));
        }
        unit
    }
}

/// Whether `unit` is a login session's scope, which logind names `session-<id>.scope` with the
/// audit session's number or `c` and a counter. It fails when a login ends before systemd starts
/// its scope, as short SSH commands do early in a boot, so it says nothing about the system.
pub fn is_login_session(unit: &str) -> bool {
    unit.strip_prefix("session-")
        .and_then(|rest| rest.strip_suffix(".scope"))
        .map(|id| id.strip_prefix('c').unwrap_or(id))
        .is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn dropin_paths(unit: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut dir_name = unit.file_name().unwrap_or_default().to_os_string();
    dir_name.push(".d");
    let dir = unit.with_file_name(dir_name);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io("list", &dir)(error)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(Error::io("list", &dir))?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "conf")
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

/// Merged unit settings: section → key → last value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitFile {
    sections: BTreeMap<String, BTreeMap<String, String>>,
}

impl UnitFile {
    pub fn parse(text: &str) -> UnitFile {
        let mut unit = UnitFile::default();
        unit.apply(text);
        unit
    }

    /// Applies one more file over the current settings.
    pub fn apply(&mut self, text: &str) {
        let mut section: Option<String> = None;
        let mut pending = String::new();
        let mut apply_line = |line: &str| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                return;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = Some(name.to_string());
                return;
            }
            let (Some(section), Some((key, value))) = (&section, line.split_once('=')) else {
                return;
            };
            let keys = self.sections.entry(section.clone()).or_default();
            let (key, value) = (key.trim(), value.trim());
            if value.is_empty() {
                keys.remove(key);
            } else {
                keys.insert(key.to_string(), value.to_string());
            }
        };
        for raw in text.lines() {
            // A trailing backslash continues the line.
            if let Some(start) = raw.strip_suffix('\\') {
                pending.push_str(start);
                pending.push(' ');
                continue;
            }
            pending.push_str(raw);
            let line = std::mem::take(&mut pending);
            apply_line(&line);
        }
        if !pending.is_empty() {
            apply_line(&pending);
        }
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.sections.get(section)?.get(key).map(String::as_str)
    }

    /// A boolean as `switch-to-configuration` reads it: `1`, `yes`, `true` and `on` are true.
    pub fn bool(&self, section: &str, key: &str, default: bool) -> bool {
        self.get(section, key).map_or(default, |value| {
            matches!(value, "1" | "yes" | "true" | "on")
        })
    }

    /// `switch-to-configuration` leaves this unit running on a change: it has
    /// `X-RestartIfChanged=false`, `RefuseManualStop=true` or `X-OnlyManualStart=true`.
    pub fn held_back(&self) -> bool {
        !self.bool("Service", "X-RestartIfChanged", true)
            || self.bool("Unit", "RefuseManualStop", false)
            || self.bool("Unit", "X-OnlyManualStart", false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/units")
            .join(name)
    }

    #[test]
    fn last_assignment_wins_and_empty_unsets() {
        let mut unit = UnitFile::parse(
            "[Unit]\nDescription=a\n# X=1\n; Y=1\n[Service]\nExecStart=/bin/a\nExecStart=/bin/b\nUser=x\n",
        );
        unit.apply("[Service]\nUser=\nExecStart=/bin/c \\\n  --flag\n");
        assert_eq!(unit.get("Unit", "Description"), Some("a"));
        assert_eq!(unit.get("Unit", "X"), None);
        assert_eq!(unit.get("Service", "ExecStart"), Some("/bin/c    --flag"));
        assert_eq!(unit.get("Service", "User"), None);
        let trailing = UnitFile::parse("[Service]\nX-RestartIfChanged=false\\");
        assert!(trailing.held_back());
    }

    #[test]
    fn booleans_as_switch_to_configuration_reads_them() {
        let unit = UnitFile::parse("[Unit]\nA=yes\nB=on\nC=1\nD=true\nE=no\nF=y\n");
        for key in ["A", "B", "C", "D"] {
            assert!(unit.bool("Unit", key, false), "{key}");
        }
        assert!(!unit.bool("Unit", "E", true));
        assert!(!unit.bool("Unit", "F", false));
        assert!(unit.bool("Unit", "Missing", true));
    }

    #[test]
    fn each_marker_holds_a_unit_back_only_in_its_section() {
        for text in [
            "[Service]\nX-RestartIfChanged=false\n",
            "[Unit]\nRefuseManualStop=true\n",
            "[Unit]\nX-OnlyManualStart=true\n",
        ] {
            assert!(UnitFile::parse(text).held_back(), "{text}");
        }
        for text in [
            "[Unit]\nX-RestartIfChanged=false\n",
            "[Service]\nRefuseManualStop=true\n",
            "[Service]\nX-RestartIfChanged=true\n",
            "[Service]\nExecStart=/bin/a\n",
        ] {
            assert!(!UnitFile::parse(text).held_back(), "{text}");
        }
    }

    #[test]
    fn drop_ins_apply_in_file_name_order_after_the_main_file() {
        let source = UnitSource::read(&fixture("dropins.service"))
            .unwrap()
            .expect("exists");
        let names: Vec<_> = source
            .dropins
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        assert_eq!(names, ["10-hold.conf", "20-release.conf"]);
        let unit = source.parse();
        assert_eq!(unit.get("Service", "X-RestartIfChanged"), Some("true"));
        assert!(!unit.held_back());
        assert_eq!(unit.get("Service", "ExecStart"), Some("/bin/dropins"));
    }

    #[test]
    fn a_marker_from_a_drop_in_holds_the_unit_back() {
        let source = UnitSource::read(&fixture("marked-by-dropin.service"))
            .unwrap()
            .expect("exists");
        assert!(source.parse().held_back());
    }

    #[test]
    fn only_logind_scopes_are_login_sessions() {
        for unit in ["session-c1.scope", "session-42.scope"] {
            assert!(is_login_session(unit), "{unit}");
        }
        for unit in [
            "session-c.scope",
            "session-cleanup.scope",
            "session-1.service",
            "session-.scope",
            "init.scope",
        ] {
            assert!(!is_login_session(unit), "{unit}");
        }
    }

    #[test]
    fn a_missing_unit_is_none() {
        assert_eq!(UnitSource::read(&fixture("absent.service")).unwrap(), None);
    }
}
