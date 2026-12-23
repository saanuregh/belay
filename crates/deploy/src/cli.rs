//! Hand-written argument parsing. Global options go anywhere before `--`; every mistake is a
//! usage error (exit 2) with typo suggestions.

use std::collections::BTreeMap;

use crate::completions::Shell;
use crate::error::{Error, Result};
use crate::help::COMMANDS;
use crate::inventory::{BuildOn, RestartWhen, Selection, Selector, Source};
use crate::ui::{self, ColorMode};

const KNOWN_OPTIONS: [&str; 22] = [
    "--flake",
    "--file",
    "--attr",
    "--json",
    "--non-interactive",
    "--color",
    "--verbose",
    "--version",
    "--help",
    "--all",
    "--keep-going",
    "--sudo",
    "--ask",
    "--watch",
    "--restart",
    "--parallel",
    "--build-on",
    "--address",
    "--goal",
    "--host",
    "--to",
    "-v",
];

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
pub enum Command {
    /// Global help (`None`) or dedicated help for one subcommand (`Some`).
    Help(Option<String>),
    Version,
    Plan(Selection),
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
    /// `completions bash|zsh|fish`.
    Completions(Shell),
    Restart(Selection),
    /// `switch` of this machine.
    Switch(SwitchOptions),
    /// `build` without a selector, or with this machine's name: this machine's system.
    BuildHere(LocalBuild),
    /// `rollback` without a host, or with this machine's name.
    RollbackHere {
        /// The generation to go to, instead of the previous system.
        to: Option<u64>,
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
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployGoal {
    Switch,
    Boot,
}

/// Parses the arguments after the program name. `here` is this machine's name when it is on belay.
pub fn parse(args: &[String], here: Option<&str>) -> Result<Cli> {
    let mut global = Global::default();
    let (mut flake, mut file, mut attr) = (None, None, None);
    let mut help = false;
    let mut version = false;
    let mut words: Vec<String> = Vec::new();
    let mut options: Vec<(String, Option<String>)> = Vec::new();
    let mut after_separator: Option<Vec<String>> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if arg == "--" {
            after_separator = Some(args[index..].to_vec());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            words.push(arg.clone());
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if arg.starts_with("--") => (flag, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = || -> Result<String> {
            if let Some(value) = &inline {
                return Ok(value.clone());
            }
            let value = args
                .get(index)
                .ok_or_else(|| Error::usage(format!("`{flag}` needs a value")))?;
            index += 1;
            Ok(value.clone())
        };
        match flag {
            "-h" | "--help" => help = true,
            "-V" | "--version" => version = true,
            "--flake" => flake = Some(value()?),
            "--file" => file = Some(value()?),
            "--attr" => attr = Some(value()?),
            "--color" => {
                let raw = value()?;
                global.color = ColorMode::parse(&raw).ok_or_else(|| {
                    Error::usage(format!(
                        "`--color` takes `auto`, `always`, or `never`, not `{raw}`"
                    ))
                })?;
            }
            "--json" => global.json = true,
            "--non-interactive" => global.non_interactive = true,
            "-v" | "--verbose" => global.verbose = global.verbose.saturating_add(1),
            "-w" | "--watch" => options.push(("--watch".to_string(), None)),
            "--all" | "--keep-going" | "--sudo" | "--ask" => {
                options.push((flag.to_string(), None));
            }
            "--restart" | "--parallel" | "--build-on" | "--address" | "--goal" | "--host"
            | "--to" => {
                let value = value()?;
                options.push((flag.to_string(), Some(value)));
            }
            _ => {
                let mut error = Error::usage(format!("unknown option `{arg}`"));
                if let Some(close) = ui::suggest(flag, &KNOWN_OPTIONS) {
                    error = error.with_hint(format!("did you mean `{close}`?"));
                }
                return Err(error);
            }
        }
        if inline.is_some()
            && matches!(
                flag,
                "--help"
                    | "--version"
                    | "--verbose"
                    | "--watch"
                    | "--json"
                    | "--non-interactive"
                    | "--all"
                    | "--keep-going"
                    | "--sudo"
                    | "--ask"
            )
        {
            return Err(Error::usage(format!("`{flag}` takes no value")));
        }
    }
    if help {
        let topic = words
            .first()
            .filter(|word| COMMANDS.contains(&word.as_str()))
            .cloned();
        return Ok(Cli {
            source_given: false,
            global,
            command: Command::Help(topic),
        });
    }
    if version {
        return Ok(Cli {
            source_given: false,
            global,
            command: Command::Version,
        });
    }
    let source_given = flake.is_some() || file.is_some();
    global.source = match (flake, file, attr) {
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
    if words.is_empty() {
        return Err(Error::usage(
            "no command given; see the usage with `belay --help`",
        ));
    }
    let name = words.remove(0);
    if name == "help" {
        if !options.is_empty() || after_separator.is_some() || words.len() > 1 {
            return Err(Error::usage("`belay help` takes at most one command name"));
        }
        if let Some(topic) = words.first()
            && !COMMANDS.contains(&topic.as_str())
        {
            let mut error = Error::usage(format!("unknown command `{topic}`"));
            if let Some(close) = ui::suggest(topic, &COMMANDS) {
                error = error.with_hint(format!("did you mean `{close}`?"));
            }
            return Err(error);
        }
        return Ok(Cli {
            source_given: false,
            global,
            command: Command::Help(words.into_iter().next()),
        });
    }
    if name == "completions" {
        if !options.is_empty() || after_separator.is_some() {
            return Err(Error::usage(
                "`belay completions` takes only bash, zsh, or fish",
            ));
        }
        let [shell_name] = <[String; 1]>::try_from(words)
            .map_err(|_| Error::usage("`belay completions` needs one shell: bash, zsh, or fish"))?;
        let shell = Shell::parse(&shell_name).ok_or_else(|| {
            let mut error = Error::usage(format!(
                "`belay completions` does not know `{shell_name}` (use bash, zsh, or fish)"
            ));
            if let Some(close) = ui::suggest(&shell_name, &["bash", "zsh", "fish"]) {
                error = error.with_hint(format!("did you mean `{close}`?"));
            }
            error
        })?;
        return Ok(Cli {
            source_given: false,
            global,
            command: Command::Completions(shell),
        });
    }
    if name == "generations" {
        if !options.is_empty() || !words.is_empty() || after_separator.is_some() {
            return Err(Error::usage("`belay generations` takes no arguments"));
        }
        return Ok(Cli {
            source_given: false,
            global,
            command: Command::Generations,
        });
    }
    if name == "switch" && !words.is_empty() {
        return Err(Error::usage(format!(
            "`belay switch` switches the machine you are on; deploy another host with `belay \
             deploy {0}`, or use the configuration of that name here with `--host {0}`",
            words[0]
        )));
    }
    let all = options.iter().any(|(flag, _)| flag == "--all");
    // `--json` output is only made for other hosts, so there the name goes the long way.
    if matches!(name.as_str(), "build" | "rollback" | "check")
        && matches!(words.as_slice(), [only] if Some(only.as_str()) == here)
        && !all
        && !global.json
    {
        words.clear();
    }
    let for_this_machine = match name.as_str() {
        "switch" => true,
        "build" | "rollback" | "check" => words.is_empty() && !all,
        _ => false,
    };
    let allowed: &[&str] = match name.as_str() {
        "switch" => &["--goal", "--ask", "--host"],
        "build" if for_this_machine => &["--host"],
        "rollback" if for_this_machine => &["--to"],
        "check" if for_this_machine => &[],
        "plan" | "build" | "check" => &["--all"],
        "deploy" => &[
            "--all",
            "--ask",
            "--restart",
            "--parallel",
            "--keep-going",
            "--build-on",
            "--address",
            "--goal",
        ],
        "status" => &["--watch"],
        "confirm" => &["--address"],
        "exec" => &["--sudo"],
        "restart" | "rollback" => &[],
        _ => {
            let mut error = Error::usage(format!("unknown command `{name}`"));
            if let Some(close) = ui::suggest(&name, &COMMANDS) {
                error = error.with_hint(format!("did you mean `belay {close}`?"));
            }
            return Err(error);
        }
    };
    if let Some((flag, _)) = options
        .iter()
        .find(|(flag, _)| !allowed.contains(&flag.as_str()))
    {
        return Err(Error::usage(format!("`belay {name}` takes no `{flag}`")));
    }
    let takes_words =
        name == "exec" || (for_this_machine && matches!(name.as_str(), "switch" | "build"));
    if !takes_words && after_separator.is_some() {
        return Err(Error::usage(format!(
            "`belay {name}` takes nothing after `--`"
        )));
    }
    if for_this_machine {
        if global.json && name != "check" {
            return Err(Error::usage(format!(
                "`belay {name}` of this machine takes no `--json`"
            )));
        }
        return Ok(Cli {
            source_given,
            global,
            command: command_here(&name, &options, after_separator.unwrap_or_default())?,
        });
    }
    let has = |wanted: &str| options.iter().any(|(flag, _)| flag == wanted);
    let selection = Selection {
        selectors: words.iter().map(|word| Selector::parse(word)).collect(),
        all: has("--all"),
    };
    if selection.all && !selection.selectors.is_empty() {
        return Err(Error::usage("`--all` excludes naming hosts"));
    }
    let command = match name.as_str() {
        "plan" => Command::Plan(selection),
        "build" => Command::Build(selection),
        "check" => Command::Check(selection),
        "status" => {
            let watch = has("--watch");
            if watch && global.json {
                return Err(Error::usage("`--watch` and `--json` exclude each other"));
            }
            Command::Status { selection, watch }
        }
        "restart" => Command::Restart(selection),
        "deploy" => {
            let deploy = deploy_options(&options)?;
            if deploy.ask && global.json {
                return Err(Error::usage("`--ask` and `--json` exclude each other"));
            }
            Command::Deploy(selection, deploy)
        }
        "confirm" => {
            let address = options.into_iter().find_map(|(_, value)| value);
            if let Some(address) = &address {
                crate::ssh::validate_address(address)?;
            }
            Command::Confirm {
                host: one_host(&name, words)?,
                address,
            }
        }
        "rollback" => Command::Rollback {
            host: one_host(&name, words)?,
        },
        _ => {
            if global.json {
                return Err(Error::usage("`belay exec` takes no `--json`"));
            }
            let argv = after_separator.unwrap_or_default();
            if argv.is_empty() {
                return Err(Error::usage("`belay exec` needs a command after `--`"));
            }
            Command::Exec {
                selection,
                sudo: has("--sudo"),
                argv,
            }
        }
    };
    Ok(Cli {
        source_given,
        global,
        command,
    })
}

/// A command for the machine belay runs on.
fn command_here(
    name: &str,
    options: &[(String, Option<String>)],
    nix_args: Vec<String>,
) -> Result<Command> {
    let value = |wanted: &str| {
        let found = options.iter().rev().find(|(flag, _)| flag == wanted);
        found.and_then(|(_, value)| value.clone())
    };
    let build = LocalBuild {
        host: value("--host"),
        nix_args,
    };
    Ok(match name {
        "switch" => Command::Switch(SwitchOptions {
            build,
            goal: value("--goal").map_or(Ok(DeployGoal::Switch), |goal| deploy_goal(&goal))?,
            ask: options.iter().any(|(flag, _)| flag == "--ask"),
        }),
        "build" => Command::BuildHere(build),
        "check" => Command::CheckHere,
        _ => Command::RollbackHere {
            to: value("--to")
                .map(|text| {
                    text.parse().map_err(|_| {
                        Error::usage(format!("`--to` takes a generation number, not `{text}`"))
                    })
                })
                .transpose()?,
        },
    })
}

fn deploy_goal(text: &str) -> Result<DeployGoal> {
    match text {
        "switch" => Ok(DeployGoal::Switch),
        "boot" => Ok(DeployGoal::Boot),
        _ => Err(Error::usage(format!("`--goal` does not take `{text}`"))),
    }
}

fn one_host(command: &str, words: Vec<String>) -> Result<String> {
    match <[String; 1]>::try_from(words) {
        Ok([host]) if matches!(Selector::parse(&host), Selector::Name(_)) => Ok(host),
        _ => Err(Error::usage(format!(
            "`belay {command}` takes exactly one host name"
        ))),
    }
}

fn deploy_options(options: &[(String, Option<String>)]) -> Result<DeployOptions> {
    let mut deploy = DeployOptions::default();
    for (flag, value) in options {
        let value = value.as_deref().unwrap_or_default();
        let invalid = || Error::usage(format!("`{flag}` does not take `{value}`"));
        match flag.as_str() {
            "--keep-going" => deploy.keep_going = true,
            "--ask" => deploy.ask = true,
            "--restart" => {
                deploy.restart = Some(match value {
                    "ask" => RestartWhen::Ask,
                    "auto" => RestartWhen::Auto,
                    "never" => RestartWhen::Never,
                    _ => return Err(invalid()),
                });
            }
            "--build-on" => {
                deploy.build_on = Some(match value {
                    "auto" => BuildOn::Auto,
                    "local" => BuildOn::Local,
                    "target" => BuildOn::Target,
                    _ => return Err(invalid()),
                });
            }
            "--goal" => deploy.goal = deploy_goal(value)?,
            "--parallel" => {
                deploy.parallel = value
                    .parse()
                    .ok()
                    .filter(|count| *count > 0)
                    .ok_or_else(invalid)?;
            }
            "--address" => {
                let (host, address) = value
                    .split_once('=')
                    .filter(|(host, address)| !host.is_empty() && !address.is_empty())
                    .ok_or_else(|| {
                        Error::usage(format!("`--address` takes HOST=ADDR, not `{value}`"))
                    })?;
                crate::ssh::validate_address(address)?;
                if deploy
                    .addresses
                    .insert(host.to_string(), address.to_string())
                    .is_some()
                {
                    return Err(Error::usage(format!("`--address` names `{host}` twice")));
                }
            }
            _ => {}
        }
    }
    Ok(deploy)
}

#[cfg(test)]
mod tests;
