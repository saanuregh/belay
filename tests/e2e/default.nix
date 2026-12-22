# End-to-end tests of the belay deploy command against stub `ssh` and `nix`.
{
  nixpkgs,
  self,
  pkgs,
}:
let
  configured = self.lib.mkDeploy {
    inherit pkgs;
    settings = {
      hooks.beforeRun.clean = [ "true" ];
      sudo.passwordCommand = [
        "pw"
        "--batch"
      ];
      build.signingPublicKeyFile = "/etc/nix/key.pub";
    };
  };
in
{
  e2e =
    pkgs.runCommand "belay-e2e"
      {
        nativeBuildInputs = [ pkgs.python3 ];
        BELAY = "${pkgs.belay}/bin/belay";
        CONFIGURED = "${configured}/bin/belay";
        SETTINGS_FILE = configured.settingsFile;
        FIXTURES = ./fixtures;
        REAL_NIX = "${pkgs.nix}/bin/nix";
      }
      ''
        cp -r ${./stubs} stubs
        chmod -R u+w stubs
        patchShebangs stubs
        cp ${./harness.py} harness.py
        cp ${./test.py} test.py
        cp ${./test_deploy.py} test_deploy.py
        cp ${./test_commands.py} test_commands.py
        cp ${./test_restarts.py} test_restarts.py
        STUBS=$PWD/stubs python3 -m unittest -v test test_deploy test_commands test_restarts
        touch $out
      '';
}
