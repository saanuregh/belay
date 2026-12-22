# The shim: `bin/switch-to-configuration` of a system with `belay.shim.enable` turns `switch` and
# `test` from any tool into trials, and passes every other action to
# `switch-to-configuration-direct`. The candidate systems are specialisations of one VM; a tool-style
# call sets the system profile to one of them and runs its `switch-to-configuration`.
{ pkgs, vm }:
let
  inherit (pkgs) lib;
  coreutils = "${pkgs.coreutils}/bin";
  variant = name: { environment.etc."belay-variant".text = name; };

  # The system profile entry deploy-rs's `activate.custom` makes (deploy-rs `flake.nix`,
  # `lib.activate.custom`): a buildEnv of the system and its activation script, never the system
  # itself. The script is the integrations page's recipe.
  deployRsWrapper =
    system:
    pkgs.buildEnv {
      name = "activatable-${system.name}";
      paths = [
        system
        (pkgs.writeTextFile {
          name = "${system.name}-activate-path";
          text = ''
            #!${pkgs.runtimeShell}
            set -euo pipefail
            cd /tmp
            $PROFILE/bin/switch-to-configuration switch
          '';
          executable = true;
          destination = "/deploy-rs-activate";
        })
      ];
    };

  machine =
    { config, ... }:
    let
      # Wrappers of specialisations only: the machine's own toplevel cannot hold its wrapper.
      wrappers = lib.genAttrs [ "good" "steady" "unhealthy" ] (
        name: deployRsWrapper config.specialisation.${name}.configuration.system.build.toplevel
      );
    in
    {
      # In the VM's store without being part of any system, so no system depends on its wrapper.
      virtualisation.additionalPaths = lib.attrValues wrappers;
      system.build.belayTestValues.deployRs = wrappers;

      belay = {
        enable = true;
        activationTimeout = 60;
        timeout = 60;
        stableSeconds = 2;
        checks.app.unit = "app-stand-in.service";
        shim.enable = true;
      };

      # Stands in for an app, the long-running unit the trial checks.
      systemd.services.app-stand-in = {
        wantedBy = [ "multi-user.target" ];
        serviceConfig.ExecStart = "${coreutils}/sleep infinity";
      };

      system.switch.inhibitors.critical = "a";

      # The remote confirm command is run over a real SSH connection to this host.
      services.openssh.enable = true;
      # A switch reloads the user manager of every login, and the activation fails when one stops
      # in the middle: logind stops it soon after the last SSH session closes (docs/integrations.md).
      users.users.root.linger = true;

      specialisation = {
        good.configuration = variant "good";
        unhealthy.configuration.belay.checks.gone.unit = "belay-test-missing.service";
        # Activation exits 4: a unit fails to start.
        broken.configuration.systemd.services.always-fails = {
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            Type = "oneshot";
            ExecStart = "${coreutils}/false";
          };
        };
        # Activation exits 2: an activation script fails.
        activation-fails.configuration.system.activationScripts.belayTestFail = ''
          echo "activation fails on purpose"
          exit 1
        '';
        inhibited.configuration.system.switch.inhibitors.critical = lib.mkForce "b";
        init-interface.configuration.system.systemBuilderCommands = lib.mkAfter ''
          echo -n "systemd 0" > $out/init-interface-version
        '';
        # Long enough to kill the caller while the trial runs.
        steady.configuration = lib.mkMerge [
          (variant "steady")
          { belay.stableSeconds = lib.mkForce 20; }
        ];
        remote.configuration = lib.mkMerge [
          (variant "remote")
          { belay.shim.confirm = lib.mkForce "remote"; }
        ];
      };
    };
in
vm.mkTest {
  name = "shim";
  inherit machine;
  script = [
    ./switch-common.py
    ./shim.py
  ];
}
