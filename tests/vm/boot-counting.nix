# systemd-boot boot counting: the confirmed system becomes the default with tries left, and the
# boot check gates boot-complete.target.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-counting";
  machine = {
    imports = [ (vm.bootMachine { loader = "systemd-boot"; }) ];
    boot.loader.systemd-boot.bootCounting.enable = true;
    # As NixOS mounts it on an installed machine: only root can read it.
    virtualisation.fileSystems."/boot".options = [ "umask=0077" ];
    # Checks that pass only once the boot check no longer holds up multi-user.target.
    belay.checks = {
      booted.unit = "multi-user.target";
      late.unit = "late.service";
    };
    systemd.services.late = {
      wantedBy = [ "multi-user.target" ];
      after = [ "multi-user.target" ];
      serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
    };
  };
  candidates =
    vm.bootCandidates
    // pkgs.lib.genAttrs [ "cut" "cut-again" "waiting" ] (name: {
      # They fail the boot check as `bad` does.
      boot.kernelParams = [
        "belay-test-bad"
        "belay-test-${name}"
      ];
    });
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-counting.py
  ];
}
