# GRUB `grub-reboot` on a BIOS VM whose /boot is a plain ext4 partition: the same staging as the
# EFI one-time entries, through GRUB's environment block.
{ pkgs, vm }:
vm.mkTest {
  name = "boot-grub";
  machine = vm.bootMachine {
    loader = "grub";
    efi = false;
  };
  candidates = vm.bootCandidates;
  values = {
    loader = "grub";
    protection = "grub-reboot";
    break_arming = "grub-editenv /boot/grub/grubenv create && chattr +i /boot/grub/grubenv";
    mend_arming = "chattr -i /boot/grub/grubenv";
  };
  script = [
    ./boot-common.py
    ./boot-staged.py
  ];
}
