# The on-host engine on its own. Its source leaves out the deploy command, and its lock file the crates
# that only the command needs, so a change to those gives no host a new system.
{
  lib,
  rustPlatform,
  formats,
  writeText,
}:
let
  workspace = lib.importTOML ../Cargo.toml;
  locked = lib.importTOML ../Cargo.lock;
  packages = lib.groupBy (package: package.name) locked.package;

  # A dependency is `name`, or `name version` when the lock file has several versions of it.
  find =
    dependency:
    let
      words = lib.splitString " " dependency;
      named = packages.${lib.head words};
    in
    if lib.length words == 1 then
      lib.head named
    else
      lib.findFirst (package: package.version == lib.elemAt words 1) null named;
  needed = lib.genericClosure {
    startSet = [ (entry (find "belay-host")) ];
    operator = { package, ... }: map (name: entry (find name)) (package.dependencies or [ ]);
  };
  entry = package: {
    key = "${package.name} ${package.version}";
    inherit package;
  };
  # JSON strings and lists of strings are TOML too.
  toLockEntry =
    package:
    lib.concatLines (
      [ "[[package]]" ] ++ lib.mapAttrsToList (name: value: "${name} = ${builtins.toJSON value}") package
    );
  lockFile = lib.concatLines (
    [ "version = ${toString locked.version}" ]
    ++ map toLockEntry (
      lib.sort (a: b: a.name < b.name || (a.name == b.name && a.version < b.version)) (
        map ({ package, ... }: package) needed
      )
    )
  );

  members = [
    "crates/protocol"
    "crates/host"
  ];
  dependencies = lib.concatMap (
    member:
    let
      manifest = lib.importTOML (../. + "/${member}/Cargo.toml");
    in
    lib.attrNames ((manifest.dependencies or { }) // (manifest.dev-dependencies or { }))
  ) members;
  manifest = {
    workspace = workspace.workspace // {
      inherit members;
      dependencies = lib.getAttrs (lib.unique dependencies) workspace.workspace.dependencies;
    };
  };
in
rustPlatform.buildRustPackage {
  pname = "belay-host";
  inherit (workspace.workspace.package) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../crates/host
      ../crates/protocol
    ];
  };

  cargoLock.lockFileContents = lockFile;

  postPatch = ''
    cp ${(formats.toml { }).generate "Cargo.toml" manifest} Cargo.toml
    cp ${writeText "Cargo.lock" lockFile} Cargo.lock
    chmod u+w Cargo.toml Cargo.lock
  '';

  postInstall = ''
    install -Dm644 ${../LICENSE} $out/share/doc/belay-host/LICENSE
  '';

  # `checks.<system>.cargo-test` runs the tests, which need tests/fixtures.
  doCheck = false;

  meta = {
    description = "belay's on-host engine: trial switches, health checks and protected restarts";
    license = lib.licenses.mit;
    mainProgram = "belay-host";
    platforms = lib.platforms.linux;
  };
}
