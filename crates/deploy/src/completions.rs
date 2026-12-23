//! Shell completion script generators (`belay completions bash|zsh|fish`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    pub fn parse(text: &str) -> Option<Shell> {
        match text {
            "bash" => Some(Shell::Bash),
            "zsh" => Some(Shell::Zsh),
            "fish" => Some(Shell::Fish),
            _ => None,
        }
    }
}

pub fn generate(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash => BASH,
        Shell::Zsh => ZSH,
        Shell::Fish => FISH,
    }
}

const BASH: &str = r#"_belay() {
    local cur prev words cword
    COMPREPLY=()
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"

    local commands="switch build rollback generations status check plan deploy restart confirm exec completions help"
    local globals="--flake --file --attr --json --non-interactive --color -v --verbose -V --version -h --help"

    local cmd=""
    local i
    for ((i = 1; i < COMP_CWORD; i++)); do
        case "${COMP_WORDS[i]}" in
            --) return 0 ;;
            --flake|--file|--attr|--color|--restart|--parallel|--build-on|--address|--goal|--host|--to)
                ((i++))
                ;;
            -*) ;;
            *)
                if [[ -z "$cmd" ]]; then
                    cmd="${COMP_WORDS[i]}"
                fi
                ;;
        esac
    done

    case "$prev" in
        --color)
            COMPREPLY=( $(compgen -W "auto always never" -- "$cur") )
            return 0
            ;;
        --restart)
            COMPREPLY=( $(compgen -W "ask auto never" -- "$cur") )
            return 0
            ;;
        --goal)
            COMPREPLY=( $(compgen -W "switch boot" -- "$cur") )
            return 0
            ;;
        --build-on)
            COMPREPLY=( $(compgen -W "auto local target" -- "$cur") )
            return 0
            ;;
        --file)
            COMPREPLY=( $(compgen -f -- "$cur") )
            return 0
            ;;
    esac

    if [[ -z "$cmd" ]]; then
        if [[ "$cur" == -* ]]; then
            COMPREPLY=( $(compgen -W "$globals" -- "$cur") )
        else
            COMPREPLY=( $(compgen -W "$commands" -- "$cur") )
        fi
        return 0
    fi

    case "$cmd" in
        switch)
            COMPREPLY=( $(compgen -W "--goal --ask --host $globals" -- "$cur") )
            ;;
        build)
            COMPREPLY=( $(compgen -W "--all --host $globals" -- "$cur") )
            ;;
        rollback)
            COMPREPLY=( $(compgen -W "--to $globals" -- "$cur") )
            ;;
        generations)
            COMPREPLY=( $(compgen -W "$globals" -- "$cur") )
            ;;
        status)
            COMPREPLY=( $(compgen -W "-w --watch $globals" -- "$cur") )
            ;;
        check|plan)
            COMPREPLY=( $(compgen -W "--all $globals" -- "$cur") )
            ;;
        deploy)
            COMPREPLY=( $(compgen -W "--all --ask --restart --parallel --keep-going --build-on --address --goal $globals" -- "$cur") )
            ;;
        restart)
            COMPREPLY=( $(compgen -W "$globals" -- "$cur") )
            ;;
        confirm)
            COMPREPLY=( $(compgen -W "--address $globals" -- "$cur") )
            ;;
        exec)
            COMPREPLY=( $(compgen -W "--sudo $globals" -- "$cur") )
            ;;
        completions)
            COMPREPLY=( $(compgen -W "bash zsh fish" -- "$cur") )
            ;;
        help)
            COMPREPLY=( $(compgen -W "$commands" -- "$cur") )
            ;;
    esac
}
complete -F _belay belay
"#;

const ZSH: &str = r#"#compdef belay

_belay() {
    local -a commands globals
    commands=(
        'switch:Build, diff packages, and switch this machine in a trial'
        'build:Build systems without activating'
        'rollback:Undo a running switch or roll back to an earlier system'
        'generations:List system generations on this machine'
        'status:Show running/next-boot systems and anything needing attention'
        'check:Run health checks on this machine or remote hosts'
        'plan:Preview waves, changes, build side, and boot protection'
        'deploy:Build, copy, try, and confirm wave by wave'
        'restart:Protected restart into a staged or pending system'
        'confirm:Confirm a trial awaiting confirmation'
        'exec:Run a command on hosts'
        'completions:Generate shell completion scripts'
        'help:Show help for a command'
    )
    globals=(
        '--flake[Flake reference]:ref:'
        '--file[Nix file]:file:_files'
        '--attr[Attribute set in Nix file]:attr:'
        '--json[Print machine-readable NDJSON]'
        '--non-interactive[Never prompt]'
        '--color[Color output]:mode:(auto always never)'
        '*-v[Verbose output]'
        '*--verbose[Verbose output]'
        '(-V --version)'{-V,--version}'[Print version]'
        '(-h --help)'{-h,--help}'[Show help]'
    )

    _arguments -C \
        $globals \
        '1:command:->cmd' \
        '*::arg:->args'

    case "$state" in
        cmd)
            _describe -t commands 'belay command' commands
            ;;
        args)
            case "${words[1]}" in
                switch)
                    _arguments $globals \
                        '--goal[Switch goal]:goal:(switch boot)' \
                        '--ask[Confirm after package diff]' \
                        '--host[Configuration name]:host:'
                    ;;
                build)
                    _arguments $globals \
                        '--all[Build every deployable host]' \
                        '--host[Configuration name for this machine]:host:'
                    ;;
                rollback)
                    _arguments $globals \
                        '--to[Generation number]:generation:'
                    ;;
                status)
                    _arguments $globals \
                        '(-w --watch)'{-w,--watch}'[Refresh status every 3 seconds]'
                    ;;
                plan|check)
                    _arguments $globals '--all[Select every deployable host]'
                    ;;
                deploy)
                    _arguments $globals \
                        '--all[Deploy every deployable host]' \
                        '--ask[Preview plan and confirm before activating]' \
                        '--restart[Restart policy]:when:(ask auto never)' \
                        '--parallel[Hosts per wave at once]:count:' \
                        '--keep-going[Continue to later waves on failure]' \
                        '--build-on[Build side]:side:(auto local target)' \
                        '*--address[Override host address]:host=addr:' \
                        '--goal[Deploy goal]:goal:(switch boot)'
                    ;;
                confirm)
                    _arguments $globals '--address[Address to connect to]:address:'
                    ;;
                exec)
                    _arguments $globals '--sudo[Run command as root]'
                    ;;
                completions)
                    _values 'shell' bash zsh fish
                    ;;
                help)
                    _describe -t commands 'belay command' commands
                    ;;
            esac
            ;;
    esac
}

_belay "$@"
"#;

const FISH: &str = r#"complete -c belay -f

# Global options
complete -c belay -l flake -r -d 'Flake reference'
complete -c belay -l file -r -F -d 'Nix file'
complete -c belay -l attr -r -d 'Attribute set in Nix file'
complete -c belay -l json -d 'Print machine-readable NDJSON'
complete -c belay -l non-interactive -d 'Never prompt'
complete -c belay -l color -r -a 'auto always never' -d 'Control ANSI colors'
complete -c belay -s v -l verbose -d 'Show more detail'
complete -c belay -s V -l version -d 'Print version'
complete -c belay -s h -l help -d 'Show help'

# Subcommands
set -l belay_cmds switch build rollback generations status check plan deploy restart confirm exec completions help
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a switch -d 'Build, diff, and switch this machine in a trial'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a build -d 'Build systems without activating'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a rollback -d 'Undo a switch or roll back to an earlier system'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a generations -d 'List system generations on this machine'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a status -d 'Show running and next-boot systems'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a check -d 'Run declared health checks'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a plan -d 'Preview waves, changes, and boot protection'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a deploy -d 'Build, copy, try, and confirm wave by wave'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a restart -d 'Protected restart into a staged system'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a confirm -d 'Confirm a pending trial'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a exec -d 'Run a command on hosts'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a completions -d 'Print shell completion script'
complete -c belay -n "not __fish_seen_subcommand_from $belay_cmds" -a help -d 'Show help for a command'

# Subcommand options
complete -c belay -n '__fish_seen_subcommand_from switch' -l goal -r -a 'switch boot' -d 'Switch goal'
complete -c belay -n '__fish_seen_subcommand_from switch' -l ask -d 'Confirm after package diff'
complete -c belay -n '__fish_seen_subcommand_from switch build' -l host -r -d 'Configuration name'
complete -c belay -n '__fish_seen_subcommand_from build plan deploy check' -l all -d 'Select all deployable hosts'
complete -c belay -n '__fish_seen_subcommand_from rollback' -l to -r -d 'Generation number'
complete -c belay -n '__fish_seen_subcommand_from status' -s w -l watch -d 'Refresh every 3 seconds'
complete -c belay -n '__fish_seen_subcommand_from deploy' -l ask -d 'Preview plan and confirm before activating'
complete -c belay -n '__fish_seen_subcommand_from deploy' -l restart -r -a 'ask auto never' -d 'Restart policy'
complete -c belay -n '__fish_seen_subcommand_from deploy' -l parallel -r -d 'Hosts per wave at once'
complete -c belay -n '__fish_seen_subcommand_from deploy' -l keep-going -d 'Continue to later waves on failure'
complete -c belay -n '__fish_seen_subcommand_from deploy' -l build-on -r -a 'auto local target' -d 'Build side'
complete -c belay -n '__fish_seen_subcommand_from deploy' -l address -r -d 'HOST=ADDR override'
complete -c belay -n '__fish_seen_subcommand_from deploy' -l goal -r -a 'switch boot' -d 'Deploy goal'
complete -c belay -n '__fish_seen_subcommand_from confirm' -l address -r -d 'Address to connect to'
complete -c belay -n '__fish_seen_subcommand_from exec' -l sudo -d 'Run as root via sudo'
complete -c belay -n '__fish_seen_subcommand_from completions' -a 'bash zsh fish' -d 'Shell'
complete -c belay -n '__fish_seen_subcommand_from help' -a "$belay_cmds" -d 'Command'
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_scripts_for_all_shells() {
        for (name, shell) in [
            ("bash", Shell::Bash),
            ("zsh", Shell::Zsh),
            ("fish", Shell::Fish),
        ] {
            assert_eq!(Shell::parse(name), Some(shell));
            let script = generate(shell);
            assert!(script.contains("belay"), "{name}");
            assert!(script.contains("deploy"), "{name}");
            assert!(script.contains("generations"), "{name}");
            assert!(script.contains("completions"), "{name}");
        }
        assert_eq!(Shell::parse("csh"), None);
    }
}
