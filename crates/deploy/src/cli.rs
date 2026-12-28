//! Argument parsing and validation backed by `usage-rs` (`cli::grammar`). Every usage mistake
//! exits 2 (`belay_protocol::exit::USAGE`) with typo hints.

pub mod complete;
mod grammar;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};

use usage_rs::completion::Completion;
use usage_rs::help::Style as HelpStyle;

use crate::error::{Error, Result};
use crate::inventory::{BuildOn, RestartWhen, Selection, Selector, Source};
use crate::ui::{ColorMode, Palette};

use grammar::{RawCli, RawCommand, extract_color, is_valueless_long_flag, translate_error};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    /// Whether the command line names the source; otherwise `source::default_source` does.
    pub source_given: bool,
    pub global: Global,
    pub command: Command,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Global {
    pub source: Source,
    /// Print NDJSON instead of tables.
    pub json: bool,
    /// Never prompt; what would need a prompt is refused (exit 3).
    pub non_interactive: bool,
    /// How many times `-v` was given.
    pub verbose: u8,
    /// ANSI color mode (`--color auto|always|never`).
    pub color: ColorMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionsOptions {
    pub shell: String,
    pub install: bool,
    pub force: bool,
}

impl CompletionsOptions {
    pub fn into_usage(self) -> Completion {
        Completion {
            shell: self.shell,
            install: self.install,
            force: self.force,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Global help (`None`) or dedicated help for one subcommand (`Some`).
    Help {
        topic: Option<String>,
        long: bool,
    },
    Version,
    /// Without a selector: every machine.
    Doctor(Selection),
    Plan {
        selection: Selection,
        diff: bool,
    },
    Build(Selection),
    Deploy(Selection, DeployOptions),
    /// Without a selector: every machine.
    Status {
        selection: Selection,
        watch: bool,
    },
    /// `check` for other hosts.
    Check(Selection),
    /// `check` without a selector or with this machine's name.
    CheckHere,
    /// `generations`: list system generations on this machine.
    Generations,
    /// `completions <shell> [--install] [--force]`.
    Completions(CompletionsOptions),
    Restart(Selection, RestartOptions),
    /// `switch` of this machine.
    Switch(SwitchOptions),
    /// `build` without a selector, or with this machine's name: this machine's system.
    BuildHere(LocalBuild),
    /// `rollback` without a host, or with this machine's name.
    RollbackHere {
        /// The generation to go to, instead of the previous system.
        to: Option<u64>,
        /// Choose a generation interactively with a fuzzy picker.
        pick: bool,
    },
    Confirm {
        host: String,
        address: Option<String>,
    },
    Rollback {
        host: String,
    },
    Exec {
        selection: Selection,
        sudo: bool,
        argv: Vec<String>,
    },
}

/// Which of the flake's systems this machine builds, and how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalBuild {
    /// The configuration's name; the machine's host name by default.
    pub host: Option<String>,
    /// Passed to `nix build` unchanged.
    pub nix_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOptions {
    pub build: LocalBuild,
    pub goal: DeployGoal,
    /// Ask after the diff, before anything changes.
    pub ask: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployOptions {
    /// Overrides every host's `belay.deploy.restart.when`.
    pub restart: Option<RestartWhen>,
    pub parallel: u32,
    pub keep_going: bool,
    /// Overrides every host's `belay.deploy.buildOn`.
    pub build_on: Option<BuildOn>,
    /// `--address HOST=ADDR`: the address to use for a host instead of its list.
    pub addresses: BTreeMap<String, String>,
    pub goal: DeployGoal,
    /// Preview the plan and ask for confirmation before building/activating.
    pub ask: bool,
    /// Choose target hosts interactively with a fuzzy multi-select picker.
    pub pick: bool,
}

impl Default for DeployOptions {
    fn default() -> Self {
        DeployOptions {
            restart: None,
            parallel: 1,
            keep_going: false,
            build_on: None,
            addresses: BTreeMap::new(),
            goal: DeployGoal::Switch,
            ask: false,
            pick: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestartOptions {
    /// Go on to the next host after one that needs attention.
    pub keep_going: bool,
    /// Choose the hosts interactively.
    pub pick: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployGoal {
    Switch,
    Boot,
}

/// Answers `usage-rs` hidden protocol endpoints (`__complete_word__` for dynamic tab completion,
/// `__usage_spec__` for portable KDL spec export) before normal parsing.
pub fn handle_protocol_requests(raw_args: &[OsString]) -> Option<String> {
    if let Some(reply) = RawCli::completion_request(raw_args) {
        return Some(reply);
    }
    let refs: Vec<&OsStr> = raw_args.iter().map(OsString::as_os_str).collect();
    RawCli::spec_request(&refs)
}

/// Renders styled or plain help generated directly from `RawCli`'s `usage-rs` spec.
pub fn render_help(topic: Option<&str>, long: bool, palette: Palette) -> String {
    let style = if palette.styled {
        HelpStyle::COLOURED
    } else {
        HelpStyle::PLAIN
    };
    let root = RawCli::command();
    let target = match topic {
        None => root,
        Some(name) => root
            .subcommands
            .iter()
            .copied()
            .find(|sub| sub.name == name || sub.aliases.contains(&name))
            .unwrap_or(root),
    };
    usage_rs::help::render_styled(RawCli::spec(), target, long, style).unwrap_or_default()
}

/// Scans raw OS arguments for `--color <mode>` / `--color=<mode>` so top-level error rendering
/// honors `--color=never` and `--color=always` even when parsing fails.
pub fn extract_color_os(raw_args: &[OsString]) -> ColorMode {
    let lossy: Vec<String> = raw_args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    extract_color(&lossy)
}

/// Whether belay's own arguments ask for `--json`, also when they cannot be parsed.
pub fn asks_for_json(raw_args: &[OsString]) -> bool {
    raw_args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json")
}

/// Parses the arguments after the program name. `here` is this machine's name when it is on belay.
pub fn parse(args: &[String], here: Option<&str>) -> Result<Cli> {
    parse_command(args, here).map_err(|error| {
        let help = match grammar::subcommand(args) {
            Some(command) => format!("belay {command} --help"),
            None => "belay --help".to_string(),
        };
        error.with_see(help)
    })
}

fn parse_command(args: &[String], here: Option<&str>) -> Result<Cli> {
    for arg in args.iter().take_while(|a| a.as_str() != "--") {
        if let Some((flag, _)) = arg.split_once('=')
            && is_valueless_long_flag(flag)
        {
            return Err(Error::usage(format!("`{flag}` takes no value")));
        }
    }
    let argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let has_double_dash = args.iter().any(|arg| arg == "--");
    let raw = match RawCli::parse_from(&argv) {
        Ok(raw) => raw,
        Err(usage_rs::Error::Help { cmd, long }) => {
            return Ok(Cli {
                source_given: false,
                global: Global {
                    color: extract_color(args),
                    ..Global::default()
                },
                command: Command::Help {
                    topic: (cmd.name != "belay").then(|| cmd.name.to_string()),
                    long,
                },
            });
        }
        Err(usage_rs::Error::Version { .. }) => {
            return Ok(Cli {
                source_given: false,
                global: Global::default(),
                command: Command::Version,
            });
        }
        Err(err) => return Err(translate_error(args, &argv, &err)),
    };

    let source_given = raw.flake.is_some() || raw.file.is_some();
    let source = match (raw.flake, raw.file, raw.attr) {
        (None, None, None) => Source::default(),
        (Some(reference), None, None) => Source::Flake(reference),
        (None, Some(path), Some(attr)) => Source::File { path, attr },
        (Some(_), _, _) => {
            return Err(Error::usage(
                "`--flake` and `--file`/`--attr` exclude each other",
            ));
        }
        _ => return Err(Error::usage("`--file` and `--attr` go together")),
    };
    let global = Global {
        source,
        json: raw.json,
        non_interactive: raw.non_interactive,
        verbose: raw.verbose,
        color: raw.color.map_or(ColorMode::Auto, ColorMode::from),
    };
    let Some(sub) = raw.command else {
        return Err(Error::usage("no command given"));
    };

    let command = finalize(sub, &global, here, has_double_dash)?;
    Ok(Cli {
        source_given: source_given
            && !matches!(
                command,
                Command::Help { .. }
                    | Command::Version
                    | Command::Completions(_)
                    | Command::Generations
            ),
        global,
        command,
    })
}

fn finalize(
    sub: RawCommand,
    global: &Global,
    here: Option<&str>,
    has_double_dash: bool,
) -> Result<Command> {
    let forbid_dd = |name: &str| -> Result<()> {
        if has_double_dash {
            return Err(Error::usage(format!(
                "`belay {name}` takes nothing after `--`"
            )));
        }
        Ok(())
    };
    match sub {
        RawCommand::Completions(comp) => {
            forbid_dd("completions")?;
            Ok(Command::Completions(CompletionsOptions {
                shell: comp.shell,
                install: comp.install,
                force: comp.force,
            }))
        }
        RawCommand::Generations(_) => {
            forbid_dd("generations")?;
            Ok(Command::Generations)
        }
        RawCommand::Switch(sw) => {
            if let Some(first) = sw.unexpected.first() {
                return Err(Error::usage(format!(
                    "`belay switch` switches the machine you are on; deploy another host with \
                     `belay deploy {first}`, or use the configuration of that name here with \
                     `--host {first}`"
                )));
            }
            if global.json {
                return Err(Error::usage(
                    "`belay switch` of this machine takes no `--json`",
                ));
            }
            Ok(Command::Switch(SwitchOptions {
                build: LocalBuild {
                    host: sw.host,
                    nix_args: sw.nix_args,
                },
                goal: sw.goal.map_or(DeployGoal::Switch, DeployGoal::from),
                ask: sw.ask,
            }))
        }
        RawCommand::Build(mut b) => {
            if matches!(b.selectors.as_slice(), [only] if Some(only.as_str()) == here)
                && !b.all
                && !global.json
            {
                b.selectors.clear();
            }
            let local = b.selectors.is_empty() && !b.all;
            if local {
                if global.json {
                    return Err(Error::usage(
                        "`belay build` of this machine takes no `--json`",
                    ));
                }
                return Ok(Command::BuildHere(LocalBuild {
                    host: b.host,
                    nix_args: b.nix_args,
                }));
            }
            if b.host.is_some() {
                return Err(Error::usage("`belay build` takes no `--host`"));
            }
            forbid_dd("build")?;
            Ok(Command::Build(make_selection(b.selectors, b.all)?))
        }
        RawCommand::Rollback(mut r) => {
            forbid_dd("rollback")?;
            if matches!(r.selectors.as_slice(), [only] if Some(only.as_str()) == here)
                && !global.json
            {
                r.selectors.clear();
            }
            if r.selectors.is_empty() {
                if global.json {
                    return Err(Error::usage(
                        "`belay rollback` of this machine takes no `--json`",
                    ));
                }
                let to =
                    r.to.map(|text| {
                        text.parse().map_err(|_| {
                            Error::usage(format!("`--to` takes a generation number, not `{text}`"))
                        })
                    })
                    .transpose()?;
                return Ok(Command::RollbackHere { to, pick: r.pick });
            }
            if r.to.is_some() {
                return Err(Error::usage("`belay rollback` takes no `--to`"));
            }
            if r.pick {
                return Err(Error::usage(
                    "`--pick` only applies to rolling back this machine",
                ));
            }
            Ok(Command::Rollback {
                host: one_host("rollback", r.selectors)?,
            })
        }
        RawCommand::Check(mut c) => {
            forbid_dd("check")?;
            if matches!(c.selectors.as_slice(), [only] if Some(only.as_str()) == here)
                && !c.all
                && !global.json
            {
                c.selectors.clear();
            }
            if c.selectors.is_empty() && !c.all {
                return Ok(Command::CheckHere);
            }
            Ok(Command::Check(make_selection(c.selectors, c.all)?))
        }
        RawCommand::Doctor(d) => {
            forbid_dd("doctor")?;
            Ok(Command::Doctor(make_selection(d.selectors, false)?))
        }
        RawCommand::Plan(p) => {
            forbid_dd("plan")?;
            if p.diff && global.json {
                return Err(Error::usage("`--diff` and `--json` exclude each other"));
            }
            Ok(Command::Plan {
                selection: make_selection(p.selectors, p.all)?,
                diff: p.diff,
            })
        }
        RawCommand::Status(s) => {
            forbid_dd("status")?;
            if s.watch && global.json {
                return Err(Error::usage("`--watch` and `--json` exclude each other"));
            }
            Ok(Command::Status {
                selection: make_selection(s.selectors, false)?,
                watch: s.watch,
            })
        }
        RawCommand::Restart(r) => {
            forbid_dd("restart")?;
            if r.pick && (!r.selectors.is_empty() || r.all) {
                return Err(Error::usage("`--pick` excludes `--all` and naming hosts"));
            }
            if r.pick && global.json {
                return Err(Error::usage("`--pick` and `--json` exclude each other"));
            }
            Ok(Command::Restart(
                make_selection(r.selectors, r.all)?,
                RestartOptions {
                    keep_going: r.keep_going,
                    pick: r.pick,
                },
            ))
        }
        RawCommand::Deploy(d) => {
            forbid_dd("deploy")?;
            if d.ask && global.json {
                return Err(Error::usage("`--ask` and `--json` exclude each other"));
            }
            if d.pick && (!d.selectors.is_empty() || d.all) {
                return Err(Error::usage("`--pick` excludes `--all` and naming hosts"));
            }
            if d.pick && global.json {
                return Err(Error::usage("`--pick` and `--json` exclude each other"));
            }
            let selection = make_selection(d.selectors, d.all)?;
            let parallel = match d.parallel {
                None => 1,
                Some(value) => value
                    .parse()
                    .ok()
                    .filter(|count| *count > 0)
                    .ok_or_else(|| Error::usage(format!("`--parallel` does not take `{value}`")))?,
            };
            let mut addresses = BTreeMap::new();
            for entry in d.address {
                let (host, address) = entry
                    .split_once('=')
                    .filter(|(host, address)| !host.is_empty() && !address.is_empty())
                    .ok_or_else(|| {
                        Error::usage(format!("`--address` takes HOST=ADDR, not `{entry}`"))
                    })?;
                crate::ssh::validate_address(address)?;
                if addresses
                    .insert(host.to_string(), address.to_string())
                    .is_some()
                {
                    return Err(Error::usage(format!("`--address` names `{host}` twice")));
                }
            }
            Ok(Command::Deploy(
                selection,
                DeployOptions {
                    restart: d.restart.map(RestartWhen::from),
                    parallel,
                    keep_going: d.keep_going,
                    build_on: d.build_on.map(BuildOn::from),
                    addresses,
                    goal: d.goal.map_or(DeployGoal::Switch, DeployGoal::from),
                    ask: d.ask,
                    pick: d.pick,
                },
            ))
        }
        RawCommand::Confirm(c) => {
            forbid_dd("confirm")?;
            if let Some(address) = &c.address {
                crate::ssh::validate_address(address)?;
            }
            Ok(Command::Confirm {
                host: one_host("confirm", c.hosts)?,
                address: c.address,
            })
        }
        RawCommand::Exec(e) => {
            if global.json {
                return Err(Error::usage("`belay exec` takes no `--json`"));
            }
            if e.argv.is_empty() {
                return Err(Error::usage("`belay exec` needs a command after `--`"));
            }
            Ok(Command::Exec {
                selection: make_selection(e.selectors, false)?,
                sudo: e.sudo,
                argv: e.argv,
            })
        }
    }
}

fn make_selection(words: Vec<String>, all: bool) -> Result<Selection> {
    let selection = Selection {
        selectors: words.iter().map(|word| Selector::parse(word)).collect(),
        all,
    };
    if selection.all && !selection.selectors.is_empty() {
        return Err(Error::usage("`--all` excludes naming hosts"));
    }
    Ok(selection)
}

fn one_host(command: &str, words: Vec<String>) -> Result<String> {
    match <[String; 1]>::try_from(words) {
        Ok([host]) if matches!(Selector::parse(&host), Selector::Name(_)) => Ok(host),
        _ => Err(Error::usage(format!(
            "`belay {command}` takes exactly one host name"
        ))),
    }
}

#[cfg(test)]
mod tests;
