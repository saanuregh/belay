# `belay.lib.mkSettings { pkgs; settings; }`: the operator's settings, for a flake's
# `belaySettings.<system>` output. Returns a derivation (a JSON file, which keeps the programs the
# settings name in its closure) with the settings themselves as `.value`, which the belay command
# reads from the evaluation.
#
# `.value` leaves out only what is off (`false`, `null`, empty): absent means off in every version
# of belay, and belay rejects a name it does not know, so an older belay never ignores a setting.
{
  pkgs,
  settings ? { },
}:
let
  inherit (pkgs) lib;
  inherit (lib) mkOption types;

  hookPoints = [
    "beforeRun"
    "beforeBuild"
    "beforeActivate"
    "afterHost"
    "afterRun"
  ];

  # A path inside the flake's folder, written as Git prints it.
  relativePath = types.addCheck types.str (
    path:
    path != "" && lib.all (part: part != "" && part != "." && part != "..") (lib.splitString "/" path)
  );

  hook =
    point:
    types.submodule {
      options = {
        command = mkOption {
          type = types.nonEmptyListOf types.str;
          description = "Program and arguments.";
        };
      }
      // lib.optionalAttrs (point == "beforeBuild") {
        mayChange = mkOption {
          type = types.listOf relativePath;
          default = [ ];
          example = [
            ".sops.yaml"
            "secrets"
          ];
          description = ''
            Files and folders this hook may change, from the flake's folder. With
            `requireCommitted`, what it changes there becomes part of the deploy, and the host is
            refused when it changes anything else.
          '';
        };
      };
    };

  evaluated = lib.evalModules {
    modules = [
      {
        options = {
          requireCommitted = mkOption {
            type = types.bool;
            default = false;
            description = ''
              Deploy only what is committed: `belay deploy` refuses a working tree with changes,
              then builds one fixed commit, plus what `beforeBuild` hooks changed under their
              `mayChange`.
            '';
          };
          sudo.passwordCommand = mkOption {
            type = types.nullOr (types.nonEmptyListOf types.str);
            default = null;
            description = ''
              Run once per run when a host needs a sudo password. Reads host names, one per line,
              on stdin and prints `host=password` lines, so a password has no line break. Inherits
              the terminal, so a password manager can ask for its master password once.
            '';
          };
          build.signingPublicKeyFile = mkOption {
            type = types.nullOr (types.strMatching "/.*");
            default = null;
            description = ''
              Absolute path of the public key of the operator's Nix signing key. A host whose trusted-public-keys
              contain it accepts locally built systems.
            '';
          };
          hooks = lib.genAttrs hookPoints (
            point:
            mkOption {
              type = types.attrsOf (hook point);
              default = { };
              description = "Programs run at `${point}`, in name order, with one JSON object on stdin.";
            }
          );
          runtimeInputs = mkOption {
            type = types.listOf types.package;
            default = [ ];
            description = "Packages on PATH for the hooks, the password command and outside-in checks.";
          };
        };
      }
      { config = settings; }
    ];
  };

  isOff = value: value == false || value == null || value == [ ] || value == { };
  withoutOff =
    value:
    if lib.isAttrs value then
      lib.filterAttrs (_: kept: !isOff kept) (lib.mapAttrs (_: withoutOff) value)
    else
      value;

  value = withoutOff (
    removeAttrs evaluated.config [ "runtimeInputs" ]
    // {
      path = map (package: "${lib.getBin package}/bin") evaluated.config.runtimeInputs;
    }
  );
in
pkgs.writeText "belay-settings.json" (builtins.toJSON value) // { inherit value; }
