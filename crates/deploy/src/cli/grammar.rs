//! `usage-rs` declarative CLI grammar for `belay`: single source of truth for parsing,
//! short/long help, dynamic shell completions (`__complete_word__`), and KDL spec (`__usage_spec__`).

use std::collections::BTreeSet;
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

/// Whether `word` matches any declared subcommand or alias in `RawCli`'s grammar.
fn is_known_subcommand(word: &str) -> bool {
    if word == "help" {
        return true;
    }
    RawCli::command()
        .subcommands
        .iter()
        .any(|sub| sub.name == word || sub.aliases.contains(&word))
}

/// Collects every declared `--flag` across the root and all subcommands from `RawCli`'s grammar.
fn known_long_options() -> Vec<String> {
    let mut seen = BTreeSet::new();
    fn visit(cmd: &UsageCommand<'static>, out: &mut BTreeSet<String>) {
        for flag in cmd.flags {
            for long in flag.longs {
                out.insert(format!("--{long}"));
            }
        }
        for sub in cmd.subcommands {
            visit(sub, out);
        }
    }
    visit(RawCli::command(), &mut seen);
    for builtin in ["--help", "--version"] {
        seen.insert(builtin.to_string());
    }
    seen.into_iter().collect()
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
    after_help = "Examples:\n  belay switch --ask\n  belay generations\n  belay check\n  belay status -w\n  belay plan --diff --all\n  belay deploy @web --parallel 2 --ask\n  belay deploy --pick\n\nSEL is a host name, a glob (`*`, `?`), or `@tag`. Without --flake, belay uses BELAY_FLAKE, else the flake in this folder or above."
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
    #[usage(long, global, value_enum)]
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
    Switch(RawSwitch),
    /// Build this machine's system, or build and copy closures to other hosts
    Build(RawBuild),
    /// Undo a running trial, go back a generation here, or roll back a host
    Rollback(RawRollback),
    /// List this machine's NixOS system generations
    Generations(RawEmpty),
    /// Show what runs and boots next, and what needs attention
    Status(RawStatus),
    /// Run declared health checks on this machine or remote hosts
    Check(RawSelectAll),
    /// Preview waves, changes, build side, and boot protection
    Plan(RawPlan),
    /// Build, copy, try, confirm or roll back wave by wave
    Deploy(RawDeploy),
    /// Perform a protected restart on selected hosts
    Restart(RawRestartCmd),
    /// Confirm a trial awaiting confirmation over a fresh login
    Confirm(RawConfirm),
    /// Run a command on hosts (uses BELAY_SESSION inside hooks)
    Exec(RawExec),
    /// Print or install dynamic shell completions
    #[usage(visible_alias = "completion")]
    Completions(Completion),
}

#[derive(Debug, Args)]
pub(super) struct RawEmpty {}

#[derive(Debug, Args)]
pub(super) struct RawSwitch {
    /// Activate now (default) or only from the next boot
    #[usage(long, value_enum)]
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
    #[usage(long, value_enum)]
    pub(super) restart: Option<RawRestart>,
    /// Drive up to N hosts per wave at once (default: 1)
    #[usage(long, value_name = "N")]
    pub(super) parallel: Option<String>,
    /// Continue to later waves even if an earlier wave fails
    #[usage(long)]
    pub(super) keep_going: bool,
    /// Override where systems are built
    #[usage(long, value_enum)]
    pub(super) build_on: Option<RawBuildOn>,
    /// Use ADDR for HOST instead of its configured addresses (repeatable)
    #[usage(long, value_name = "HOST=ADDR")]
    pub(super) address: Vec<String>,
    /// Activate now (default) or stage/keep for the next boot only
    #[usage(long, value_enum)]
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
/// `miette` CLI token spans, and typo suggestions.
pub(super) fn translate_error(
    args: &[String],
    argv: &[&OsStr],
    err: &usage_rs::Error<'_, '_>,
) -> Error {
    match err {
        usage_rs::Error::UnknownFlag { token } => {
            let raw = String::from_utf8_lossy(token);
            let flag = raw.split_once('=').map_or(raw.as_ref(), |(f, _)| f);
            let mut error = Error::usage(format!("unknown option `{raw}`"));
            let options = known_long_options();
            let refs: Vec<&str> = options.iter().map(String::as_str).collect();
            if let Some(close) = ui::suggest(flag, &refs) {
                error = error.with_hint(format!("did you mean `{close}`?"));
            }
            attach_cli_span(error, args, &raw, "unknown option")
        }
        usage_rs::Error::UnexpectedArg { token } => {
            let word = String::from_utf8_lossy(token);
            let has_known_sub = args
                .iter()
                .take_while(|a| a.as_str() != "--")
                .any(|a| is_known_subcommand(a));
            if !has_known_sub {
                let mut error = Error::usage(format!("unknown command `{word}`"));
                let commands = command_names();
                if let Some(close) = ui::suggest(&word, &commands) {
                    error = error.with_hint(format!("did you mean `belay {close}`?"));
                }
                return attach_cli_span(error, args, &word, "unknown command");
            }
            attach_cli_span(
                diagnostic_error(argv, err),
                args,
                &word,
                "unexpected argument",
            )
        }
        usage_rs::Error::InvalidValue(invalid) => attach_cli_span(
            diagnostic_error(argv, err),
            args,
            &invalid.value,
            "invalid value",
        ),
        _ => diagnostic_error(argv, err),
    }
}

/// Highlights the offending argument token in `belay <args...>` for `miette`'s graphical output.
fn attach_cli_span(error: Error, args: &[String], needle: &str, label: &str) -> Error {
    if needle.is_empty() {
        return error;
    }
    let cmdline = format!("belay {}", args.join(" "));
    let mut offset = "belay ".len();
    for arg in args {
        if arg == needle {
            return error.with_span(cmdline, offset, arg.len(), label);
        }
        if let Some((_, val)) = arg.split_once('=')
            && val == needle
        {
            let val_offset = offset + arg.len() - val.len();
            return error.with_span(cmdline, val_offset, val.len(), label);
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
