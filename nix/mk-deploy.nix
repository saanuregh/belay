# `belay.lib.mkDeploy { pkgs; settings; }`: the belay command with the operator's settings baked in.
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

  evaluated = lib.evalModules {
    modules = [
      {
        options = {
          schema = mkOption {
            type = types.int;
            default = 1;
            readOnly = true;
            description = "Settings format version.";
          };
          sudo.passwordCommand = mkOption {
            type = types.nullOr (types.listOf types.str);
            default = null;
            description = ''
              Run once per run when a host needs a sudo password. Reads host names, one per line,
              on stdin and prints `host=password` lines, so a password has no line break. Inherits
              the terminal, so a password manager can ask for its master password once.
            '';
          };
          build.signingPublicKeyFile = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = ''
              Public key of the operator's Nix signing key. A host whose trusted-public-keys
              contain it accepts locally built systems.
            '';
          };
          hooks = lib.genAttrs hookPoints (
            point:
            mkOption {
              type = types.attrsOf (types.listOf types.str);
              default = { };
              description = "Programs (argv) run at `${point}`, in name order, with one JSON object on stdin.";
            }
          );
          runtimeInputs = mkOption {
            type = types.listOf types.package;
            default = [ ];
            description = "Packages on PATH for hooks and outside-in checks.";
          };
        };
      }
      { config = settings; }
    ];
  };
  cfg = evaluated.config;

  settingsFile = pkgs.writeText "belay-settings.json" (
    builtins.toJSON {
      inherit (cfg)
        schema
        hooks
        sudo
        build
        ;
    }
  );
  package = pkgs.callPackage ./package.nix { };
in
pkgs.runCommand "belay-${package.version}"
  {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    passthru = {
      inherit settingsFile;
      settings = cfg;
    };
    meta.mainProgram = "belay";
  }
  ''
    makeWrapper ${package}/bin/belay $out/bin/belay \
      --set BELAY_SETTINGS ${settingsFile} \
      ${lib.optionalString (
        cfg.runtimeInputs != [ ]
      ) "--prefix PATH : ${lib.makeBinPath cfg.runtimeInputs}"}
  ''
