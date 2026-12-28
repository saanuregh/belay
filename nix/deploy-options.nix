# How the belay command reaches and rolls out this host. Read only by the deploy command; nothing
# here is referenced by the system, so changing it never rebuilds the host.
{ lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.belay.deploy = {
    enable = mkOption {
      type = types.bool;
      default = true;
      description = ''
        Whether the deploy command may reach this host. Turn it off on a machine that switches
        itself with `belay switch`, such as a laptop: `--all` then leaves it out, and naming it is
        an error.
      '';
    };

    addresses = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [
        "gw.tail.example.net"
        "192.168.1.1"
      ];
      description = ''
        SSH destinations, tried in order before the run; empty means the host's attribute name in
        `nixosConfigurations`. The address that starts a trial is the one that must confirm it.
      '';
    };

    user = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Login user; null lets SSH configuration decide. A non-root user needs sudo.";
    };

    tags = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Tags for selecting hosts with `@tag`.";
    };

    wave = mkOption {
      type = types.int;
      default = 0;
      description = ''
        Rollout order: lower waves go first and a failure stops later waves. Put a canary in an
        early wave and a host whose failure cuts your access in a late one.
      '';
    };

    buildOn = mkOption {
      type = types.enum [
        "auto"
        "local"
        "target"
      ];
      default = "auto";
      description = ''
        Where the system is built. `auto` builds on the operator's machine when it can build this
        system and the host accepts the result, otherwise on the host.
      '';
    };

    checks = mkOption {
      type = types.attrsOf (
        types.submodule {
          options.command = mkOption {
            type = types.nonEmptyListOf types.str;
            example = [
              "curl"
              "-fsS"
              "https://{address}/"
            ];
            description = ''
              Command run on the operator's machine before confirming; exit 0 passes. `{host}` and
              `{address}` are replaced. Programs come from the operator's PATH, including the
              `runtimeInputs` of `belaySettings`.
            '';
          };
        }
      );
      default = { };
      description = "Outside-in checks that must pass before the deploy command confirms a trial.";
    };

    restart = {
      when = mkOption {
        type = types.enum [
          "ask"
          "auto"
          "never"
        ];
        default = "ask";
        description = ''
          What the deploy command does when the new system needs a restart. Without a terminal,
          `ask` acts as `never` and the restart is only reported as needed.
        '';
      };
      message = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = ''
          Shown before asking to restart this host. Such a host is always asked about, also after
          the answer that covers all protected hosts.
        '';
      };
      timeout = mkOption {
        type = types.ints.positive;
        default = 300;
        description = "Seconds to wait for the host to answer with a new boot after a restart.";
      };
    };
  };
}
