# Shared parts of the VM tests: one machine with the engine, and Python scripts read from files
# beside the test. Nix values reach the scripts as the dict `values`, decoded from JSON, so the
# scripts splice nothing; store paths keep their context, so the test still depends on them.
{ pkgs, self }:
let
  inherit (pkgs) lib;
in
rec {
  # What a test VM can do without. A boot counts as done only with a DHCP lease, which takes 6 s, and the
  # belay command takes minutes to compile; most tests need only the engine, and so run again only when
  # that changes.
  lean = {
    networking.dhcpcd.enable = false;
    belay.command.enable = lib.mkDefault false;
  };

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
            lean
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

  # A VM with a small `/boot`, where `loader` installs what `settings` of `boot.loader` say. QEMU boots the
  # kernel itself, so nothing restarts.
  mkSpaceTest =
    loader: settings:
    mkTest {
      name = "boot-space-${loader}";
      machine = {
        boot.loader = settings;
        system.switch.enable = true;
        belay = {
          enable = true;
          stableSeconds = 1;
          shim.enable = true;
        };
      };
      candidates = {
        initrd.boot.initrd.kernelModules = [ "dummy" ];
        other.boot.initrd.kernelModules = [ "loop" ];
      };
      values = { inherit loader; };
      script = [
        ./boot-common.py
        ./boot-space.py
      ];
    };

  # A VM that boots through a real boot loader, with one check that passes while the system runs
  # but fails after a boot into a system whose kernel parameters contain `belay-test-bad`, and hangs
  # after one with `belay-test-hang`. The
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
        # A round of checks takes 2 s, so this is two rounds.
        stableSeconds = 1;
        bootCheck.timeout = 12;
        checks.boot = {
          script = ''
            if grep -qw belay-test-hang /proc/cmdline; then sleep 1000; fi
            ! grep -qw belay-test-bad /proc/cmdline
          '';
          timeout = 1000;
        };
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
        "hang"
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
      # An initrd of its own, which has to be copied to the boot partition.
      initrd.boot.initrd.kernelModules = [ "dummy" ];
      # The boot inputs of `good` with another configuration.
      good-config = {
        boot.kernelParams = [ "belay-test-good" ];
        environment.etc."belay-test-config".text = "good-config";
      };
      # And those of `shimmed`.
      shimmed-config = {
        boot.kernelParams = [ "belay-test-shimmed" ];
        environment.etc."belay-test-config".text = "shimmed-config";
      };
      # A kernel that panics before it reaches the initrd's init, on every boot.
      panic.boot.kernelParams = [
        "belay-test-panic"
        "rdinit=/none"
        "root=/dev/none"
        "panic=1"
      ];
      # Another init interface: `switch-to-configuration` exits 100 and activates nothing.
      interface = {
        boot.kernelParams = [ "belay-test-interface" ];
        system.systemBuilderCommands = lib.mkAfter ''
          echo -n "belay-test 0" > $out/init-interface-version
        '';
      };
    };

  # A test of `belay switch` and its siblings on the machine itself, as a user with a sudo password on
  # a pseudo-terminal (terminal.py). The new systems are specialisations of one VM; a flake without
  # inputs names the one to build (local.py), so real Nix evaluates and builds it offline.
  mkLocalTest =
    name: script:
    let
      variant = name: { environment.etc."belay-variant".text = name; };

      # Records who ran it where, asks on the terminal while the test wants it, and fails on "n".
      beforeStep = pkgs.writeShellScriptBin "before-step" ''
        echo "$(id -un) $PWD $(pwd -P) $*" >>/tmp/before-steps
        if [ -e /tmp/before-asks ]; then
          printf 'sync settings? '
          read -r answer </dev/tty
          [ "$answer" = y ]
        fi
      '';

      # A unit whose start takes a while, so the test can act during the activation.
      slow = {
        systemd.services.slow-start = {
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
            ExecStart = "${pkgs.coreutils}/bin/sleep 6";
          };
        };
      };

      machine = {
        # What the README recommends for a laptop.
        belay = {
          enable = true;
          command.enable = true;
          deploy.enable = false;
          stableSeconds = 0;
          failedUnits = "warn";
          rollbackFailure = "stay";
          boot.protection = "none";
          activationTimeout = 90;
          switch.before.settings.command = [
            "before-step"
            "two words"
          ];
          # Holds the rollback while the test has planted the file.
          hooks.afterRollback.hold.script = "while [ -e /tmp/hold-rollback ]; do sleep 1; done";
        };

        users.users.ops = {
          isNormalUser = true;
          extraGroups = [ "wheel" ];
          password = "ops-sudo-secret";
          # A switch reloads the user manager of every login; `su` ends the last one in the middle.
          linger = true;
        };
        nix.settings.substituters = lib.mkForce [ ];
        system.switch.inhibitors.critical = "a";
        environment.systemPackages = [
          beforeStep
          (pkgs.python3.withPackages (python: [ python.pexpect ]))
        ];

        specialisation = {
          one.configuration = variant "one";
          two.configuration = variant "two";
          slow.configuration = lib.mkMerge [
            (variant "slow")
            slow
          ];
          # Activation exits 4: a unit fails to start.
          broken.configuration.systemd.services.always-fails = {
            wantedBy = [ "multi-user.target" ];
            serviceConfig = {
              Type = "oneshot";
              ExecStart = "${pkgs.coreutils}/bin/false";
            };
          };
          # Its check never passes, so its trial waits until someone or the timer ends it.
          unready.configuration.belay.checks.never.script = "false";
          no-engine.configuration.belay.enable = lib.mkForce false;
          inhibited.configuration.system.switch.inhibitors.critical = lib.mkForce "b";
          init-interface.configuration.system.systemBuilderCommands = lib.mkAfter ''
            echo -n "systemd 0" > $out/init-interface-version
          '';
        };
      };
    in
    mkTest {
      inherit name;
      machine.imports = [
        ../../nix/deploy-options.nix
        machine
      ];
      values.terminal = "${./terminal.py}";
      script = [
        ./switch-common.py
        ./local.py
        script
      ];
    };
}
