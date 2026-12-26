# Every `belay.*` option as one Markdown file, printed from the modules: `nix build .#options-reference`.
{ pkgs, self }:
let
  inherit (pkgs) lib;
  evaluated = lib.evalModules {
    modules = [
      self.nixosModules.default
      { _module.check = false; }
    ];
    specialArgs = { inherit pkgs; };
  };
in
(pkgs.nixosOptionsDoc {
  options = { inherit (evaluated.options) belay; };
  transformOptions = option: option // { declarations = [ ]; };
}).optionsCommonMark
