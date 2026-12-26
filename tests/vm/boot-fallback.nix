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
  };
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-fallback.py
  ];
}
