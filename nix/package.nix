{
  lib,
  stdenv,
  rustPlatform,
  installShellFiles,
  pkg-config,
  sqlite,
  usage,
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

  nativeBuildInputs = [
    installShellFiles
    pkg-config
    usage
  ];

  # nixpkgs' cargo-setup-hook sets LIBSQLITE3_SYS_USE_PKG_CONFIG=1 so `dix` uses system sqlite
  # inside Nix, while non-Nix `cargo` builds stay self-contained via rusqlite's `bundled` feature.
  buildInputs = [ sqlite ];

  postInstall = lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
    installShellCompletion --cmd belay \
      --bash <($out/bin/belay completions bash) \
      --zsh <($out/bin/belay completions zsh) \
      --fish <($out/bin/belay completions fish)
    $out/bin/belay __usage_spec__ | usage generate manpage -f - -o belay.1
    installManPage belay.1
  '';

  # The tests need tests/fixtures, which this source leaves out; `checks.<system>.cargo-test` runs
  # them.
  doCheck = false;

  meta = {
    description = "Safety-first deploys for NixOS hosts you can't afford to lose";
    license = lib.licenses.gpl3Only;
    mainProgram = "belay";
    platforms = lib.platforms.linux;
  };
}
