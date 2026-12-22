# `lib.mkSettings`: what the belay command reads from a flake's settings.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  make = settings: self.lib.mkSettings { inherit pkgs settings; };
  refuses = settings: !(builtins.tryEval (builtins.deepSeq (make settings).value true)).success;

  full = make {
    requireCommitted = true;
    sudo.passwordCommand = [ "pw" ];
    build.signingPublicKeyFile = "/etc/key.pub";
    hooks.beforeBuild.enroll = {
      command = [ "enroll" ];
      mayChange = [
        ".sops.yaml"
        "secrets"
      ];
    };
    hooks.afterRun.note.command = [ "note" ];
    runtimeInputs = [ pkgs.hello ];
  };

  expectations = {
    "no settings are an empty value" = (make { }).value == { };
    # An older belay takes an absent setting for off, so only off values may be left out.
    "off values are left out" =
      (make {
        requireCommitted = false;
        sudo.passwordCommand = null;
        hooks.beforeRun = { };
      }).value == { };
    "everything set is written" =
      full.value == {
        requireCommitted = true;
        sudo.passwordCommand = [ "pw" ];
        build.signingPublicKeyFile = "/etc/key.pub";
        hooks = {
          beforeBuild.enroll = {
            command = [ "enroll" ];
            mayChange = [
              ".sops.yaml"
              "secrets"
            ];
          };
          afterRun.note.command = [ "note" ];
        };
        path = [ "${pkgs.hello}/bin" ];
      };
    "refuses an unknown setting" = refuses { requireComitted = true; };
    "refuses a relative key path" = refuses { build.signingPublicKeyFile = "key.pub"; };
    "refuses an empty command" = refuses { hooks.beforeRun.x.command = [ ]; };
    "refuses mayChange outside beforeBuild" = refuses {
      hooks.afterRun.x = {
        command = [ "x" ];
        mayChange = [ "secrets" ];
      };
    };
    "refuses mayChange paths that leave the flake" =
      lib.all
        (
          path:
          refuses {
            hooks.beforeBuild.x = {
              command = [ "x" ];
              mayChange = [ path ];
            };
          }
        )
        [
          "/etc"
          "../other"
          "secrets/../../x"
          "./secrets"
          "secrets/"
          ""
        ];
  };
  failures = lib.attrNames (lib.filterAttrs (_: ok: !ok) expectations);
in
pkgs.runCommand "belay-settings-options" { nativeBuildInputs = [ pkgs.jq ]; } ''
  ${lib.concatMapStrings (f: "echo ${lib.escapeShellArg "FAIL: ${f}"}\n") failures}
  ${lib.optionalString (failures != [ ]) "exit 1"}
  # The file keeps the programs alive; its text is the value.
  jq -e '.path == ["${pkgs.hello}/bin"]' ${full} > $out
''
