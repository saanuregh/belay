//! `usage-rs` declarative CLI grammar for `belay`: single source of truth for parsing,
//! short/long help, dynamic shell completions (`__complete_word__`), and KDL spec (`__usage_spec__`).

use std::ffi::OsStr;

use usage_rs::completion::Completion;
use usage_rs::{Args, Cli as UsageCli, Command as UsageCommand, Subcommands, ValueEnum};

use super::DeployGoal;
use crate::error::Error;
use crate::inventory::{BuildOn, RestartWhen};
use crate::ui::{self, ColorMode};

/// Collects every subcommand name (plus built-in `help`) from `RawCli`'s declarative grammar.
fn command_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = RawCli::command()
        .subcommands
        .iter()
        .map(|sub| sub.name)
        .collect();
    if !names.contains(&"help") {
        names.push("help");
    }
    names
}

/// The first of belay's own words in `args` that is a command.
pub(super) fn subcommand(args: &[String]) -> Option<&'static str> {
    let commands = RawCli::command().subcommands;
    args.iter().take_while(|arg| *arg != "--").find_map(|arg| {
        let known =
            |sub: &&&UsageCommand<'static>| sub.name == arg || sub.aliases.contains(&arg.as_str());
        commands.iter().find(known).map(|sub| sub.name)
    })
}

/// Every `--flag` of `belay` itself and of those of its subcommands that `wanted` names.
fn long_options(wanted: impl Fn(&str) -> bool) -> Vec<String> {
    let root = RawCli::command();
    let wanted = root.subcommands.iter().filter(|sub| wanted(sub.name));
    let flags = std::iter::once(&root)
        .chain(wanted)
        .flat_map(|command| command.flags)
        .flat_map(|flag| flag.longs)
        .map(|long| format!("--{long}"));
    let builtin = ["--help", "--version"].map(String::from);
    flags.chain(builtin).collect()
}

/// Whether `--flag` is a declared boolean/count/action flag that takes no `=VALUE` argument.
pub(super) fn is_valueless_long_flag(flag_with_dashes: &str) -> bool {
    let Some(name) = flag_with_dashes.strip_prefix("--") else {
        return false;
    };
    if matches!(name, "help" | "version") {
        return true;
    }
    fn visit(cmd: &UsageCommand<'static>, name: &str) -> bool {
        if cmd
            .flags
            .iter()
            .any(|flag| !flag.takes_value && flag.longs.contains(&name))
        {
            return true;
        }
        cmd.subcommands.iter().any(|sub| visit(sub, name))
    }
    visit(RawCli::command(), name)
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum RawColor {
    Auto,
    Always,
    Never,
}

impl From<RawColor> for ColorMode {
    fn from(value: RawColor) -> Self {
        match value {
            RawColor::Auto => ColorMode::Auto,
            RawColor::Always => ColorMode::Always,
            RawColor::Never => ColorMode::Never,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum RawGoal {
    Switch,
    Boot,
}

impl From<RawGoal> for DeployGoal {
    fn from(value: RawGoal) -> Self {
        match value {
            RawGoal::Switch => DeployGoal::Switch,
            RawGoal::Boot => DeployGoal::Boot,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum RawRestart {
    Ask,
    Auto,
    Never,
}

impl From<RawRestart> for RestartWhen {
    fn from(value: RawRestart) -> Self {
        match value {
            RawRestart::Ask => RestartWhen::Ask,
            RawRestart::Auto => RestartWhen::Auto,
            RawRestart::Never => RestartWhen::Never,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum RawBuildOn {
    Auto,
    Local,
    Target,
}

impl From<RawBuildOn> for BuildOn {
    fn from(value: RawBuildOn) -> Self {
        match value {
            RawBuildOn::Auto => BuildOn::Auto,
            RawBuildOn::Local => BuildOn::Local,
            RawBuildOn::Target => BuildOn::Target,
        }
    }
}

/// Safety-first deploys for NixOS hosts you can't afford to lose.
#[derive(Debug, UsageCli)]
#[usage(
    bin = "belay",
    name = "belay",
    version = env!("CARGO_PKG_VERSION"),
    license = "GPL-3.0-only",
    repository = "https://github.com/saanuregh/belay",
    unknown_flags = "error",
    completion,
    subcommand_help_heading = "Other",
    after_help = "SEL is a host name, a glob (`*`, `?`), or `@tag`. Without --flake, belay uses BELAY_FLAKE, else the flake in this folder or above.",
    example("belay switch --ask", header = "Try a new system on this machine, after a look at what changes"),
    example("belay plan --all --diff", header = "What a deploy would do"),
    example("belay deploy @web --parallel 2", header = "Deploy the hosts tagged web, two at a time"),
    example("belay status -w", header = "Watch every machine")
)]
pub(super) struct RawCli {
    /// Flake reference (overrides BELAY_FLAKE and current folder)
    #[usage(long, global, value_name = "REF")]
    pub(super) flake: Option<String>,

    /// Nix file instead of a flake (used with --attr)
    #[usage(long, global, value_name = "PATH", value_hint = usage_rs::ValueHint::FilePath)]
    pub(super) file: Option<String>,

    /// Attribute set in --file
    #[usage(long, global, value_name = "ATTR")]
    pub(super) attr: Option<String>,

    /// Print machine-readable NDJSON instead of tables
    #[usage(long, global)]
    pub(super) json: bool,

    /// Never prompt; refuse anything that needs a terminal
    #[usage(long, global)]
    pub(super) non_interactive: bool,

    /// Control ANSI colors (respects NO_COLOR)
    #[usage(long, global, value_enum, value_name = "WHEN")]
    pub(super) color: Option<RawColor>,

    /// Show more detail (e.g. in status)
    #[usage(short = 'v', long, global, count)]
    pub(super) verbose: u8,

    #[usage(subcommand)]
    pub(super) command: Option<RawCommand>,
}

#[derive(Debug, Subcommands)]
pub(super) enum RawCommand {
    /// Build, diff packages, and switch this machine in a trial
    #[usage(
        help_heading = "This machine",
        display_order = 1,
        example("belay switch --ask", header = "See what changes, then decide"),
        example(
            "belay switch --goal boot",
            header = "Use the new system only from the next boot on"
        )
    )]
    Switch(RawSwitch),
    /// Build this machine's system, or build and copy closures to other hosts
    #[usage(
        help_heading = "This machine, or the hosts you name",
        display_order = 5,
        example(
            "belay build",
            header = "Build this machine's system and show what changes"
        ),
        example(
            "belay build @web",
            header = "Build and copy ahead of a deploy; nothing switches"
        )
    )]
    Build(RawBuild),
    /// Undo a running trial, go back a generation here, or roll back a host
    #[usage(
        help_heading = "This machine, or the hosts you name",
        display_order = 7,
        example(
            "belay rollback",
            header = "Undo the switch that runs here, or go back a generation"
        ),
        example("belay rollback --pick", header = "Choose the generation"),
        example("belay rollback web-1", header = "Undo the trial that runs on a host")
    )]
    Rollback(RawRollback),
    /// List this machine's NixOS system generations
    #[usage(help_heading = "This machine", display_order = 2)]
    Generations(RawEmpty),
    /// Show what runs and boots next, and what needs attention
    #[usage(
        help_heading = "This machine, or the hosts you name",
        display_order = 3,
        example("belay status", header = "Every machine"),
        example(
            "belay status web-1 -v",
            header = "One host, with its last switch and checks"
        )
    )]
    Status(RawStatus),
    /// Run declared health checks on this machine or remote hosts
    #[usage(
        help_heading = "This machine, or the hosts you name",
        display_order = 6,
        example("belay check @web", header = "Run the checks of the hosts tagged web")
    )]
    Check(RawSelectAll),
    /// Say whether each machine is ready for a deploy, and how to fix what is not
    #[usage(
        help_heading = "This machine, or the hosts you name",
        display_order = 4,
        example("belay doctor", header = "Every machine"),
        example("belay doctor web-1 -v", header = "Every check of one host")
    )]
    Doctor(RawDoctor),
    /// Preview waves, changes, build side, and boot protection
    #[usage(
        help_heading = "The fleet",
        display_order = 8,
        example("belay plan --all", header = "What a deploy would change"),
        example("belay plan web-1 --diff", header = "With the packages that change")
    )]
    Plan(RawPlan),
    /// Build, copy, try, confirm or roll back wave by wave
    #[usage(
        help_heading = "The fleet",
        display_order = 9,
        example("belay deploy --all --ask", header = "Show the plan and ask first"),
        example(
            "belay deploy @web --parallel 2",
            header = "Two hosts of a wave at a time"
        ),
        example(
            "belay deploy web-1 --goal boot",
            header = "Use the new system only from the next boot on"
        )
    )]
    Deploy(RawDeploy),
    /// Perform a protected restart on selected hosts
    #[usage(
        help_heading = "The fleet",
        display_order = 10,
        example(
            "belay restart web-1",
            header = "Restart one host and wait until it is back"
        ),
        example(
            "belay restart --all",
            header = "Every host that needs it, one after another"
        )
    )]
    Restart(RawRestartCmd),
    /// Confirm a trial awaiting confirmation over a fresh login
    #[usage(
        help_heading = "The fleet",
        display_order = 11,
        example("belay confirm web-1", header = "Keep the system that is on trial")
    )]
    Confirm(RawConfirm),
    /// Run a command on hosts (uses BELAY_SESSION inside hooks)
    #[usage(
        help_heading = "The fleet",
        display_order = 12,
        example("belay exec web-1 -- uptime"),
        example(
            "belay exec @web --sudo -- systemctl restart nginx",
            header = "As root"
        )
    )]
    Exec(RawExec),
    /// Print or install dynamic shell completions
    #[usage(
        help_heading = "Other",
        display_order = 13,
        visible_alias = "completion"
    )]
    Completions(Completion),
}

#[derive(Debug, Args)]
pub(super) struct RawEmpty {}

#[derive(Debug, Args)]
pub(super) struct RawSwitch {
    /// Activate now (default) or only from the next boot
    #[usage(long, value_enum, value_name = "GOAL")]
    pub(super) goal: Option<RawGoal>,
    /// Ask for confirmation after showing the package diff
    #[usage(long)]
    pub(super) ask: bool,
    /// Configuration name (default: this machine's hostname)
    #[usage(long, value_name = "NAME")]
    pub(super) host: Option<String>,
    /// Unexpected positional words (used to show a helpful redirect)
    #[usage(arg, hide = true)]
    pub(super) unexpected: Vec<String>,
    /// Extra options forwarded to `nix build` after `--`
    #[usage(arg, double_dash = "required", value_name = "NIX-OPT")]
    pub(super) nix_args: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawBuild {
    /// Configuration name for this machine
    #[usage(long, value_name = "NAME")]
    pub(super) host: Option<String>,
    /// Build and copy every deployable host
    #[usage(long)]
    pub(super) all: bool,
    /// Host selectors (omit or name this machine for a local build)
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
    /// Extra options forwarded to `nix build` after `--` (local build only)
    #[usage(arg, double_dash = "required", value_name = "NIX-OPT")]
    pub(super) nix_args: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawRollback {
    /// Go straight to this generation on this machine without asking
    #[usage(long, value_name = "GEN", complete = super::complete::complete_generations)]
    pub(super) to: Option<String>,
    /// Choose a generation on this machine interactively
    #[usage(short = 'p', long, conflicts = "--to")]
    pub(super) pick: bool,
    /// Optional host name (omit or name this machine for a local rollback)
    #[usage(arg, value_name = "HOST", complete = super::complete::complete_hosts)]
    pub(super) selectors: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawStatus {
    /// Refresh the status table every 3 seconds until Ctrl-C
    #[usage(short = 'w', long)]
    pub(super) watch: bool,
    /// Host selectors (omit to show every machine)
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawDoctor {
    /// Host selectors (omit to check every machine)
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawPlan {
    /// Select every deployable host
    #[usage(long)]
    pub(super) all: bool,
    /// Show per-host package diffs for closures already in the local Nix store
    #[usage(long)]
    pub(super) diff: bool,
    /// Host names, globs (`web-*`), or `@tags`
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawSelectAll {
    /// Select every deployable host
    #[usage(long)]
    pub(super) all: bool,
    /// Host names, globs (`web-*`), or `@tags`
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawRestartCmd {
    /// Select every deployable host
    #[usage(long)]
    pub(super) all: bool,
    /// Choose target hosts interactively with a fuzzy multi-select picker
    #[usage(short = 'p', long, conflicts = "--all")]
    pub(super) pick: bool,
    /// Go on to the next host even if one cannot be reached or does not come back
    #[usage(long)]
    pub(super) keep_going: bool,
    /// Host names, globs (`web-*`), or `@tags`
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawDeploy {
    /// Deploy every host with belay.enable and belay.deploy.enable
    #[usage(long)]
    pub(super) all: bool,
    /// Choose target hosts interactively with a fuzzy multi-select picker
    #[usage(short = 'p', long, conflicts = "--all")]
    pub(super) pick: bool,
    /// Preview the rollout plan and ask before building or activating
    #[usage(long)]
    pub(super) ask: bool,
    /// Override every host's belay.deploy.restart.when
    #[usage(long, value_enum, value_name = "WHEN")]
    pub(super) restart: Option<RawRestart>,
    /// Drive up to N hosts per wave at once (default: 1)
    #[usage(long, value_name = "N")]
    pub(super) parallel: Option<String>,
    /// Continue to later waves even if an earlier wave fails
    #[usage(long)]
    pub(super) keep_going: bool,
    /// Override where systems are built
    #[usage(long, value_enum, value_name = "WHERE")]
    pub(super) build_on: Option<RawBuildOn>,
    /// Use ADDR for HOST instead of its configured addresses (repeatable)
    #[usage(long, value_name = "HOST=ADDR")]
    pub(super) address: Vec<String>,
    /// Activate now (default) or stage/keep for the next boot only
    #[usage(long, value_enum, value_name = "GOAL")]
    pub(super) goal: Option<RawGoal>,
    /// Host names, globs (`web-*`), or `@tags`
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawConfirm {
    /// Connect to HOST at ADDR instead of its configured list
    #[usage(long, value_name = "ADDR")]
    pub(super) address: Option<String>,
    /// Host whose trial awaits confirmation
    #[usage(arg, value_name = "HOST", complete = super::complete::complete_hosts)]
    pub(super) hosts: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct RawExec {
    /// Run CMD as root via sudo
    #[usage(long)]
    pub(super) sudo: bool,
    /// Host names, globs (`web-*`), or `@tags`
    #[usage(arg, value_name = "SEL", complete = super::complete::complete_selectors)]
    pub(super) selectors: Vec<String>,
    /// Command and arguments to execute after `--`
    #[usage(arg, double_dash = "required", value_name = "CMD")]
    pub(super) argv: Vec<String>,
}

/// Scans `args` for `--color <mode>` / `--color=<mode>` when an early `Error::Help` short-circuits
/// full parsing.
pub(super) fn extract_color(args: &[String]) -> ColorMode {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if let Some(val) = arg.strip_prefix("--color=")
            && let Some(mode) = ColorMode::parse(val)
        {
            return mode;
        }
        if arg == "--color"
            && let Some(val) = iter.next()
            && let Some(mode) = ColorMode::parse(val)
        {
            return mode;
        }
    }
    ColorMode::Auto
}

/// Converts a `usage-rs` parse error into `belay`'s structured `Error` with exit code 2,
/// the argument at fault, and typo suggestions.
pub(super) fn translate_error(
    args: &[String],
    argv: &[&OsStr],
    err: &usage_rs::Error<'_, '_>,
) -> Error {
    match err {
        usage_rs::Error::UnknownFlag { token } => {
            let raw = String::from_utf8_lossy(token);
            let flag = raw.split_once('=').map_or(raw.as_ref(), |(f, _)| f);
            let command = subcommand(args);
            if let Some(command) = command
                && long_options(|_| true).iter().any(|known| known == flag)
            {
                let error = Error::usage(format!("`belay {command}` takes no `{flag}`"));
                return mark_argument(error, args, &raw);
            }
            let mut error = Error::usage(format!("unknown option `{raw}`"));
            let options = long_options(|name| command.is_none_or(|command| command == name));
            let refs: Vec<&str> = options.iter().map(String::as_str).collect();
            if let Some(close) = ui::suggest(flag, &refs) {
                error = error.with_hint(format!("did you mean `{close}`?"));
            }
            mark_argument(error, args, &raw)
        }
        usage_rs::Error::UnexpectedArg { token } => {
            let word = String::from_utf8_lossy(token);
            if subcommand(args).is_none() && !args.iter().any(|arg| arg == "help") {
                let mut error = Error::usage(format!("unknown command `{word}`"));
                let commands = command_names();
                if let Some(close) = ui::suggest(&word, &commands) {
                    error = error.with_hint(format!("did you mean `belay {close}`?"));
                }
                return mark_argument(error, args, &word);
            }
            mark_argument(diagnostic_error(argv, err), args, &word)
        }
        usage_rs::Error::InvalidValue(invalid) => {
            mark_argument(diagnostic_error(argv, err), args, &invalid.value)
        }
        _ => diagnostic_error(argv, err),
    }
}

/// Marks the argument `needle`, or the option with that value, in the command line.
fn mark_argument(error: Error, args: &[String], needle: &str) -> Error {
    if needle.is_empty() {
        return error;
    }
    let cmdline = format!("belay {}", args.join(" "));
    let mut offset = "belay ".len();
    for arg in args {
        if arg == needle {
            return error.with_argument(cmdline, offset, arg.len());
        }
        if let Some((_, val)) = arg.split_once('=')
            && val == needle
        {
            let val_offset = offset + arg.len() - val.len();
            return error.with_argument(cmdline, val_offset, val.len());
        }
        offset += arg.len() + 1;
    }
    error
}

fn diagnostic_error(argv: &[&OsStr], err: &usage_rs::Error<'_, '_>) -> Error {
    let report = usage_rs::diagnostic::report(RawCli::spec(), argv, err);
    let first_line = report
        .rendered
        .lines()
        .next()
        .unwrap_or("invalid arguments")
        .trim();
    let message = first_line
        .strip_prefix("error:")
        .map_or(first_line, str::trim);
    let mut error = Error::usage(message);
    for line in report.rendered.lines().skip(1) {
        let trimmed = line.trim();
        if let Some(tip) = trimmed.strip_prefix("tip:") {
            error = error.with_hint(tip.trim());
            break;
        }
    }
    error
}
