# The belay command, with the engine beside it for switches of the machine it runs on.
{
  lib,
  stdenv,
  rustPlatform,
  installShellFiles,
  pkg-config,
  sqlite,
  usage,
  belay-host ? callPackage ./package-host.nix { },
  callPackage,
}:
let
  workspace = lib.importTOML ../Cargo.toml;
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
    ];
  };
in
rustPlatform.buildRustPackage {
  pname = "belay";
  inherit (workspace.workspace.package) version;

  inherit src;

  # Lets `belay doctor` tell this belay from another one of the same version.
  env.BELAY_SOURCE = import ../crates/deploy/src/source-id.nix src;

  cargoLock.lockFile = ../Cargo.lock;
  cargoBuildFlags = [ "--package=belay" ];

  nativeBuildInputs = [
    installShellFiles
    pkg-config
    usage
  ];

  # nixpkgs' cargo-setup-hook sets LIBSQLITE3_SYS_USE_PKG_CONFIG=1 so `dix` uses system sqlite
  # inside Nix, while non-Nix `cargo` builds stay self-contained via rusqlite's `bundled` feature.
  buildInputs = [ sqlite ];

  postInstall = ''
    ln -s ${belay-host}/bin/belay-host $out/bin/belay-host
    install -Dm644 ${../LICENSE} ${../LICENSE-GPL-3.0} -t $out/share/doc/belay
  ''
  + lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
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

  # The engine that `belay-host` links to, for `belay doctor`.
  passthru = { inherit belay-host; };

  meta = {
    description = "Safety-first deploys for NixOS hosts you can't afford to lose";
    # The command is GPL-3.0-only, with `rom` under the EUPL-1.2; the engine beside it is MIT.
    license = [
      lib.licenses.gpl3Only
      lib.licenses.eupl12
      lib.licenses.mit
    ];
    mainProgram = "belay";
    platforms = lib.platforms.linux;
  };
}
