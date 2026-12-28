# extlinux's installer on a small `/boot`.
{ pkgs, vm }: vm.mkSpaceTest "extlinux" { generic-extlinux-compatible.enable = true; }
