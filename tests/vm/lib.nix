# Shared parts of the VM tests: one machine with the engine, and Python scripts read from files
# beside the test. Nix values reach the scripts as the dict `values`, decoded from JSON, so the
# scripts splice nothing; store paths keep their context, so the test still depends on them.
{ pkgs, self }:
let
  inherit (pkgs) lib;
in
{
  # `candidates` are other systems for the same VM, each the machine plus one module; they are in
  # the machine's store, and the scripts find them in `values["candidates"]`. A machine whose
  # values come from its own config sets `system.build.belayTestValues`, merged into `values`.
  # `script` is one file or a list of files, run in order.
  mkTest =
    {
      name,
      machine,
      script,
      values ? { },
      candidates ? { },
    }:
    pkgs.testers.runNixOSTest {
      name = "belay-${name}";
      nodes.machine =
        { config, extendModules, ... }:
        {
          imports = [
            self.nixosModules.engine
            machine
          ];
          system.stateVersion = "26.11";
          # Most tests boot the kernel directly; `switch-to-configuration boot` then installs no
          # loader. The boot protection tests install one.
          boot.loader.grub.enable = lib.mkDefault false;
          virtualisation = {
            memorySize = 2048;
            cores = 2;
          };
          system.build.belayCandidates = lib.mapAttrs (
            _: candidate:
            (extendModules {
              modules = [
                candidate
                { system.build.belayCandidates = lib.mkForce { }; }
              ];
            }).config.system.build.toplevel
          ) candidates;
          system.extraDependencies = lib.attrValues config.system.build.belayCandidates;
        };
      testScript =
        { nodes, ... }:
        let
          all =
            values
            // nodes.machine.system.build.belayTestValues or { }
            // {
              candidates = nodes.machine.system.build.belayCandidates;
            };
        in
        ''
          values = __import__("json").loads(${builtins.toJSON (builtins.toJSON all)})
        ''
        + lib.concatMapStrings builtins.readFile (lib.toList script);
    };

  # A VM that boots through a real boot loader, with one check that passes while the system runs
  # but fails after a boot into a system whose kernel parameters contain `belay-test-bad`. The
  # candidates differ from the machine and from each other in their kernel parameters, a boot
  # input.
  bootMachine =
    {
      loader,
      efi ? true,
    }:
    {
      virtualisation = {
        useBootLoader = true;
        useEFIBoot = efi;
      };
      boot.loader = {
        timeout = 0;
        systemd-boot.enable = loader == "systemd-boot";
        limine = lib.mkIf (loader == "limine") {
          enable = true;
          efiSupport = true;
        };
        grub.enable = loader == "grub";
        efi.canTouchEfiVariables = lib.mkDefault efi;
      };
      system.switch.enable = true;
      # Keeps the machine ID across reboots.
      environment.etc."machine-id".text = "1234567890abcdef1234567890abcdef\n";

      belay = {
        enable = lib.mkDefault true;
        activationTimeout = 60;
        timeout = 60;
        stableSeconds = 2;
        bootCheck.timeout = 20;
        checks.boot.script = "! grep -qw belay-test-bad /proc/cmdline";
        # Never passes, and no boot or trial may care.
        checks.optional = {
          script = "exit 1";
          required = false;
        };
        shim.enable = true;
      };
      # Makes activation fail, of the new system and of the rollback alike, while the test has
      # planted the file.
      system.activationScripts.belayTestFail = ''
        if [ -e /run/belay-test/fail-activation ]; then
          echo "activation fails on purpose"
          exit 1
        fi
      '';
    };

  bootCandidates =
    lib.genAttrs
      [
        "good"
        "bad"
        "crash"
        "shimmed"
        "unarmed"
        "goal"
        "rolled"
      ]
      (name: {
        boot.kernelParams = [ "belay-test-${name}" ];
      })
    # The machine's boot inputs with another configuration: nothing a restart would change.
    // lib.genAttrs [ "config" "config-shim" ] (name: {
      environment.etc."belay-test-config".text = name;
    })
    // {
      # Another init interface: `switch-to-configuration` exits 100 and activates nothing.
      interface = {
        boot.kernelParams = [ "belay-test-interface" ];
        system.systemBuilderCommands = lib.mkAfter ''
          echo -n "belay-test 0" > $out/init-interface-version
        '';
      };
    };
}
