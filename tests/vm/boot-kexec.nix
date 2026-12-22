# kexec: the restart loads the staged system's kernel; nothing on disk changes until its boot
# check passes.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-kexec";
  machine = {
    imports = [ (vm.bootMachine { loader = "systemd-boot"; }) ];
    boot.loader.efi.canTouchEfiVariables = false;
    boot.kernelParams = [ "panic=10" ];
    belay.boot.protection = "kexec";
  };
  candidates = vm.bootCandidates;
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-kexec.py
  ];
}
