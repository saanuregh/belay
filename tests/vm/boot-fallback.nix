# What a failed boot trial falls back to when the boot menu holds only two generations, so the booted
# system may not be in it.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-fallback";
  machine = {
    imports = [ (vm.bootMachine { loader = "systemd-boot"; }) ];
    boot.loader.systemd-boot.configurationLimit = 2;
  };
  candidates = vm.bootCandidates // {
    # Another kernel command line, and a check that fails while the system runs.
    rejected = {
      boot.kernelParams = [ "belay-test-rejected" ];
      belay.checks.gone.unit = "belay-test-missing.service";
    };
    # The boot inputs of `good`, but its installer leaves another system the default.
    misled = {
      boot.kernelParams = [ "belay-test-good" ];
      environment.etc."belay-test-config".text = "misled";
      boot.loader.systemd-boot.extraInstallCommands = ''
        cd /boot/loader
        default=$(${pkgs.gnused}/bin/sed -n 's/^default //p' loader.conf)
        for entry in entries/nixos-*; do
          [ "''${entry#entries/}" = "$default" ] || other=''${entry#entries/}
        done
        ${pkgs.gnused}/bin/sed -i "s/^default .*/default $other/" loader.conf
      '';
    };
    counted.boot = {
      kernelParams = [ "belay-test-counted" ];
      loader.systemd-boot.bootCounting.enable = true;
    };
    counted-too.boot = {
      kernelParams = [ "belay-test-counted-too" ];
      loader.systemd-boot.bootCounting.enable = true;
    };
  };
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-fallback.py
  ];
}
