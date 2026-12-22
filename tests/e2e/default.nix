# End-to-end tests of the belay deploy command against the fake `ssh` and `nix` of testkit/.
{ pkgs, ... }:
{
  e2e =
    pkgs.runCommand "belay-e2e"
      {
        nativeBuildInputs = [
          pkgs.git
          pkgs.python3
        ];
        BELAY = "${pkgs.belay}/bin/belay";
        FIXTURES = ./fixtures;
        REAL_NIX = "${pkgs.nix}/bin/nix";
      }
      ''
        cp -r ${./stubs} stubs
        chmod -R u+w stubs
        cp ${../../testkit}/* stubs/
        patchShebangs stubs
        cp ${./.}/*.py .
        STUBS=$PWD/stubs python3 run.py
        touch $out
      '';
}
