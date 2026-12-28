# The deploy command against real hosts: a deployer VM deploys two target VMs over SSH as a sudo
# user whose passwords come from a `passwordCommand`, wave by wave. Each target's new system is its
# `next` specialisation; the deployer reads the hosts from a file standing in for
# `nixosConfigurations`, which names the real toplevels and the real `belay.deploy` values.
{ pkgs, vm }:
let
  inherit (pkgs) lib;
  keys = import (pkgs.path + "/nixos/tests/ssh-keys.nix") pkgs;

  # Throwaway passwords of throwaway VMs; the test asserts that none reaches argv or a log.
  passwords = {
    alpha = "alpha-sudo-secret";
    beta = "beta-sudo-secret";
    gamma = "gamma-sudo-secret";
  };

  # Every exec with its arguments, so the test can look for a password in any argv.
  audit = {
    security.audit = {
      enable = true;
      backlogLimit = 8192;
      rules = [ "-a exit,always -F arch=b64 -S execve" ];
    };
    security.auditd.enable = true;
  };

  target = name: wave: {
    imports = [
      ../../nix/engine.nix
      ../../nix/deploy-options.nix
      vm.lean
      audit
    ];
    system.stateVersion = "26.11";
    # The VM boots its kernel directly; `switch-to-configuration boot` then installs no loader.
    boot.loader.grub.enable = false;
    # The boot check runs at every boot and has its own tests; here it would only add a failed unit.
    systemd.services.belay-boot-check.enable = false;
    services.openssh.enable = true;
    users.users.ops = {
      isNormalUser = true;
      extraGroups = [ "wheel" ];
      password = passwords.${name};
      openssh.authorizedKeys.keys = [ keys.snakeOilPublicKey ];
    };
    # The deployer builds and copies as `ops`; root only through sudo.
    nix.settings.trusted-users = [ "ops" ];

    belay = {
      enable = true;
      timeout = 60;
      stableSeconds = 2;
      checks.app.unit = "app.service";
      # Does not decide: the deploy keeps the system, waits and warns until the test plants the file.
      checks.extra = {
        script = "test -e /run/belay-test-extra || { echo 'no extra'; exit 1; }";
        required = false;
      };
      bootCheck.timeout = 6;
      deploy = {
        user = "ops";
        inherit wave;
        checks.outside.command = [
          "/etc/belay-test/outside"
          "{host}"
          "{address}"
        ];
        restart.when = "never";
      };
    };

    # Stands in for the host's app, the long-running unit the trial checks.
    systemd.services.app = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
    };

    specialisation.next.configuration.environment.etc."belay-variant".text = "next";
  };

  # A target that boots through systemd-boot with writable EFI variables, so a kernel change is
  # staged behind a one-time entry; its `next` system has other kernel parameters.
  staged = {
    imports = [ (target "gamma" 0) ];
    virtualisation = {
      useBootLoader = true;
      useEFIBoot = true;
    };
    boot.loader = {
      timeout = 0;
      systemd-boot.enable = true;
      efi.canTouchEfiVariables = true;
    };
    system.switch.enable = true;
    # Keeps the machine ID across reboots.
    environment.etc."machine-id".text = "1234567890abcdef1234567890abcdef\n";
    systemd.services.belay-boot-check.enable = lib.mkForce true;
    belay.bootCheck.timeout = lib.mkForce 60;
    # Its other check passes, also after a reboot.
    systemd.tmpfiles.rules = [ "f /run/belay-test-extra" ];
    specialisation.next.configuration.boot.kernelParams = [ "belay-test-next" ];
  };

  # Fails while the test has planted /tmp/fail-<host> on the deployer; records each run.
  outside = pkgs.writeShellScript "belay-test-outside" ''
    echo "$1" >>/tmp/belay-checks
    if [ -e "/tmp/fail-$1" ]; then
      echo "$1 does not answer from outside" >&2
      exit 1
    fi
  '';

  passwordCommand = pkgs.writeShellScript "belay-test-passwords" ''
    names=$(cat)
    printf '%s\n' "$names" >>/tmp/password-command-calls
    echo ---- >>/tmp/password-command-calls
    for name in $names; do
      case "$name" in
        ${lib.concatStrings (
          lib.mapAttrsToList (host: password: "${host}) echo '${host}=${password}' ;;\n") passwords
        )}
      esac
    done
  '';

  settings = import ../../nix/mk-settings.nix {
    inherit pkgs;
    settings.sudo.passwordCommand = [ "${passwordCommand}" ];
  };

  # Stands in for `nixosConfigurations`: only what the deploy command reads. Naming the toplevel
  # puts it in the deployer's store.
  hostsFile =
    nodes:
    pkgs.writeText "belay-test-hosts.json" (
      builtins.toJSON (
        lib.mapAttrs
          (_: node: {
            config = {
              belay = {
                inherit (node.belay) enable deploy protocols;
                bootCheck.timeout = node.belay.bootCheck.timeout;
                checks = lib.mapAttrs (_: check: { inherit (check) required; }) node.belay.checks;
              };
            };
            # Not `outPath`: `toJSON` would turn the set into that string. The derivation is
            # only a name here (see `builtNix`); the output is in the deployer's store.
            toplevel = {
              drv = builtins.unsafeDiscardStringContext node.specialisation.next.configuration.system.build.toplevel.drvPath;
              out = node.specialisation.next.configuration.system.build.toplevel.outPath;
            };
            pkgs.stdenv.hostPlatform.system = pkgs.stdenv.hostPlatform.system;
          })
          {
            inherit (nodes) alpha beta gamma;
          }
      )
    );

  # A system's derivation closure holds every source it is built from, which a test VM cannot
  # hold, so the deployer's `nix build` of a toplevel only prints the output already in its
  # store, and that of the settings only makes its link. Every other `nix` call, the copy to the targets included, is the real one.
  builtNix =
    nodes:
    lib.hiPrio (
      pkgs.writeShellScriptBin "nix" ''
        if [ "$3" = build ]; then
          for word in "$@"; do
            case "$word" in
              ${lib.concatMapStrings
                (
                  name:
                  let
                    toplevel = nodes.${name}.specialisation.next.configuration.system.build.toplevel;
                  in
                  "${builtins.unsafeDiscardStringContext toplevel.drvPath}^out) echo ${toplevel} ;;\n"
                )
                [
                  "alpha"
                  "beta"
                  "gamma"
                ]
              }
              "${builtins.unsafeDiscardStringContext settings.drvPath}^out") ln -s ${settings} "$6" ;;
              *^out) echo "test nix: unexpected build of $word" >&2; exit 1 ;;
            esac
          done
          exit 0
        fi
        exec ${pkgs.nix}/bin/nix "$@"
      ''
    );
in
pkgs.testers.runNixOSTest {
  name = "belay-deploy";
  nodes = {
    alpha = target "alpha" 0;
    beta = target "beta" 1;
    gamma = staged;
    deployer =
      { nodes, ... }:
      {
        imports = [ audit ];
        networking.dhcpcd.enable = false;
        system.stateVersion = "26.11";
        environment.systemPackages = [
          pkgs.belay
          (builtNix nodes)
        ];
        environment.etc = {
          "belay-test/outside".source = outside;
          "belay-test/hosts.json".source = hostsFile nodes;
          "belay-test/hosts.nix".text = ''
            let
              hosts = builtins.fromJSON (
                builtins.unsafeDiscardStringContext (builtins.readFile /etc/belay-test/hosts.json)
              );
              all = builtins.mapAttrs (
                _: host:
                host
                // {
                  config = host.config // {
                    system.build.toplevel = {
                      drvPath = host.toplevel.drv;
                      outPath = host.toplevel.out;
                    };
                  };
                }
              ) hosts;
            in
            {
              belaySettings.${pkgs.stdenv.hostPlatform.system} = {
                value = builtins.fromJSON (
                  builtins.unsafeDiscardStringContext (builtins.readFile ${settings})
                );
                drvPath = "${builtins.unsafeDiscardStringContext settings.drvPath}";
              };
              # The two direct-boot targets, and the one with boot protection on its own.
              hosts = removeAttrs all [ "gamma" ];
              staged = {
                inherit (all) gamma;
              };
            }
          '';
        };
        # Throwaway VMs: the targets' host keys are new on every run.
        programs.ssh.extraConfig = ''
          StrictHostKeyChecking no
          UserKnownHostsFile /dev/null
          LogLevel ERROR
        '';
        nix.settings.substituters = lib.mkForce [ ];
        virtualisation = {
          memorySize = 2048;
          cores = 2;
        };
      };
  };
  testScript = ''
    values = __import__("json").loads(${
      builtins.toJSON (
        builtins.toJSON {
          inherit passwords;
          privateKey = keys.snakeOilPrivateKey;
        }
      )
    })
  ''
  + builtins.readFile ./deploy.py;
}
