# Evaluates every ```nix module block in README.md and docs/*.md as a NixOS module beside belay's,
# down to the toplevel's drvPath, so the documentation cannot drift from the options.
{
  nixpkgs,
  self,
  pkgs,
  system,
}:
let
  inherit (nixpkgs) lib;

  documents = [
    ../../README.md
  ]
  ++ map (name: ../../docs + "/${name}") (
    builtins.attrNames (
      lib.filterAttrs (name: _: lib.hasSuffix ".md" name) (builtins.readDir ../../docs)
    )
  );

  # The text of each block that opens with "```nix module".
  blocks =
    document:
    map (part: builtins.head (lib.splitString "\n```" part)) (
      builtins.tail (lib.splitString "```nix module\n" (builtins.readFile document))
    );

  snippets = lib.concatMap (
    document:
    lib.imap1 (index: text: {
      name = "${baseNameOf document}-${toString index}";
      module = import (builtins.toFile "snippet.nix" text);
    }) (blocks document)
  ) documents;

  base = {
    boot.loader.grub.device = "nodev";
    fileSystems."/" = {
      device = "/dev/null";
      fsType = "ext4";
    };
    system.stateVersion = "26.11";
  };

  drvPath =
    snippet:
    (nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        self.nixosModules.default
        base
        snippet.module
      ];
    }).config.system.build.toplevel.drvPath;

  evaluated = map (
    snippet: "${snippet.name} ${builtins.unsafeDiscardStringContext (drvPath snippet)}"
  ) snippets;
in
assert lib.assertMsg (snippets != [ ]) "no ```nix module blocks found in the documentation";
pkgs.runCommand "belay-doc-snippets" { } ''
  cat > $out <<'EOF'
  ${lib.concatStringsSep "\n" evaluated}
  EOF
''
