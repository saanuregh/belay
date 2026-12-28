# Evaluates the NixOS modules without building a system or starting a VM: option defaults, the
# generated belay.json and units, the wrapper, assertions, and that deploy facts never reach the
# toplevel.
{
  nixpkgs,
  self,
  pkgs,
  system,
}:
let
  inherit (nixpkgs) lib;

  base = {
    boot.loader.grub.device = "nodev";
    fileSystems."/" = {
      device = "/dev/null";
      fsType = "ext4";
    };
    system.stateVersion = "26.11";
  };

  eval =
    modules:
    (nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        self.nixosModules.default
        base
      ]
      ++ modules;
    }).config;

  defaults = eval [ ];
  enabled = eval [
    {
      belay = {
        enable = true;
        checks.app.unit = "app.service";
        checks.wan.script = "ping -c1 -W2 192.0.2.1";
        checks.site = {
          url = "http://site/health";
          unixSocket = "/run/site/site.sock";
          required = false;
        };
        hooks.beforeTrial.snapshot.script = "true";
        switch.before.settings.command = [
          "sync-settings"
          "--ask"
        ];
      };
    }
  ];
  withDeploy = eval [
    {
      belay = {
        enable = true;
        checks.app.unit = "app.service";
        checks.wan.script = "ping -c1 -W2 192.0.2.1";
        checks.site = {
          url = "http://site/health";
          unixSocket = "/run/site/site.sock";
          required = false;
        };
        hooks.beforeTrial.snapshot.script = "true";
        switch.before.settings.command = [
          "sync-settings"
          "--ask"
        ];
        deploy = {
          enable = false;
          addresses = [
            "gw.example.net"
            "192.0.2.1"
          ];
          user = "admin";
          tags = [ "edge" ];
          wave = 900;
          buildOn = "target";
          checks.web.command = [
            "curl"
            "-fsS"
            "https://{address}/"
          ];
          restart = {
            when = "never";
            message = "The internet drops for two minutes.";
            timeout = 600;
          };
        };
      };
    }
  ];

  refuses =
    modules:
    !(builtins.tryEval (builtins.deepSeq (eval modules).system.build.toplevel.drvPath true)).success;

  failedAssertions =
    modules: map (a: a.message) (lib.filter (a: !a.assertion) (eval modules).assertions);

  enabledWith = extra: [
    {
      belay = {
        enable = true;
      }
      // extra;
    }
  ];

  engineDefaults = {
    inherit (defaults.belay)
      enable
      activationTimeout
      timeout
      stableSeconds
      failedUnits
      checks
      rollbackFailure
      protocols
      ;
    bootProtection = defaults.belay.boot.protection;
    restartTriggers = defaults.belay.restart.triggers;
    bootCheckTimeout = defaults.belay.bootCheck.timeout;
    shim = defaults.belay.shim;
    hooks = defaults.belay.hooks;
    switchBefore = defaults.belay.switch.before;
  };
  deployDefaults = defaults.belay.deploy;

  wanUnit = enabled.systemd.services.belay-check-wan;
  siteUnit = enabled.systemd.services.belay-check-site;
  hookUnit = enabled.systemd.services.belay-hook-beforeTrial-snapshot;

  expectations = {
    "engine option defaults" =
      engineDefaults == {
        enable = false;
        activationTimeout = 300;
        timeout = 180;
        stableSeconds = 15;
        failedUnits = "fail";
        checks = { };
        rollbackFailure = "reboot";
        protocols = [ 1 ];
        bootProtection = "auto";
        restartTriggers = { };
        bootCheckTimeout = 300;
        shim = {
          enable = false;
          confirm = "self";
        };
        hooks = {
          beforeTrial = { };
          afterConfirm = { };
          afterRollback = { };
        };
        switchBefore = { };
      };
    "deploy option defaults" =
      deployDefaults == {
        enable = true;
        addresses = [ ];
        user = null;
        tags = [ ];
        wave = 0;
        buildOn = "auto";
        checks = { };
        restart = {
          when = "ask";
          message = null;
          timeout = 300;
        };
      };
    "disabled module adds nothing to the system" =
      !(defaults.systemd.services ? belay-boot-check)
      && !(lib.hasInfix "belay" defaults.system.systemBuilderCommands);
    "script check becomes a oneshot unit that nothing starts" =
      wanUnit.serviceConfig.Type == "oneshot"
      && wanUnit.wantedBy == [ ]
      && !wanUnit.restartIfChanged
      && wanUnit.serviceConfig.TimeoutStartSec == "30";
    "host hook becomes a oneshot unit that nothing starts" =
      hookUnit.serviceConfig.Type == "oneshot" && hookUnit.wantedBy == [ ] && !hookUnit.restartIfChanged;
    "unit checks generate no unit" = !(enabled.systemd.services ? belay-check-app);
    "boot check runs on every boot and never restarts on switch" =
      enabled.systemd.services.belay-boot-check.wantedBy == [ "multi-user.target" ]
      && !enabled.systemd.services.belay-boot-check.restartIfChanged;
    "wrapper and belay.json are written into the toplevel" =
      lib.hasInfix "$out/bin/belay-host" enabled.system.systemBuilderCommands
      && lib.hasInfix "$out/belay.json" enabled.system.systemBuilderCommands;
    "a belay.package that has the command too is the command" =
      let
        whole = pkgs.runCommand "whole" { meta.mainProgram = "belay"; } "";
        config = eval (enabledWith {
          package = whole;
        });
      in
      config.belay.command.package == whole;
    "the command is on the system path, or the engine alone" =
      builtins.elem enabled.belay.command.package enabled.environment.systemPackages
      && (
        let
          without = eval (enabledWith {
            command.enable = false;
          });
        in
        builtins.elem without.belay.package without.environment.systemPackages
        && !(builtins.elem without.belay.command.package without.environment.systemPackages)
      );
    "doctor finds the source that the flake's command carries" =
      diagnosed.command == enabled.belay.command.package.BELAY_SOURCE;
    "doctor finds the engine of each host on belay" =
      diagnosed.engines == { box = "${enabled.belay.package}"; };
    "doctor knows whether belay can switch this machine to the flake" =
      map (here: (askedOn here hosts hosts).here) [
        null
        "box"
        "plain"
        "elsewhere"
      ] == [
        "unread"
        "with-command"
        "without-belay"
        "missing"
      ]
      # One that was not selected is not evaluated.
      && (askedOn "broken" (hosts // { broken = throw "evaluated"; }) hosts).here == "unread";
    # The probe of a host follows the installed command's link to the engine.
    "doctor compares the engine that comes with a command of its own" =
      let
        engine = enabled.belay.package.overrideAttrs { pname = "other-engine"; };
        own = {
          inherit pkgs;
          config = eval [
            {
              belay.enable = true;
              belay.command.package = pkgs.belay.override { belay-host = engine; };
            }
          ];
        };
      in
      (askedOn null { box = own; } { box = own; }).engines.box == "${engine}";
    "doctor's inventory is the one of every command" =
      diagnosed.hosts.box.enable && !diagnosed.hosts.plain.enable;
    "deploy facts do not change the toplevel" =
      enabled.system.build.toplevel.drvPath == withDeploy.system.build.toplevel.drvPath;
    "deploy facts evaluate" =
      withDeploy.belay.deploy.addresses == [
        "gw.example.net"
        "192.0.2.1"
      ]
      && withDeploy.belay.deploy.restart.timeout == 600;
    "url check becomes a sandboxed unit that reaches private sockets" =
      siteUnit.serviceConfig.Type == "oneshot"
      && siteUnit.wantedBy == [ ]
      && siteUnit.serviceConfig.CapabilityBoundingSet == [ "CAP_DAC_OVERRIDE" ]
      && lib.hasInfix "--unix-socket /run/site/site.sock" siteUnit.script
      && lib.hasInfix "http://site/health" siteUnit.script
      && builtins.elem pkgs.curl siteUnit.path;
    "refuses a check with both url and script" = refuses (enabledWith {
      checks.x = {
        url = "http://127.0.0.1/";
        script = "true";
      };
    });
    "refuses a unixSocket without a url" = refuses (enabledWith {
      checks.x = {
        unit = "x.service";
        unixSocket = "/run/x.sock";
      };
    });
    "refuses an empty command before a switch" = refuses (enabledWith {
      switch.before.x.command = [ ];
    });
    # `belay.deploy` never enters the toplevel, so evaluate it directly.
    "refuses an empty outside-in check command" =
      !(builtins.tryEval (
        builtins.deepSeq
          (eval (enabledWith {
            deploy.checks.x.command = [ ];
          })).belay.deploy.checks
          true
      )).success;
    "refuses a unit without its suffix" = refuses (enabledWith {
      checks.x.unit = "nginx";
    });
    "refuses a url that is not http" = refuses (enabledWith {
      checks.x.url = "tcp://127.0.0.1:445";
    });
    "refuses a check with both unit and script" = refuses (enabledWith {
      checks.x = {
        unit = "x.service";
        script = "true";
      };
    });
    "refuses a check with neither unit nor script" = refuses (enabledWith {
      checks.x = { };
    });
    "refuses a confirm window under 60 s" = refuses (enabledWith {
      timeout = 30;
    });
    "refuses an activation timeout under 30 s" = refuses (enabledWith {
      activationTimeout = 10;
    });
    "refuses a stable time that no trial can reach" =
      refuses (enabledWith {
        timeout = 60;
        stableSeconds = 60;
      })
      && refuses (enabledWith {
        stableSeconds = 40;
        bootCheck.timeout = 40;
      })
      && !(refuses (enabledWith {
        timeout = 60;
        stableSeconds = 59;
      }));
    "refuses check and hook names that fit no unit name, and says which" =
      let
        messages = failedAssertions (enabledWith {
          checks."my check".script = "true";
          checks."a:b_c.d@e".script = "true";
          # Names no unit of its own.
          checks."any name".unit = "x.service";
          hooks.afterRollback."tell/me".script = "true";
        });
      in
      lib.length messages == 2
      && lib.hasInfix "belay.checks.\"my check\"" (lib.head messages)
      && lib.hasInfix "belay.hooks.afterRollback.\"tell/me\"" (lib.last messages)
      && lib.all (lib.hasInfix "[A-Za-z0-9:_.@\\-]+") messages;
    "refuses remote shim confirm with autoUpgrade" = refuses [
      {
        belay = {
          enable = true;
          shim = {
            enable = true;
            confirm = "remote";
          };
        };
        system.autoUpgrade.enable = true;
      }
    ];
    "refuses counting without systemd-boot boot counting" = refuses (enabledWith {
      boot.protection = "counting";
    });
    "refuses oneshot without systemd-boot" = refuses (enabledWith {
      boot.protection = "oneshot";
    });
    "refuses grub-reboot with GRUB users" = refuses [
      {
        belay = {
          enable = true;
          boot.protection = "grub-reboot";
        };
        boot.loader.grub.users.root.hashedPassword = "x";
      }
    ];
    "refuses kexec with initrd secrets" = refuses [
      {
        belay = {
          enable = true;
          boot.protection = "kexec";
        };
        boot.initrd.secrets."/etc/key" = null;
      }
    ];
    "warns of a systemd-boot menu that cannot hold a new system beside the old one" =
      let
        warned =
          systemdBoot: protection:
          lib.any (lib.hasInfix "configurationLimit = 1")
            (eval [
              {
                belay = {
                  enable = true;
                  boot = { inherit protection; };
                };
                boot.loader = {
                  grub.enable = false;
                  efi.canTouchEfiVariables = true;
                  systemd-boot = {
                    enable = true;
                    configurationLimit = 1;
                  }
                  // systemdBoot;
                };
              }
            ]).warnings;
      in
      warned { } "auto"
      && warned { } "oneshot"
      && !(warned { } "none")
      && warned { bootCounting.enable = true; } "auto"
      && warned { bootCounting.enable = true; } "counting"
      && !(warned {
        bootCounting.enable = true;
        configurationLimit = 2;
      } "auto")
      && !(warned { configurationLimit = 2; } "auto")
      && !(warned { configurationLimit = null; } "auto");
    "accepts grub-reboot on plain GRUB" =
      !(refuses (enabledWith {
        boot.protection = "grub-reboot";
      }));
    "boot check waits for custom efiSysMountPoint" =
      let
        customEsp = eval [
          {
            belay.enable = true;
            boot.loader.efi.efiSysMountPoint = "/esp";
          }
        ];
      in
      builtins.elem "/esp" customEsp.systemd.services.belay-boot-check.unitConfig.RequiresMountsFor;
    "kexec protection puts kexec-tools on the engine PATH" =
      let
        withKexec = eval [
          {
            belay = {
              enable = true;
              boot.protection = "kexec";
            };
            boot.kernelParams = [ "panic=10" ];
          }
        ];
      in
      lib.hasInfix (builtins.unsafeDiscardStringContext "${pkgs.kexec-tools}/bin") (
        builtins.unsafeDiscardStringContext withKexec.system.systemBuilderCommands
      );
  };

  askedOn =
    here:
    import ../../crates/deploy/src/doctor.nix {
      inventory = import ../../crates/deploy/src/inventory.nix;
      sourceId = import ../../crates/deploy/src/source-id.nix;
      inherit here;
      engines = true;
    };
  hosts = {
    box = {
      config = enabled;
      inherit pkgs;
    };
    plain = {
      config = defaults;
      inherit pkgs;
    };
  };
  diagnosed = askedOn null hosts hosts;

  failures = lib.attrNames (lib.filterAttrs (_: ok: !ok) expectations);
  configFile = enabled.system.build.belayConfig;
  customEspConfig =
    (eval [
      {
        belay.enable = true;
        boot.loader.efi.efiSysMountPoint = "/esp";
      }
    ]).system.build.belayConfig;
in
pkgs.runCommand "belay-options" { nativeBuildInputs = [ pkgs.jq ]; } ''
  ${lib.concatMapStrings (f: "echo ${lib.escapeShellArg "FAIL: ${f}"}\n") failures}
  ${lib.optionalString (failures != [ ]) "exit 1"}
  jq -e '
    .version == 1
    and .activationTimeout == 300 and .timeout == 180 and .stableSeconds == 15
    and .failedUnits == "fail" and .rollbackFailure == "reboot" and .bootProtection == "auto"
    and .bootCheckTimeout == 300 and .shimConfirm == "self" and .restartTriggers == {}
    and .bootLoader.efiSysMountPoint == "/boot"
    and (.bootLoader | has("configurationLimit"))
    and .checks == [{"name":"app","required":true,"unit":"app.service"},{"name":"site","required":false,"unit":"belay-check-site.service"},{"name":"wan","required":true,"unit":"belay-check-wan.service"}]
    and .hooks == {"beforeTrial":["belay-hook-beforeTrial-snapshot.service"],"afterConfirm":[],"afterRollback":[]}
    and .switchBefore == [{"name":"settings","command":["sync-settings","--ask"]}]
  ' ${configFile} >/dev/null || { echo "FAIL: belay.json content"; cat ${configFile}; exit 1; }
  jq -e '.bootLoader.efiSysMountPoint == "/esp"' ${customEspConfig} >/dev/null || { echo "FAIL: custom efiSysMountPoint"; cat ${customEspConfig}; exit 1; }
  touch $out
''
