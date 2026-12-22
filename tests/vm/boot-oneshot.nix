# systemd-boot `LoaderEntryOneShot`: a confirmed kernel change is staged and the next boot tries
# it once.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-oneshot";
  machine = vm.bootMachine { loader = "systemd-boot"; };
  candidates = vm.bootCandidates;
  values = {
    loader = "systemd-boot";
    protection = "oneshot";
    break_arming = "mount -o remount,ro /sys/firmware/efi/efivars";
    mend_arming = "mount -o remount,rw /sys/firmware/efi/efivars";
  };
  script = [
    ./boot-common.py
    ./boot-staged.py
  ];
}
