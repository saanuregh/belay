# Limine honours `LoaderEntryOneShot` (12.7.0 and later, UEFI): the same staging as systemd-boot.
{ pkgs, vm }:
let
  oneshotVar = "/sys/firmware/efi/efivars/LoaderEntryOneShot-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
in
vm.mkTest {
  name = "boot-limine";
  machine = vm.bootMachine { loader = "limine"; };
  candidates = vm.bootCandidates;
  values = {
    loader = "limine";
    protection = "oneshot";
    # Limine's installer writes EFI variables too, so only the one-time entry is made read-only.
    break_arming = "bootctl set-oneshot belay-test && touch /run/belay-test-var && mount -o bind,ro /run/belay-test-var ${oneshotVar}";
    mend_arming = "umount ${oneshotVar} && bootctl set-oneshot ''";
  };
  script = [
    ./boot-common.py
    ./boot-staged.py
  ];
}
