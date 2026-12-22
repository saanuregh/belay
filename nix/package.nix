{ lib, rustPlatform }:
let
  workspace = lib.importTOML ../Cargo.toml;
in
rustPlatform.buildRustPackage {
  pname = "belay";
  inherit (workspace.workspace.package) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  # The tests need tests/fixtures, which this source leaves out; `checks.<system>.cargo-test` runs
  # them.
  doCheck = false;

  meta = {
    description = "Safety-first deploys for NixOS hosts you can't afford to lose";
    license = lib.licenses.mit;
    mainProgram = "belay";
    platforms = lib.platforms.linux;
  };
}
