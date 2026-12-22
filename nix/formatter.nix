pkgs:
pkgs.treefmt.withConfig {
  runtimeInputs = with pkgs; [
    nixfmt
    rustfmt
    ruff
  ];
  settings = {
    tree-root-file = "flake.nix";
    formatter = {
      nixfmt = {
        command = "nixfmt";
        includes = [ "*.nix" ];
      };
      rustfmt = {
        command = "rustfmt";
        options = [
          "--edition"
          "2024"
        ];
        includes = [ "*.rs" ];
      };
      ruff-check = {
        command = "ruff";
        options = [
          "check"
          "--fix"
        ];
        includes = [ "*.py" ];
        priority = 1;
      };
      ruff-format = {
        command = "ruff";
        options = [ "format" ];
        includes = [ "*.py" ];
        priority = 2;
      };
    };
  };
}
