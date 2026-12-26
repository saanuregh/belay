# The on-host engine: options `belay.*`, the `belay-host` wrapper and `belay.json` in the toplevel,
# generated units for script and URL checks and host hooks, and the boot check.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.belay;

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

  hookPoints = [
    "beforeTrial"
    "afterConfirm"
    "afterRollback"
  ];

  # Unit names without `.service`, as `systemd.services` takes them.
  checkService = name: "belay-check-${name}";
  hookService = point: name: "belay-hook-${point}-${name}";
  checkUnit = name: "${checkService name}.service";
  hookUnit = point: name: "${hookService point name}.service";
  generatedChecks = lib.filterAttrs (_: c: c.unit == null) cfg.checks;
  # What a unit is named after. A check of a unit that exists may have any name.
  namesInUnits = {
    "belay.checks" = lib.attrNames generatedChecks;
  }
  // lib.mapAttrs' (
    point: hooks: lib.nameValuePair "belay.hooks.${point}" (lib.attrNames hooks)
  ) cfg.hooks;

  oneshot = description: s: {
    inherit description;
    inherit (s) path script;
    restartIfChanged = false;
    serviceConfig = {
      Type = "oneshot";
      TimeoutStartSec = toString s.timeout;
    };
  };

  checkOneshot =
    name: c:
    if c.url != null then urlOneshot "belay check ${name}" c else oneshot "belay check ${name}" c;

  # Runs as root for sockets and ports only root may use, so it may do nothing else.
  urlOneshot =
    description: c:
    lib.recursiveUpdate
      (oneshot description {
        path = [ pkgs.curl ];
        # curl ends first and says why.
        timeout = c.timeout + 5;
        script = lib.escapeShellArgs (
          [
            "curl"
            "-fsS"
            "-o"
            "/dev/null"
            "--max-time"
            (toString c.timeout)
          ]
          ++ lib.optionals (c.unixSocket != null) [
            "--unix-socket"
            c.unixSocket
          ]
          ++ [ c.url ]
        );
      })
      {
        serviceConfig = {
          CapabilityBoundingSet = [ "CAP_DAC_OVERRIDE" ];
          NoNewPrivileges = true;
          PrivateDevices = true;
          ProtectSystem = "strict";
          ProtectHome = "read-only";
          RestrictAddressFamilies = [
            "AF_INET"
            "AF_INET6"
            "AF_UNIX"
          ];
        };
      };

  systemdBoot = config.boot.loader.systemd-boot;
  limine = config.boot.loader.limine;
  countingEnabled = systemdBoot.enable && (systemdBoot.bootCounting.enable or false);
  canTouchEfi = config.boot.loader.efi.canTouchEfiVariables;
  # The loader `switch-to-configuration boot` installs; the engine adds what it finds at run time.
  bootLoader = {
    kind =
      if systemdBoot.enable then
        "systemd-boot"
      else if limine.enable or false then
        "limine"
      else if config.boot.loader.grub.enable then
        "grub"
      else if config.boot.loader.generic-extlinux-compatible.enable then
        "extlinux"
      else
        "other";
    counting = countingEnabled;
    efiVariables = canTouchEfi && (!(limine.enable or false) || limine.efiSupport);
    efiSysMountPoint = config.boot.loader.efi.efiSysMountPoint;
    configurationLimit = if systemdBoot.enable then systemdBoot.configurationLimit else null;
  };
  # Marking an entry good or bad needs the boot partition. systemd looks for one typed as an EFI
  # system partition unless told where it is, and NixOS's installer tells `bootctl` the same way.
  bootPartition.SYSTEMD_ESP_PATH = config.boot.loader.efi.efiSysMountPoint;
  usesCounting =
    cfg.boot.protection == "counting" || (cfg.boot.protection == "auto" && countingEnabled);
  watchdogSet = (config.systemd.settings.Manager.RuntimeWatchdogSec or null) != null;
  panicSet = lib.any (p: lib.hasPrefix "panic=" p) config.boot.kernelParams;

  configValue = {
    version = 1;
    inherit (cfg)
      activationTimeout
      timeout
      stableSeconds
      failedUnits
      rollbackFailure
      ;
    checks = lib.mapAttrsToList (name: c: {
      inherit name;
      inherit (c) required;
      unit = if c.unit != null then c.unit else checkUnit name;
    }) cfg.checks;
    hooks = lib.genAttrs hookPoints (
      point: lib.mapAttrsToList (name: _: hookUnit point name) cfg.hooks.${point}
    );
    bootProtection = cfg.boot.protection;
    restartTriggers = cfg.restart.triggers;
    bootCheckTimeout = cfg.bootCheck.timeout;
    shimConfirm = cfg.shim.confirm;
    switchBefore = lib.mapAttrsToList (name: step: {
      inherit name;
      inherit (step) command;
    }) cfg.switch.before;
    inherit bootLoader;
  };
  configFile = pkgs.writeText "belay.json" (builtins.toJSON configValue);
  # The engine runs systemctl, systemd-run, journalctl and nix-env of the system it belongs to,
  # plus kexec when kexec boot protection is chosen.
  enginePath = lib.makeBinPath (
    [
      config.systemd.package
      config.nix.package
    ]
    ++ lib.optional (cfg.boot.protection == "kexec") pkgs.kexec-tools
  );
in
{
  options.belay = {
    enable = lib.mkEnableOption "trial activations guarded by belay, and deploys with the belay command";

    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ./package-host.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage <belay>/nix/package-host.nix { }";
      description = "The package that provides the engine, `belay-host`.";
    };

    command = {
      enable = mkOption {
        type = types.bool;
        default = true;
        description = ''
          Whether to install the `belay` command, for `belay switch`, `belay status` and the rest on
          this machine. A host that is only deployed to can do without: then a belay update that
          changes only the command gives it no new system.
        '';
      };
      package = mkOption {
        type = types.package;
        default = pkgs.callPackage ./package.nix { belay-host = cfg.package; };
        defaultText = lib.literalExpression "pkgs.callPackage <belay>/nix/package.nix { belay-host = config.belay.package; }";
        description = "The package that provides the `belay` command.";
      };
    };

    activationTimeout = mkOption {
      type = types.int;
      default = 300;
      description = ''
        Seconds the activation may take. A rollback timer armed before the switch fires after
        this long if activation has not finished. The time counts from the end of the `beforeTrial`
        hooks.
      '';
    };

    timeout = mkOption {
      type = types.int;
      default = 180;
      description = ''
        Seconds after activation in which the trial must be confirmed. Otherwise the host rolls
        back by itself. At least 60.
      '';
    };

    stableSeconds = mkOption {
      type = types.ints.unsigned;
      default = 15;
      description = ''
        Seconds every check must keep passing, with no unit restarts, before the trial counts as
        healthy.
      '';
    };

    failedUnits = mkOption {
      type = types.enum [
        "fail"
        "warn"
      ];
      default = "fail";
      description = ''
        What a unit that enters the failed state during the trial does: fail the trial or only
        warn. Units that were failed before the trial are always warnings. Login sessions
        (`session-*.scope`) and the units of checks with `required = false` never count.
      '';
    };

    checks = mkOption {
      type = types.attrsOf checkType;
      default = { };
      example = lib.literalExpression ''
        {
          app.unit = "app.service";
          http.url = "http://127.0.0.1:8080/health";
        }
      '';
      description = "Health checks run on the host. Each sets exactly one of `unit`, `script` or `url`.";
    };

    hooks = lib.genAttrs hookPoints (
      point:
      mkOption {
        type = types.attrsOf hookType;
        default = { };
        description =
          {
            beforeTrial = "Scripts run before activation, e.g. a snapshot. A failure refuses the trial.";
            afterConfirm = "Scripts run after a trial is confirmed. A failure is a warning.";
            afterRollback = "Scripts run after a rollback. A failure marks the rollback as not clean.";
          }
          .${point};
      }
    );

    rollbackFailure = mkOption {
      type = types.enum [
        "reboot"
        "stay"
      ];
      default = "reboot";
      description = ''
        What happens when the rollback itself cannot activate the old system: reboot once into the
        boot default, which is still the old system during a trial, or stay and report.
      '';
    };

    boot.protection = mkOption {
      type = types.enum [
        "auto"
        "counting"
        "oneshot"
        "grub-reboot"
        "kexec"
        "none"
      ];
      default = "auto";
      description = ''
        How a restart into a new kernel, initrd or other boot input is protected. `auto` picks
        systemd-boot boot counting, then a one-time entry (systemd-boot or Limine through
        `LoaderEntryOneShot`, GRUB through `grub-reboot`), and otherwise `none`, on the host at run
        time. `kexec` is only used when chosen.
      '';
    };

    restart.triggers = mkOption {
      type = types.attrsOf types.str;
      default = { };
      example = {
        firmware = "2026-12";
      };
      description = "Values whose change makes a restart needed, like `system.switch.inhibitors`.";
    };

    bootCheck.timeout = mkOption {
      type = types.ints.positive;
      default = 300;
      description = ''
        Seconds after boot in which the required checks must pass. The deploy command waits as long
        for the other checks once it kept a new system.
      '';
    };

    switch.before = mkOption {
      type = types.attrsOf (
        types.submodule {
          options.command = mkOption {
            type = types.nonEmptyListOf types.str;
            example = [
              "sync-settings"
              "--ask"
            ];
            description = "The program, found on the caller's PATH, and its arguments.";
          };
        }
      );
      default = { };
      description = ''
        Commands `belay switch` runs on this machine before it evaluates the new system, and
        `belay rollback` before it goes back, in name order. They run as the calling user, on the
        terminal and in the flake's folder. A failure stops the switch. The running system's
        commands are used.
      '';
    };

    shim = {
      enable = lib.mkEnableOption ''
        replacing `bin/switch-to-configuration` with belay, so `switch` and `test` from any tool
        (nixos-rebuild, nh, colmena, clan, comin, system.autoUpgrade) become trials
      '';
      confirm = mkOption {
        type = types.enum [
          "self"
          "remote"
        ];
        default = "self";
        description = ''
          Who confirms a trial started through the shim: the host once healthy, or someone who
          runs the printed `belay-host confirm` command over a new SSH connection. With `remote`,
          the calling tool reports success while the confirm window is still open.
        '';
      };
    };

    protocols = mkOption {
      type = types.listOf types.int;
      default = [ 1 ];
      readOnly = true;
      description = "Protocol versions this engine speaks; the belay command checks them before a run.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions =
      lib.mapAttrsToList (name: c: {
        assertion =
          lib.count (value: value != null) [
            c.unit
            c.script
            c.url
          ] == 1;
        message = "belay.checks.${name} must set exactly one of `unit`, `script` or `url`.";
      }) cfg.checks
      ++ lib.mapAttrsToList (name: c: {
        assertion = c.unixSocket == null || c.url != null;
        message = "belay.checks.${name}.unixSocket needs `url`.";
      }) cfg.checks
      ++ lib.concatLists (
        lib.mapAttrsToList (
          option:
          map (name: {
            assertion = builtins.match "[A-Za-z0-9:_.@\\-]+" name != null;
            message = "${option}.\"${name}\" has a name that cannot be part of a systemd unit's name; it must match [A-Za-z0-9:_.@\\-]+.";
          })
        ) namesInUnits
      )
      ++ [
        {
          assertion = cfg.timeout >= 60;
          message = "belay.timeout must be at least 60 seconds.";
        }
        {
          assertion = cfg.stableSeconds < cfg.timeout;
          message = "belay.stableSeconds (${toString cfg.stableSeconds}) must be less than belay.timeout (${toString cfg.timeout}); otherwise the host rolls back every trial before it counts as healthy.";
        }
        {
          assertion = cfg.stableSeconds < cfg.bootCheck.timeout;
          message = "belay.stableSeconds (${toString cfg.stableSeconds}) must be less than belay.bootCheck.timeout (${toString cfg.bootCheck.timeout}); otherwise every boot check fails and no new kernel is ever kept.";
        }
        {
          assertion = cfg.activationTimeout >= 30;
          message = "belay.activationTimeout must be at least 30 seconds.";
        }
        {
          assertion = !(cfg.shim.enable && cfg.shim.confirm == "remote" && config.system.autoUpgrade.enable);
          message = "belay.shim.confirm = \"remote\" would roll back every system.autoUpgrade run, because nobody confirms it.";
        }
        {
          assertion = cfg.boot.protection != "counting" || countingEnabled;
          message = "belay.boot.protection = \"counting\" needs boot.loader.systemd-boot.bootCounting.enable.";
        }
        {
          assertion =
            cfg.boot.protection != "oneshot"
            || (
              lib.elem bootLoader.kind [
                "systemd-boot"
                "limine"
              ]
              && bootLoader.efiVariables
            );
          message = "belay.boot.protection = \"oneshot\" needs systemd-boot, or Limine with efiSupport, and boot.loader.efi.canTouchEfiVariables.";
        }
        {
          assertion =
            cfg.boot.protection != "grub-reboot"
            || (config.boot.loader.grub.enable && config.boot.loader.grub.users == { });
          message = "belay.boot.protection = \"grub-reboot\" needs GRUB without boot.loader.grub.users (a one-time entry would stop at a password prompt).";
        }
        {
          assertion = cfg.boot.protection != "kexec" || config.boot.initrd.secrets == { };
          message = "belay.boot.protection = \"kexec\" cannot load initrd secrets, which are only added when the boot loader is installed.";
        }
        {
          assertion = !cfg.shim.enable || config.system.switch.enable;
          message = "belay.shim.enable needs system.switch.enable.";
        }
      ];

    warnings = lib.optional (cfg.boot.protection == "kexec" && !watchdogSet && !panicSet) ''
      belay.boot.protection = "kexec" without systemd.settings.Manager.RuntimeWatchdogSec or a
      panic= kernel parameter: a new kernel that hangs keeps the host down until someone resets it.
    '';

    # The command's package has the engine beside it.
    environment.systemPackages = [ (if cfg.command.enable then cfg.command.package else cfg.package) ];

    # Trials keep their state in /run/belay, so a reboot forgets them; staged systems live in
    # /var/lib/belay.
    systemd.tmpfiles.rules = [
      "d /run/belay 0755 root root -"
      "d /var/lib/belay 0755 root root -"
    ];

    systemd.services =
      lib.mapAttrs' (name: c: lib.nameValuePair (checkService name) (checkOneshot name c)) generatedChecks
      // lib.foldl' (
        acc: point:
        acc
        // lib.mapAttrs' (
          name: h: lib.nameValuePair (hookService point name) (oneshot "belay ${point} hook ${name}" h)
        ) cfg.hooks.${point}
      ) { } hookPoints
      // {
        # Judges the system this boot started, with that system's engine and settings.
        belay-boot-check = {
          description = "belay boot check";
          wantedBy = [ "multi-user.target" ];
          restartIfChanged = false;
          # The default dependencies without the one that makes multi-user.target wait for this unit:
          # a check may need that target, or a unit ordered after it. This unit does not wait for the
          # target either, so a boot that never reaches it is still judged.
          requires = [ "sysinit.target" ];
          after = [
            "sysinit.target"
            "basic.target"
          ];
          conflicts = [ "shutdown.target" ];
          before = [ "shutdown.target" ] ++ lib.optional usesCounting "boot-complete.target";
          unitConfig = {
            DefaultDependencies = false;
            RequiresMountsFor = lib.unique [
              "/boot"
              config.boot.loader.efi.efiSysMountPoint
            ];
            # A switch that adds belay starts the unit, but the booted system has no engine yet.
            ConditionPathExists = "/run/booted-system/bin/belay-host";
          };
          serviceConfig = {
            Type = "oneshot";
            # Stays active, so a switch that restarts multi-user.target does not run it again.
            RemainAfterExit = true;
            ExecStart = "/run/booted-system/bin/belay-host boot-check";
            TimeoutStartSec = toString (cfg.bootCheck.timeout + 300);
          };
        }
        // lib.optionalAttrs usesCounting {
          requiredBy = [ "boot-complete.target" ];
          environment = bootPartition;
        };
      }
      // lib.optionalAttrs usesCounting {
        systemd-bless-boot.environment = bootPartition;
      };

    system.build.belayConfig = configFile;

    # The shim: the real program becomes `switch-to-configuration-direct`, the only bypass. The
    # engine passes its PATH in BELAY_ENGINE_PATH, so an action passed through to the real program
    # sees the caller's environment unchanged.
    system.activatableSystemBuilderCommands = lib.mkIf cfg.shim.enable (
      lib.mkAfter ''
        if [ ! -e $out/bin/switch-to-configuration ]; then
          echo "belay.shim.enable: $out/bin/switch-to-configuration is missing" >&2
          exit 1
        fi
        mv $out/bin/switch-to-configuration $out/bin/switch-to-configuration-direct
        cat > $out/bin/switch-to-configuration <<EOF
        #!${pkgs.runtimeShell}
        export BELAY_TOPLEVEL=''${!toplevelVar}
        export BELAY_ENGINE_PATH=${enginePath}
        exec ${cfg.package}/bin/belay-host shim "\$@"
        EOF
        chmod +x $out/bin/switch-to-configuration
      ''
    );

    system.systemBuilderCommands = lib.mkAfter ''
      ln -s ${configFile} $out/belay.json
      mkdir -p $out/bin
      cat > $out/bin/belay-host <<EOF
      #!${pkgs.runtimeShell}
      export BELAY_TOPLEVEL=$out
      export PATH=${enginePath}\''${PATH:+:\$PATH}
      exec ${cfg.package}/bin/belay-host "\$@"
      EOF
      chmod +x $out/bin/belay-host
    '';
  };
}
