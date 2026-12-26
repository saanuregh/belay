{
  description = "belay — safety-first deploys for NixOS hosts you can't afford to lose";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = lib.genAttrs systems;
      overlay = final: _prev: {
        belay = final.callPackage ./nix/package.nix { };
        belay-host = final.callPackage ./nix/package-host.nix { };
      };
      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ overlay ];
        };
      engineModule = ./nix/engine.nix;
      deployModule = ./nix/deploy-options.nix;
    in
    {
      overlays.default = overlay;

      nixosModules = {
        engine = engineModule;
        deploy = deployModule;
        default = {
          imports = [
            engineModule
            deployModule
          ];
        };
      };

      lib = {
        mkSettings = import ./nix/mk-settings.nix;
        fakeHosts = import ./nix/fake-hosts.nix;
      };

      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          default = pkgs.belay;
          belay = pkgs.belay;
          belay-host = pkgs.belay-host;
          options-reference = import ./nix/options-reference.nix { inherit pkgs self; };
        }
      );

      formatter = forAllSystems (system: import ./nix/formatter.nix (pkgsFor system));

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          default = pkgs.mkShell {
            packages = [
              pkgs.cargo
              pkgs.rustc
              pkgs.clippy
              pkgs.rustfmt
              pkgs.nixfmt
              pkgs.ruff
              pkgs.shellcheck
              pkgs.python3
              pkgs.jq
              pkgs.cargo-audit
            ];
          };
        }
      );

      checks = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          package = pkgs.belay;
          # Unit tests and clippy, offline against the package's vendored crates; the tests read
          # tests/fixtures.
          cargo-test = pkgs.belay.overrideAttrs (old: {
            pname = "belay-cargo-test";
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates
                ./tests/fixtures
              ];
            };
            cargoBuildFlags = [ ];
            postInstall = "";
            nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.clippy ];
            buildPhase = ''
              runHook preBuild
              cargo clippy --offline --workspace --all-targets -- -D warnings
              runHook postBuild
            '';
            doCheck = true;
            checkPhase = ''
              runHook preCheck
              cargo test --offline --workspace
              runHook postCheck
            '';
            installPhase = "touch $out";
            doInstallCheck = false;
          });
          options = import ./tests/eval/options.nix {
            inherit
              nixpkgs
              self
              pkgs
              system
              ;
          };
          settings = import ./tests/eval/settings.nix { inherit self pkgs; };
          doc-snippets = import ./tests/eval/doc-snippets.nix {
            inherit
              nixpkgs
              self
              pkgs
              system
              ;
          };
          # The rollback script's template, read as the engine assembles it.
          shellcheck = pkgs.runCommand "belay-shellcheck" { } ''
            ${lib.getExe pkgs.shellcheck} ${./crates/host/src/rollback.sh}
            touch $out
          '';
          fmt = pkgs.runCommand "belay-fmt" { } ''
            cp -r ${self} "$TMPDIR/src"
            chmod -R u+w "$TMPDIR/src"
            cd "$TMPDIR/src"
            ${lib.getExe self.formatter.${system}} --no-cache --fail-on-change
            touch $out
          '';
        }
        # VM tests (`vm-<area>`) and the deploy command's end-to-end tests (`e2e`), each folder
        # returning an attribute set of checks.
        // import ./tests/vm { inherit nixpkgs self pkgs; }
        // import ./tests/e2e { inherit nixpkgs self pkgs; }
        // import ./tests/kit { inherit nixpkgs self pkgs; }
      );
    };
}
