# GRUB's installer on a small `/boot` with ext4, which keeps some free blocks from everyone.
{ pkgs, vm }:
vm.mkSpaceTest "grub" {
  grub = {
    enable = true;
    # Writes only its configuration and the kernels; the test VMs name a disk at a stronger priority.
    device = pkgs.lib.mkOverride 5 "nodev";
  };
}
