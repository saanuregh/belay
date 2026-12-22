# `lib.fakeHosts`: the documented example (docs/hooks.md) and what each switch file does.
{
  nixpkgs,
  self,
  pkgs,
}:
let
  host =
    deploy:
    nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        self.nixosModules.default
        {
          belay.enable = true;
          belay.deploy = deploy;
          # So a deploy asks the fake engine for its checks too.
          belay.checks.site = {
            url = "http://127.0.0.1/";
            required = false;
          };
        }
      ];
    };

  enroll = pkgs.writeShellScript "enroll" ''
    set -euo pipefail
    host=$(jq -r .host.name)
    key=$(belay exec "$host" --sudo -- cat /var/lib/sops-nix/recipient)
    jq --arg h "$host" --arg k "$key" '.[$h] = $k' secrets/recipients.json > "$BELAY_RUN_DIR/new"
    cat "$BELAY_RUN_DIR/new" > secrets/recipients.json
  '';
  passwords = pkgs.writeShellScript "passwords" ''
    while read -r host; do echo "$host=''${host}-password"; done
  '';

  fakeHosts = self.lib.fakeHosts {
    inherit pkgs;
    settings = self.lib.mkSettings {
      inherit pkgs;
      settings = {
        requireCommitted = true;
        sudo.passwordCommand = [ "${passwords}" ];
        hooks.beforeBuild.enroll = {
          command = [ "${enroll}" ];
          mayChange = [ "secrets" ];
        };
        runtimeInputs = [ pkgs.jq ];
      };
    };
    hosts = {
      # The later wave comes first by name, so the order can only come from the hosts' settings.
      edge = host {
        user = "admin";
        wave = 900;
        addresses = [ "edge.example.net" ];
      };
      web = host { user = "admin"; };
    };
    hostPackages = [ pkgs.hello ];
  };
in
{
  kit =
    pkgs.runCommand "belay-kit"
      {
        nativeBuildInputs = [
          pkgs.git
          pkgs.jq
          fakeHosts
        ];
      }
      ''
        export HOME=$TMPDIR
        git config --global user.name test && git config --global user.email test@example.invalid
        mkdir -p infra/secrets && cd infra && git init -q
        echo '{ outputs = _: { }; }' > flake.nix
        echo '{ }' > secrets/recipients.json
        git add . && git commit -qm start
        for host in web edge; do
          echo "$host-password" > $BELAY_FAKES/$host/sudo-password
          mkdir -p $BELAY_FAKES/$host/root/var/lib/sops-nix
          echo "age1$host" > $BELAY_FAKES/$host/root/var/lib/sops-nix/recipient
        done

        echo "== the hook runs on the host, and what it changed is built and kept"
        belay deploy --all --non-interactive 2> $TMPDIR/errors || { cat $TMPDIR/errors; exit 1; }
        # Both hosts' hooks changed the one file.
        test "$(grep -cx "  secrets/recipients.json" $TMPDIR/errors)" = 1
        for host in web edge; do
          grep "age1$host" $BELAY_FAKES/$host/running/secrets/recipients.json
        done
        test "$(git status --porcelain)" = " M secrets/recipients.json"
        test "$(jq -r 'select(.command[-3:-1] == ["env", "--"] | not) | select((.command // []) | index("start")) | .address' $BELAY_FAKES/log | tr '\n' ' ')" = "web edge.example.net "
        git commit -qam enrolled

        echo "== the commands really run on the host, as its user or as root"
        test "$(belay exec web -- hello)" = "Hello, world!"
        test "$(belay exec web -- id -u)" = 1000
        test "$(belay exec web --sudo -- id -u)" = 0
        belay exec web --sudo -- sh -c 'echo made > /var/lib/made'
        test "$(cat $BELAY_FAKES/web/root/var/lib/made)" = made

        echo "== an unhealthy host keeps the old system"
        before=$(readlink $BELAY_FAKES/web/running)
        echo '# change' >> flake.nix && git commit -qam change
        touch $BELAY_FAKES/web/unhealthy
        if belay deploy web --non-interactive; then echo "an unhealthy host was kept"; exit 1; fi
        test "$(readlink $BELAY_FAKES/web/running)" = "$before"
        test "$(readlink $BELAY_FAKES/web/built)" != "$before"
        rm $BELAY_FAKES/web/unhealthy

        echo "== a wrong password and an unreachable host refuse the run"
        echo other > $BELAY_FAKES/web/sudo-password
        code=0; belay deploy web --non-interactive || code=$?
        test $code = 3
        touch $BELAY_FAKES/edge/offline
        code=0; belay deploy edge --non-interactive || code=$?
        test $code = 3

        touch $out
      '';
}
