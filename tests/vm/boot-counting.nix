# systemd-boot boot counting: the confirmed system becomes the default with tries left, and the
# boot check gates boot-complete.target.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-counting";
  machine = {
    imports = [ (vm.bootMachine { loader = "systemd-boot"; }) ];
    boot.loader.systemd-boot.bootCounting.enable = true;
  };
  candidates = vm.bootCandidates;
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-counting.py
  ];
}
