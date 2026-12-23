//! Reading the boot loaders' own files: which system an entry starts, which entry is the default,
//! and the identifier a one-time entry names. Also `/proc/self/mountinfo`, for where `/boot` lives.

use std::cmp::Reverse;

/// The toplevel a kernel command line starts: the directory of its `init=`.
pub fn system_of_cmdline(cmdline: &str) -> Option<String> {
    cmdline
        .split_whitespace()
        .find_map(|word| word.strip_prefix("init="))
        .and_then(|init| init.strip_suffix("/init"))
        .map(String::from)
}

/// A systemd-boot entry file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemdBootEntry {
    pub file_name: String,
    pub text: String,
}

impl SystemdBootEntry {
    pub fn id(&self) -> String {
        systemd_boot_entry_id(&self.file_name)
    }

    /// The system the entry starts, from its `options` line.
    pub fn system(&self) -> Option<String> {
        self.text.lines().find_map(|line| {
            line.trim()
                .strip_prefix("options")
                .and_then(system_of_cmdline)
        })
    }

    /// The generation. NixOS up to 26.11 writes `version Generation 12 NixOS …`, later ones
    /// `version 12`.
    pub fn version(&self) -> Option<u64> {
        let version = self.value("version")?;
        let version = version.strip_prefix("Generation ").unwrap_or(version);
        version.split_whitespace().next()?.parse().ok()
    }

    /// Whether boot counting gave up on the entry: every try is used, or it was marked bad.
    pub fn exhausted(&self) -> bool {
        systemd_boot_counters(&self.file_name).is_some_and(|(left, _)| left == 0)
    }

    fn value(&self, key: &str) -> Option<&str> {
        value_of(&self.text, key)
    }
}

/// The value of a `key value` line, in `loader.conf` and in entry files.
fn value_of<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (name, value) = line.trim().split_once(char::is_whitespace)?;
        (name == key).then(|| value.trim())
    })
}

fn systemd_boot_preferred<'a>(
    loader_conf: &str,
    entries: &'a [SystemdBootEntry],
) -> Option<&'a SystemdBootEntry> {
    let id = value_of(loader_conf, "preferred")?;
    entries.iter().find(|entry| entry.id() == id)
}

/// systemd-boot: the entry `loader.conf` prefers, when boot counting gave up on it, so that the
/// loader starts another one.
pub fn systemd_boot_given_up<'a>(
    loader_conf: &str,
    entries: &'a [SystemdBootEntry],
) -> Option<&'a SystemdBootEntry> {
    systemd_boot_preferred(loader_conf, entries).filter(|entry| entry.exhausted())
}

/// systemd-boot: the entry `loader.conf` starts. `preferred` is skipped once it is exhausted;
/// `default` is not, and its `nixos-*` form is the first match in the menu's order, which puts
/// exhausted entries last. `None` when no entry matches, or for any other glob. A generation and its
/// specialisations differ only in the name, which systemd-boot compares by its own rules, so
/// between those the answer may be wrong.
pub fn systemd_boot_default<'a>(
    loader_conf: &str,
    entries: &'a [SystemdBootEntry],
) -> Option<&'a SystemdBootEntry> {
    if let Some(preferred) =
        systemd_boot_preferred(loader_conf, entries).filter(|entry| !entry.exhausted())
    {
        return Some(preferred);
    }
    let default = value_of(loader_conf, "default")?;
    match default.strip_suffix('*') {
        Some(prefix) if !prefix.contains(['*', '?', '[']) => entries
            .iter()
            .filter(|entry| entry.id().starts_with(prefix))
            .min_by_key(|entry| {
                (
                    entry.exhausted(),
                    entry.value("sort-key").is_none(),
                    entry.value("sort-key"),
                    Reverse(entry.version()),
                    Reverse(entry.id()),
                )
            }),
        _ => entries.iter().find(|entry| entry.id() == default),
    }
}

/// systemd-boot: an entry file's identifier, its name without the boot counters
/// (`nixos-abc+2-1.conf` is `nixos-abc.conf`).
pub fn systemd_boot_entry_id(file_name: &str) -> String {
    let Some(stem) = file_name.strip_suffix(".conf") else {
        return file_name.to_string();
    };
    match stem.rfind('+') {
        Some(plus)
            if !stem[plus + 1..].is_empty()
                && stem[plus + 1..]
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '-') =>
        {
            format!("{}.conf", &stem[..plus])
        }
        _ => file_name.to_string(),
    }
}

/// systemd-boot: the boot counters in an entry file's name, `(tries left, tries done)`.
pub fn systemd_boot_counters(file_name: &str) -> Option<(u32, u32)> {
    let stem = file_name.strip_suffix(".conf")?;
    let counters = &stem[stem.rfind('+')? + 1..];
    let (left, done) = counters.split_once('-').unwrap_or((counters, "0"));
    Some((left.parse().ok()?, done.parse().ok()?))
}

/// A Limine menu entry that boots something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimineEntry {
    /// The Boot Loader Interface identifier Limine publishes and accepts in
    /// `LoaderEntryOneShot`: the entry's path with `/` as `.` and other unsafe bytes as `-`, and a
    /// `-N` suffix on the Nth entry that maps to the same identifier.
    pub id: String,
    pub system: Option<String>,
}

/// Limine: the bootable entries of `limine.conf` in menu order; with NixOS's `default_entry: 1`
/// the first one is the default.
pub fn limine_entries(conf: &str) -> Vec<LimineEntry> {
    struct Raw {
        level: usize,
        path: String,
        cmdline: Option<String>,
    }
    let mut raw: Vec<Raw> = Vec::new();
    let mut parents: Vec<String> = Vec::new();
    for line in conf.lines() {
        if let Some(rest) = line.strip_prefix('/') {
            let level = 1 + rest.chars().take_while(|&c| c == '/').count();
            let name = rest.trim_start_matches('/');
            let name = name.strip_prefix('+').unwrap_or(name).trim_start();
            parents.truncate(level - 1);
            let escaped: String = name
                .chars()
                .flat_map(|c| match c {
                    '\\' | '/' | '#' => vec!['\\', c],
                    c => vec![c],
                })
                .collect();
            parents.push(escaped);
            raw.push(Raw {
                level,
                path: parents.join("/"),
                cmdline: None,
            });
        } else if let (Some(entry), Some(cmdline)) =
            (raw.last_mut(), line.trim().strip_prefix("cmdline:"))
        {
            entry.cmdline = Some(cmdline.trim().to_string());
        }
    }
    let mut entries: Vec<LimineEntry> = Vec::new();
    let mut bases: Vec<String> = Vec::new();
    for (index, entry) in raw.iter().enumerate() {
        let has_children = raw
            .get(index + 1)
            .is_some_and(|next| next.level > entry.level);
        if has_children {
            continue;
        }
        let base: String = entry
            .path
            .chars()
            .map(|c| match c {
                '/' => '.',
                c if c.is_ascii_alphanumeric() || "+_.@-".contains(c) => c,
                _ => '-',
            })
            .collect();
        let duplicates = bases.iter().filter(|other| **other == base).count();
        let id = if duplicates == 0 {
            base.clone()
        } else {
            format!("{base}-{}", duplicates + 1)
        };
        bases.push(base);
        entries.push(LimineEntry {
            id,
            system: entry.cmdline.as_deref().and_then(system_of_cmdline),
        });
    }
    entries
}

/// A GRUB menu entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrubEntry {
    /// The titles from the top menu down, joined by `>`, as `grub-reboot` takes them.
    pub path: String,
    pub system: Option<String>,
    /// The entry's index in the top menu, when it is there and not inside a submenu.
    pub top_index: Option<usize>,
}

/// GRUB: the menu entries of `grub.cfg`, submenus included, in order.
pub fn grub_entries(cfg: &str) -> Vec<GrubEntry> {
    enum Block {
        Submenu(String),
        MenuEntry,
        Other,
    }
    let mut entries = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();
    let mut top_items = 0;
    let mut current: Option<usize> = None;
    for line in cfg.lines() {
        let line = line.trim();
        let opens = line.ends_with('{');
        let kind = line.split_whitespace().next().unwrap_or("");
        if opens && (kind == "menuentry" || kind == "submenu") {
            let title = quoted(line).unwrap_or_default();
            let top = blocks.is_empty();
            let top_index = top.then_some(top_items);
            if top {
                top_items += 1;
            }
            let mut path: Vec<String> = blocks
                .iter()
                .filter_map(|block| match block {
                    Block::Submenu(name) => Some(name.clone()),
                    _ => None,
                })
                .collect();
            path.push(title.clone());
            if kind == "submenu" {
                blocks.push(Block::Submenu(title));
            } else {
                entries.push(GrubEntry {
                    path: path.join(">"),
                    system: None,
                    top_index,
                });
                current = Some(entries.len() - 1);
                blocks.push(Block::MenuEntry);
            }
        } else if opens {
            blocks.push(Block::Other);
        } else if line == "}" {
            if matches!(blocks.pop(), Some(Block::MenuEntry)) {
                current = None;
            }
        } else if let Some(index) = current
            && (kind == "linux" || kind == "module")
            && entries[index].system.is_none()
        {
            entries[index].system = system_of_cmdline(line);
        }
    }
    entries
}

/// GRUB: the entry NixOS's `grub.cfg` starts when no one-time entry is set: `set default=` with a
/// top menu index or a title path. `None` for `saved` or anything this cannot follow.
pub fn grub_default<'a>(cfg: &str, entries: &'a [GrubEntry]) -> Option<&'a GrubEntry> {
    let value = cfg.lines().find_map(|line| {
        let value = line.trim().strip_prefix("set default=")?;
        (!value.contains('$')).then(|| value.trim_matches(['"', '\'']).to_string())
    })?;
    match value.parse::<usize>() {
        Ok(index) => entries.iter().find(|entry| entry.top_index == Some(index)),
        Err(_) => entries.iter().find(|entry| entry.path == value),
    }
}

/// The text between the first pair of matching quotes (`"..."` or `'...'`).
fn quoted(line: &str) -> Option<String> {
    let start = line.find(['"', '\''])?;
    let delimiter = line[start..].chars().next()?;
    let rest = &line[start + delimiter.len_utf8()..];
    let end = rest.find(delimiter)?;
    Some(rest[..end].to_string())
}

/// A value of GRUB's environment block (`grubenv`), which `grub-editenv list` also prints.
pub fn grubenv_value(env: &str, key: &str) -> Option<String> {
    env.lines()
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .filter(|value| !value.is_empty())
        .map(String::from)
}

/// One mount from `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub mount_point: String,
    pub fstype: String,
    pub source: String,
}

/// The mount that holds `path`: the deepest mount point above it, the last one mounted there.
pub fn mount_of(mountinfo: &str, path: &str) -> Option<Mount> {
    let under = |mount_point: &str| {
        mount_point == "/"
            || path == mount_point
            || path
                .strip_prefix(mount_point)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    mountinfo
        .lines()
        .filter_map(|line| {
            let (mount, filesystem) = line.split_once(" - ")?;
            let mount_point = unescape(mount.split_whitespace().nth(4)?);
            let mut filesystem = filesystem.split_whitespace();
            Some(Mount {
                mount_point,
                fstype: filesystem.next()?.to_string(),
                source: unescape(filesystem.next()?),
            })
        })
        .filter(|mount| under(&mount.mount_point))
        .fold(None, |best: Option<Mount>, mount| match best {
            Some(best) if best.mount_point.len() > mount.mount_point.len() => Some(best),
            _ => Some(mount),
        })
}

/// mountinfo escapes space, tab, newline and backslash as octal.
fn unescape(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let digits: String = (0..3).filter_map(|_| chars.next()).collect();
            match u8::from_str_radix(&digits, 8) {
                Ok(byte) => out.push(char::from(byte)),
                Err(_) => {
                    out.push('\\');
                    out.push_str(&digits);
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests;
