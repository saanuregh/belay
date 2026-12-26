# systemd-boot boot counting: the confirmed system becomes the default with tries left, and the
# boot check gates boot-complete.target.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-counting";
  machine = {
    imports = [ (vm.bootMachine { loader = "systemd-boot"; }) ];
    boot.loader.systemd-boot.bootCounting.enable = true;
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
  candidates = vm.bootCandidates;
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-counting.py
  ];
}
