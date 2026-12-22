# No boot protection: the first deploy that adds belay, `auto` on systemd-boot without writable
# EFI variables, and `none` chosen.
{ pkgs, vm }:
let
  inherit (pkgs) lib;
in
vm.mkTest {
  name = "boot-none";
  machine = {
    imports = [ (vm.bootMachine { loader = "systemd-boot"; }) ];
    boot.loader.efi.canTouchEfiVariables = false;
    # The machine runs without belay; the candidates add it.
    belay.enable = false;
  };
  candidates = {
    adopt = {
      belay.enable = lib.mkForce true;
      boot.kernelParams = [ "belay-test-adopt" ];
    };
    plain = {
      belay.enable = lib.mkForce true;
      belay.boot.protection = "none";
      boot.kernelParams = [ "belay-test-plain" ];
    };
  };
  values.loader = "systemd-boot";
  script = [
    ./boot-common.py
    ./boot-none.py
  ];
}
