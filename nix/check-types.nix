# The types of one entry of `belay.checks` and of `belay.hooks.<point>`.
{ lib }:
let
  inherit (lib) mkOption types;

  scriptSubmodule = defaultTimeout: {
    path = mkOption {
      type = types.listOf types.package;
      default = [ ];
      description = "Packages on the script's PATH.";
    };
    timeout = mkOption {
      type = types.ints.positive;
      default = defaultTimeout;
      description = "Seconds before one run of the script counts as failed.";
    };
  };

  checkType = types.submodule {
    options = {
      unit = mkOption {
        # With its suffix, as systemd lists failed units.
        type = types.nullOr (
          types.strMatching ".+\\.(service|socket|target|mount|automount|swap|path|timer|slice|scope|device)"
        );
        default = null;
        example = "nginx.service";
        description = ''
          A unit that decides health. A long-running unit must stay active; a oneshot without
          `RemainAfterExit` is started again every round and must pass every round.
        '';
      };
      script = mkOption {
        type = types.nullOr types.lines;
        default = null;
        example = "ping -c1 -W2 192.0.2.1";
        description = ''
          A shell script run as a oneshot unit every round; exit 0 passes. Name the packages it
          needs in `path`.
        '';
      };
      url = mkOption {
        type = types.nullOr (types.strMatching "https?://.+");
        default = null;
        example = "http://127.0.0.1:8080/health";
        description = ''
          A URL fetched every round by a sandboxed oneshot unit; a status below 400 passes.
          Redirects are not followed.
        '';
      };
      unixSocket = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "/run/app/http.sock";
        description = "A Unix socket to send the request for `url` through.";
      };
      required = mkOption {
        type = types.bool;
        default = true;
        description = ''
          Whether the check decides: a trial it fails is rolled back, and a staged system whose boot
          it fails is given up. Otherwise the new system is kept, and the deploy command waits up to
          `belay.bootCheck.timeout` for the check to pass and then only warns. Use that when a
          failure may come from outside this host, or when a rollback costs more than it saves.
        '';
      };
    }
    // scriptSubmodule 30;
  };

  hookType = types.submodule {
    options = {
      script = mkOption {
        type = types.lines;
        description = "Shell script run as root in its own oneshot unit.";
      };
    }
    // scriptSubmodule 300;
  };
in
{
  inherit checkType hookType;
}
