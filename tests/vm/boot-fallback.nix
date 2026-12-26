# What a failed boot trial falls back to when the boot menu holds only two generations, so the booted
# system may not be in it.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-fallback";
  machine = {
    imports = [ (vm.bootMachine { loader = "systemd-boot"; }) ];
    boot.loader.systemd-boot.configurationLimit = 2;
  };
  candidates = vm.bootCandidates;
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-fallback.py
  ];
}
