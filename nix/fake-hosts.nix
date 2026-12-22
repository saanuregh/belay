# `belay.lib.fakeHosts { pkgs; settings; hosts; hostPackages ? [ ]; }`: the real belay in front of
# fake hosts, to test hooks and a password command in a Nix check, without a network or VMs. Put
# it in a check's `nativeBuildInputs`; its setup hook makes `$BELAY_FAKES`, whose files are
# described in testkit/fleet.py and docs/hooks.md.
#
# belay, Git and `nix flake metadata` are real, and so are the commands that run on a host. The
# evaluation and build of the systems and the trial on the host are fakes.
{
  pkgs,
  # What `mkSettings` returned, or null for a flake without settings.
  settings ? null,
  # NixOS configurations by name, such as `self.nixosConfigurations`; only `belay.*` and the
  # platform are read, so nothing is built.
  hosts,
  # Commands present on every fake host, besides a shell and coreutils.
  hostPackages ? [ ],
}:
let
  inherit (pkgs) lib;
  belay = pkgs.callPackage ./package.nix { };

  inventory = import ../crates/deploy/src/inventory.nix hosts;
  names = lib.attrNames (lib.filterAttrs (_: host: host.enable) inventory);

  inventoryFile = pkgs.writeText "belay-fake-inventory.json" (builtins.toJSON inventory);
  settingsFile = pkgs.writeText "belay-fake-settings.json" (
    builtins.toJSON (
      lib.optionalAttrs (settings != null) {
        inherit (settings) value;
        # Only its name: the fake `nix build` links the settings instead of building them.
        drv = builtins.unsafeDiscardStringContext settings.drvPath;
      }
    )
  );
  hostPath = lib.makeBinPath (
    hostPackages
    ++ [
      pkgs.bash
      pkgs.coreutils
      pkgs.gnugrep
    ]
  );
  passwd = pkgs.writeText "passwd" ''
    root:x:0:0::/root:/bin/sh
    user:x:1000:1000::/home/user:/bin/sh
  '';
in
pkgs.runCommand "belay-fake-hosts"
  {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    buildInputs = [ pkgs.python3 ];
    meta.mainProgram = "belay";
  }
  ''
    fakes=$out/libexec/belay-fakes
    mkdir -p $fakes
    cp ${../testkit}/* $fakes/
    chmod +x $fakes/ssh $fakes/nix
    patchShebangs --host $fakes

    makeWrapper ${belay}/bin/belay $out/bin/belay \
      --prefix PATH : $fakes:${
        lib.makeBinPath [
          pkgs.bubblewrap
          pkgs.git
          pkgs.gnutar
        ]
      } \
      --set STUB_NIX_OUTPUT ${inventoryFile} \
      --set STUB_SETTINGS ${settingsFile} \
      --set REAL_NIX ${pkgs.nix}/bin/nix \
      --set BELAY_FAKE_HOST_PATH ${hostPath}

    mkdir -p $out/nix-support
    cat > $out/nix-support/setup-hook <<'EOF'
    belayFakeHosts() {
      export BELAY_FAKES=$NIX_BUILD_TOP/belay-fakes
      local host
      for host in ${lib.escapeShellArgs names}; do
        mkdir -p "$BELAY_FAKES/$host/root/"{bin,etc,root,home/user,tmp,var/lib,run}
        cp ${passwd} "$BELAY_FAKES/$host/root/etc/passwd"
        ln -sf ${pkgs.bash}/bin/sh "$BELAY_FAKES/$host/root/bin/sh"
      done
    }
    belayFakeHosts
    EOF
  ''
