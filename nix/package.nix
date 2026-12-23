{
  lib,
  stdenv,
  rustPlatform,
  installShellFiles,
  dix,
  rom,
}:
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

  nativeBuildInputs = [ installShellFiles ];

  # What `belay switch` shows the package diff and the build tree with.
  env = {
    BELAY_DIX = lib.getExe dix;
    BELAY_ROM = lib.getExe rom;
  };

  postInstall = lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
    installShellCompletion --cmd belay \
      --bash <($out/bin/belay completions bash) \
      --zsh <($out/bin/belay completions zsh) \
      --fish <($out/bin/belay completions fish)
  '';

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
