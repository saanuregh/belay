# Trials on a real systemd: a healthy trial is kept, an unhealthy one is rolled back, an abandoned
# one reverts by its timer, a hung activation by the activation timer, and a failed rollback
# reboots. The candidate systems are specialisations of one VM.
{ pkgs, vm }:
let
  inherit (pkgs) lib;
  coreutils = "${pkgs.coreutils}/bin";

  # Stands in for an app, the long-running unit the trial checks.
  kiosk = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.ExecStart = "${coreutils}/sleep infinity";
  };
  heldBack = kiosk // {
    restartIfChanged = false;
  };

  neverActive = activationTimeout: {
    belay.activationTimeout = lib.mkForce activationTimeout;
    systemd.services.slow-start = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${coreutils}/sleep 1000";
      };
    };
  };

  answer = pkgs.writeShellScript "answer" ''
    status="503 Unavailable"
    if [ -e /run/belay-test/site-ready ]; then status="200 OK"; fi
    printf 'HTTP/1.0 %s\r\nContent-Length: 0\r\n\r\n' "$status"
  '';

  machine = {
    users.users.alice.isNormalUser = true;

    belay = {
      enable = true;
      activationTimeout = 60;
      stableSeconds = 4;
      checks.kiosk.unit = "kiosk-stand-in.service";
      checks.recheck.unit = "recheck-stand-in.service";
      hooks.beforeTrial.snapshot.script = ''
        mkdir -p /run/belay-test
        if [ -e /run/belay-test/fail-hook ]; then
          echo "snapshot failed"
          # Leaves no room for what the worker writes next.
          if [ -e /run/belay-test/fill ]; then cat /dev/zero >/run/belay/fill || true; fi
          exit 1
        fi
        echo ran >>/run/belay-test/before-trial
      '';
      # Holds the confirm while the test has planted the file.
      hooks.afterConfirm.note.script = ''
        mkdir -p /run/belay-test
        while [ -e /run/belay-test/hold-confirm ]; do sleep 1; done
        echo confirmed >>/run/belay-test/after-confirm
      '';
      hooks.afterRollback.note.script = "mkdir -p /run/belay-test; echo rolled-back >>/run/belay-test/after-rollback";
    };

    systemd.services.kiosk-stand-in = kiosk;
    # A running service the switch leaves alone: a new version applies only after a reboot.
    systemd.services.held-back = heldBack;
    # A oneshot check, run again every round: fails as many more runs as the file says, and hangs,
    # deaf to SIGTERM, while the other file exists. Nothing
    # starts it but the trial, because a unit that fails during the switch fails the activation.
    systemd.services.recheck-stand-in = {
      serviceConfig.Type = "oneshot";
      script = ''
        if [ -e /run/recheck-hangs ]; then
          trap "" TERM
          sleep 1000
        fi
        failures=$(cat /run/recheck-failures 2>/dev/null || echo 0)
        if [ "$failures" -gt 0 ]; then
          echo $((failures - 1)) >/run/recheck-failures
          echo "not ready yet"
          exit 1
        fi
        echo "ready, with a warning"
      '';
    };
    # Fails when the test plants the file; the `probe` system replaces it, so a rollback from there
    # restarts it.
    systemd.services.rollback-probe = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${coreutils}/test ! -e /run/belay-test/fail-probe";
      };
    };
    # Makes activation exit 2 when the test plants the file.
    system.activationScripts.belayTestFail = ''
      if [ -e /run/belay-test/fail-activation ]; then
        echo "activation fails on purpose"
        exit 1
      fi
    '';

    specialisation = {
      good.configuration.environment.etc."panel-variant".text = "good";
      broken.configuration = {
        environment.etc."panel-variant".text = "broken";
        systemd.services.always-fails = {
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            Type = "oneshot";
            ExecStart = "${coreutils}/false";
          };
        };
      };
      # Its activation never finishes: the oneshot holds it until the activation timer fires.
      slow.configuration = neverActive 30;
      # The same, with a timer that is far away.
      slow-patient.configuration = neverActive 600;
      # Its snapshot alone takes longer than its activation may.
      slow-hook.configuration.belay = {
        activationTimeout = lib.mkForce 30;
        hooks.beforeTrial.slow.script = "sleep 35";
      };
      # Same kernel, other parameters: applies only after a reboot.
      kernel-params.configuration.boot.kernelParams = [ "belay-test" ];
      held-back.configuration.systemd.services.held-back.environment.VERSION = "new";
      # A brand-new X-RestartIfChanged=false service did not exist at boot, so it is not held back.
      new-held-back.configuration.systemd.services.brand-new-held-back = heldBack;
      initrd.configuration.boot.initrd.systemd.contents."/etc/belay-initrd-test".text = "test";
      # Another kernel-modules tree without compiling a module.
      kernel-modules.configuration.boot.extraModulePackages = [
        (pkgs.runCommand "belay-dummy-module" { } ''
          mkdir -p $out/lib/modules
          echo marker > $out/lib/modules/.belay-test
        '')
      ];
      warn.configuration.belay.failedUnits = lib.mkForce "warn";
      unhealthy.configuration.belay.checks.gone.unit = "belay-test-missing.service";
      # Restarts every 4 seconds; each start looks healthy on its own.
      crashloop.configuration = {
        belay.stableSeconds = lib.mkForce 10;
        belay.checks.crashy.unit = "crashy.service";
        systemd.services.crashy = {
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            ExecStart = "${coreutils}/sleep 3";
            Restart = "always";
            RestartSec = 1;
          };
        };
      };
      # Two checks that do not decide: a service that crashes once the switch is done, and a site on a
      # private socket that answers 503 until the test plants a file.
      optional.configuration = {
        # Runs while the test has planted the file, for longer than a round of `check` waits.
        belay.checks =
          lib.genAttrs [ "hang" "hang-too" ] (_: {
            script = "while [ -e /run/belay-test/check-hangs ]; do sleep 1; done";
            timeout = 1000;
            required = false;
          })
          // {
            crash = {
              unit = "crash-stand-in.service";
              required = false;
            };
            site = {
              url = "http://site/";
              unixSocket = "/run/site/site.sock";
              required = false;
            };
          };
        belay.bootCheck.timeout = 20;
        systemd.services.crash-stand-in = {
          wantedBy = [ "multi-user.target" ];
          script = "sleep 2; exit 1";
        };
        systemd.services.site = {
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            DynamicUser = true;
            RuntimeDirectory = "site";
            RuntimeDirectoryMode = "0700";
            ExecStart = "${lib.getExe pkgs.socat} UNIX-LISTEN:/run/site/site.sock,fork EXEC:${answer}";
          };
        };
      };
      probe.configuration.systemd.services.rollback-probe.serviceConfig.ExecStart =
        lib.mkForce "${coreutils}/true";
    };
  };
in
vm.mkTest {
  name = "trial";
  inherit machine;
  script = [
    ./switch-common.py
    ./trial.py
    ./trial-checks.py
    ./trial-interrupted.py
  ];
}
