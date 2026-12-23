//! Structured, styled help for `belay` and every subcommand (`belay --help`, `belay <cmd> --help`,
//! `belay help [cmd]`). Plain text when styling is off, semantically highlighted on a TTY.

use crate::ui::Palette;

/// Known subcommand names for help and typo suggestions.
pub const COMMANDS: [&str; 13] = [
    "switch",
    "build",
    "rollback",
    "generations",
    "status",
    "check",
    "plan",
    "deploy",
    "restart",
    "confirm",
    "exec",
    "completions",
    "help",
];

/// Renders global help (`command == None`) or dedicated help for one subcommand.
pub fn render(command: Option<&str>, palette: Palette) -> String {
    match command {
        None => overview(palette),
        Some("switch") => switch_help(palette),
        Some("build") => build_help(palette),
        Some("rollback") => rollback_help(palette),
        Some("generations") => generations_help(palette),
        Some("status") => status_help(palette),
        Some("check") => check_help(palette),
        Some("plan") => plan_help(palette),
        Some("deploy") => deploy_help(palette),
        Some("restart") => restart_help(palette),
        Some("confirm") => confirm_help(palette),
        Some("exec") => exec_help(palette),
        Some("completions") => completions_help(palette),
        Some("help") => help_help(palette),
        Some(_) => overview(palette),
    }
}

fn section(palette: Palette, title: &str) -> String {
    format!("{}\n", palette.bold(title))
}

fn entry(palette: Palette, cmd: &str, desc: &str) -> String {
    let pad = 44usize.saturating_sub(cmd.chars().count()) + 1;
    format!("  {}{}{desc}\n", palette.accent(cmd), " ".repeat(pad))
}

fn opt(palette: Palette, flag: &str, desc: &str) -> String {
    let pad = 32usize.saturating_sub(flag.chars().count()) + 1;
    format!("  {}{}{desc}\n", palette.info(flag), " ".repeat(pad))
}

fn overview(p: Palette) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "{} {} {}\n\n",
        p.bold("belay"),
        p.dim(env!("CARGO_PKG_VERSION")),
        p.dim("— safety-first deploys for NixOS hosts you can't afford to lose")
    ));
    s.push_str(&section(p, "For the machine you are on:"));
    s.push_str(&entry(
        p,
        "belay switch [--goal switch|boot] [--ask]",
        "build, diff packages, try, keep or undo",
    ));
    s.push_str(&entry(
        p,
        "belay build [--host NAME] [-- NIX-OPT…]",
        "build and show package diff, change nothing",
    ));
    s.push_str(&entry(
        p,
        "belay rollback [--to GENERATION]",
        "undo a running switch, or go back one system",
    ));
    s.push_str(&entry(
        p,
        "belay generations",
        "list system generations with versions and markers",
    ));
    s.push_str(&entry(
        p,
        "belay check",
        "run this machine's health checks once",
    ));

    s.push('\n');
    s.push_str(&section(p, "For every machine:"));
    s.push_str(&entry(
        p,
        "belay status [SEL…] [-v] [-w|--watch]",
        "what runs and boots next, and what needs attention",
    ));
    s.push_str(&entry(
        p,
        "belay check [SEL…|--all]",
        "run declared health checks on this machine or remote hosts",
    ));

    s.push('\n');
    s.push_str(&section(p, "For other hosts:"));
    s.push_str(&entry(
        p,
        "belay plan SEL…|--all",
        "preview waves, changes, build side, and boot protection",
    ));
    s.push_str(&entry(
        p,
        "belay build SEL…|--all",
        "build and copy closures to hosts, change nothing",
    ));
    s.push_str(&entry(
        p,
        "belay deploy SEL…|--all [OPTIONS]",
        "build, copy, try, confirm or roll back wave by wave",
    ));
    s.push_str(&entry(
        p,
        "belay restart SEL…",
        "protected restart into a staged or pending system",
    ));
    s.push_str(&entry(
        p,
        "belay confirm HOST [--address ADDR]",
        "confirm a trial awaiting confirmation over a fresh login",
    ));
    s.push_str(&entry(
        p,
        "belay rollback HOST",
        "roll back a running trial on HOST",
    ));
    s.push_str(&entry(
        p,
        "belay exec SEL… [--sudo] -- CMD…",
        "run a command on hosts (uses session inside hooks)",
    ));

    s.push('\n');
    s.push_str(&section(p, "Utilities:"));
    s.push_str(&entry(
        p,
        "belay completions bash|zsh|fish",
        "print shell completion script",
    ));
    s.push_str(&entry(
        p,
        "belay help [COMMAND]",
        "show detailed help for a command",
    ));

    s.push('\n');
    s.push_str(&section(p, "Global options:"));
    s.push_str(&opt(
        p,
        "--flake REF",
        "flake reference (overrides BELAY_FLAKE and current folder)",
    ));
    s.push_str(&opt(
        p,
        "--file PATH --attr A",
        "Nix file and attribute set instead of a flake",
    ));
    s.push_str(&opt(
        p,
        "--json",
        "print machine-readable NDJSON instead of tables",
    ));
    s.push_str(&opt(
        p,
        "--non-interactive",
        "never prompt; refuse anything that needs a terminal",
    ));
    s.push_str(&opt(
        p,
        "--color auto|always|never",
        "control ANSI colors (respects NO_COLOR)",
    ));
    s.push_str(&opt(
        p,
        "-v, --verbose",
        "show more detail (e.g. in status)",
    ));
    s.push_str(&opt(p, "-V, --version", "print version and protocol"));
    s.push_str(&opt(
        p,
        "-h, --help",
        "show help (pass after a command for command details)",
    ));

    s.push_str(&format!(
        "\n{}\n",
        p.dim(
            "SEL is a host name, a glob with `*`, or `@tag`. `build`, `rollback`, and `check` \
             also take this machine's own name.\nWithout --flake, belay uses BELAY_FLAKE (an \
             absolute path or flake URL), else the flake in this folder or above.\nRun `belay \
             <command> --help` for options, examples, and exit codes."
        )
    ));
    s
}

fn switch_help(p: Palette) -> String {
    format!(
        "{}\n  belay switch [--goal switch|boot] [--ask] [--host NAME] [-- NIX-OPTION…]\n\n\
         Build this machine's configuration, show package changes, and switch in a trial with\n\
         automatic rollback on failure. Reads no belaySettings and uses no SSH.\n\n\
         {}{}{}{}\n\
         {}  belay switch\n  belay switch --ask\n  belay switch --goal boot\n  belay switch -- --show-trace\n\n\
         {}  0 switched · 1 undone/not built · 2 usage · 3 refused · 4 needs human · 75 continues · 100 next boot · 130 Ctrl-C\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(
            p,
            "--goal switch|boot",
            "activate now (default) or only from the next boot"
        ),
        opt(
            p,
            "--ask",
            "ask for confirmation after showing the package diff"
        ),
        opt(
            p,
            "--host NAME",
            "nixosConfigurations name (default: this machine's hostname)"
        ),
        section(p, "Examples:"),
        section(p, "Exit codes:"),
    )
}

fn deploy_help(p: Palette) -> String {
    format!(
        "{}\n  belay deploy SEL…|--all [OPTIONS]\n\n\
         Build, copy, activate in a trial, run on-host and outside-in health checks over a fresh\n\
         SSH login, and confirm or roll back wave by wave.\n\n\
         {}{}{}{}{}{}{}{}{}\n\
         {}  belay deploy web-1\n  belay deploy @web --parallel 2 --ask\n  belay deploy --all --restart auto --keep-going\n  belay deploy gw --address gw=192.168.1.1\n\n\
         {}  0 ok (needed restart is reported) · 1 rolled back/build failed · 2 usage · 3 refused · 4 needs human · 130 Ctrl-C\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(
            p,
            "--all",
            "deploy every host with belay.enable and belay.deploy.enable"
        ),
        opt(
            p,
            "--ask",
            "preview the rollout plan and confirm before building/activating"
        ),
        opt(
            p,
            "--restart ask|auto|never",
            "override every host's belay.deploy.restart.when"
        ),
        opt(
            p,
            "--parallel N",
            "drive up to N hosts per wave at once (default: 1)"
        ),
        opt(
            p,
            "--keep-going",
            "continue to later waves even if an earlier wave fails"
        ),
        opt(
            p,
            "--build-on auto|local|target",
            "override where systems are built"
        ),
        opt(
            p,
            "--address HOST=ADDR",
            "use ADDR for HOST instead of its configured addresses"
        ),
        opt(
            p,
            "--goal switch|boot",
            "activate now (default) or stage/keep for the next boot only"
        ),
        section(p, "Examples:"),
        section(p, "Exit codes:"),
    )
}

fn plan_help(p: Palette) -> String {
    format!(
        "{}\n  belay plan SEL…|--all [--json]\n\n\
         Show each selected host's wave, whether a deploy would change it, reached address,\n\
         build side and reason, restart policy, and current boot protection. Changes nothing.\n\n\
         {}{}\n\
         {}  belay plan --all\n  belay plan @edge --json\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(p, "--all", "plan every deployable host"),
        section(p, "Examples:"),
    )
}

fn build_help(p: Palette) -> String {
    format!(
        "{}\n  belay build [--host NAME] [-- NIX-OPTION…]     (this machine)\n  belay build SEL…|--all [--json]                (other hosts)\n\n\
         Build systems without activating them. For this machine, shows the package diff and prints\n\
         the store path. For other hosts, builds and copies closures into each host's Nix store.\n\n\
         {}{}{}\n\
         {}  belay build\n  belay build --all\n  belay build web-* --json\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(p, "--host NAME", "configuration name for this machine"),
        opt(p, "--all", "build and copy every deployable host"),
        section(p, "Examples:"),
    )
}

fn status_help(p: Palette) -> String {
    format!(
        "{}\n  belay status [SEL…] [-v] [-w|--watch] [--json]\n\n\
         Show what each machine runs and boots next, whether a restart is needed, and anything\n\
         requiring attention. Reads this machine locally without SSH, and never reads belaySettings.\n\n\
         {}{}{}{}\n\
         {}  belay status\n  belay status -v\n  belay status --watch\n  belay status @edge --json\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(
            p,
            "-v, --verbose",
            "show full store paths, trial checks, boot protection, and next actions"
        ),
        opt(
            p,
            "-w, --watch",
            "refresh the status table every 3 seconds until Ctrl-C"
        ),
        opt(p, "--json", "print one JSON line per machine"),
        section(p, "Examples:"),
    )
}

fn check_help(p: Palette) -> String {
    format!(
        "{}\n  belay check                  (this machine, via sudo if needed)\n  belay check SEL…|--all       (other hosts, via SSH + sudo)\n\n\
         Run every declared health check of the running system once (both required and optional)\n\
         and print each check's status and output.\n\n\
         {}{}{}\n\
         {}  belay check\n  belay check web-1\n  belay check --all --json\n\n\
         {}  0 all passed · 3 refused/busy · 4 check failed · 75 pending\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(p, "--all", "check every deployable host"),
        opt(p, "--json", "print one JSON line per host"),
        section(p, "Examples:"),
        section(p, "Exit codes:"),
    )
}

fn generations_help(p: Palette) -> String {
    format!(
        "{}\n  belay generations [--json]\n\n\
         List this machine's NixOS system generations with build time, relative age, NixOS\n\
         version, kernel version, store hash, and running/booted/next-boot markers.\n\n\
         {}{}\n\
         {}  belay generations\n  belay generations --json\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(p, "--json", "print generations as JSON"),
        section(p, "Examples:"),
    )
}

fn rollback_help(p: Palette) -> String {
    format!(
        "{}\n  belay rollback [--to GENERATION]   (this machine)\n  belay rollback HOST [--json]       (remote host's active trial)\n\n\
         On this machine: undoes a running switch, or goes back to the previous system (or the\n\
         named generation; inspect available generations with `belay generations`).\n\
         For another host: rolls back its active trial immediately.\n\n\
         {}{}\n\
         {}  belay rollback\n  belay rollback --to 42\n  belay rollback web-1\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(
            p,
            "--to GENERATION",
            "go straight to this generation without asking"
        ),
        section(p, "Examples:"),
    )
}

fn restart_help(p: Palette) -> String {
    format!(
        "{}\n  belay restart SEL… [--json]\n\n\
         Perform a protected restart on each selected host that owes one, then wait for a new\n\
         boot ID, the boot check verdict, and optional checks.\n\n\
         {}  belay restart gw\n  belay restart @edge\n",
        section(p, "Usage:"),
        section(p, "Examples:"),
    )
}

fn confirm_help(p: Palette) -> String {
    format!(
        "{}\n  belay confirm HOST [--address ADDR] [--json]\n\n\
         Confirm a trial awaiting confirmation on HOST after proving a fresh SSH login and running\n\
         any configured outside-in checks.\n\n\
         {}{}\n\
         {}  belay confirm web-1\n  belay confirm gw --address 192.168.1.1\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(
            p,
            "--address ADDR",
            "connect to HOST at ADDR instead of its configured list"
        ),
        section(p, "Examples:"),
    )
}

fn exec_help(p: Palette) -> String {
    format!(
        "{}\n  belay exec SEL… [--sudo] -- CMD…\n\n\
         Run CMD on each selected host in wave order. Inside an operator hook, routes through\n\
         BELAY_SESSION so the hook uses the deploy's active connection and sudo password without\n\
         ever seeing credentials.\n\n\
         {}{}\n\
         {}  belay exec @web -- uptime\n  belay exec gw --sudo -- journalctl -u nginx -n 20\n",
        section(p, "Usage:"),
        section(p, "Options:"),
        opt(p, "--sudo", "run CMD as root via sudo"),
        section(p, "Examples:"),
    )
}

fn completions_help(p: Palette) -> String {
    format!(
        "{}\n  belay completions bash|zsh|fish\n\n\
         Print a shell completion script to stdout.\n\n\
         {}  belay completions bash > ~/.local/share/bash-completion/completions/belay\n  belay completions zsh > ~/.zfunc/_belay\n  belay completions fish > ~/.config/fish/completions/belay.fish\n",
        section(p, "Usage:"),
        section(p, "Examples:"),
    )
}

fn help_help(p: Palette) -> String {
    format!(
        "{}\n  belay help [COMMAND]\n\n\
         Show general help, or detailed help for COMMAND.\n",
        section(p, "Usage:"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_overview_and_every_subcommand_help() {
        let plain = render(None, Palette::plain());
        assert!(plain.contains("belay deploy"));
        assert!(plain.contains("belay switch"));
        assert!(plain.contains("belay generations"));
        assert!(plain.contains("belay check"));
        assert!(!plain.contains('\x1b'));

        for cmd in COMMANDS {
            let text = render(Some(cmd), Palette::plain());
            assert!(text.contains(cmd), "{cmd}: {text}");
            assert!(!text.contains('\x1b'));
            let styled = render(Some(cmd), Palette::styled());
            assert!(styled.contains('\x1b'), "{cmd}");
        }
    }
}
