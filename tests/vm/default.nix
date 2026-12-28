# NixOS VM tests: every `<area>.nix` here except this file, lib.nix and trial-machine.nix is the check `vm-<area>`.
{
  nixpkgs,
  self,
  pkgs,
}:
let
  inherit (nixpkgs) lib;
  vm = import ./lib.nix { inherit pkgs self; };
  areas = lib.mapAttrsToList (file: _: lib.removeSuffix ".nix" file) (
    lib.filterAttrs (
      file: kind:
      kind == "regular"
      && lib.hasSuffix ".nix" file
      && !(builtins.elem file [
        "default.nix"
        "lib.nix"
        "trial-machine.nix"
      ])
    ) (builtins.readDir ./.)
  );
in
lib.listToAttrs (
  map (area: lib.nameValuePair "vm-${area}" (import ./${area}.nix { inherit pkgs vm; })) areas
)
