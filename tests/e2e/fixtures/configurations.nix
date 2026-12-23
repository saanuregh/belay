# Fake `nixosConfigurations` for evaluating the deploy command's `--apply` function with real Nix:
# only the attributes it may read exist, and a toplevel or a disabled host's deploy facts throw.
let
  deploy =
    overrides:
    {
      enable = true;
      addresses = [ ];
      user = null;
      tags = [ ];
      wave = 0;
      buildOn = "auto";
      checks = { };
      restart = {
        when = "ask";
        message = null;
        timeout = 300;
      };
    }
    // overrides;
  host = system: belay: {
    config = {
      inherit belay;
      system.build.toplevel = throw "the inventory evaluated a toplevel";
    };
    pkgs.stdenv.hostPlatform.system = system;
  };
in
{
  gw = host "aarch64-linux" {
    enable = true;
    protocols = [ 1 ];
    checks.app = {
      required = false;
      script = throw "the inventory read more than whether a check decides";
    };
    deploy = deploy {
      addresses = [ "gw-a" ];
      wave = 900;
    };
  };
  web-1 = host "x86_64-linux" {
    enable = true;
    protocols = [ 1 ];
    checks = { };
    deploy = deploy { tags = [ "web" ]; };
  };
  off = host "x86_64-linux" {
    enable = false;
    deploy = throw "the inventory read a disabled host's deploy facts";
  };
  desk = host "x86_64-linux" {
    enable = true;
    protocols = throw "the inventory read more of a host that is never deployed";
    checks = throw "the inventory read more of a host that is never deployed";
    deploy = {
      enable = false;
      addresses = throw "the inventory read more of a host that is never deployed";
    };
  };
  # A configuration without the belay modules at all.
  plain = {
    config.system.build.toplevel = throw "the inventory evaluated a toplevel";
    pkgs.stdenv.hostPlatform.system = "x86_64-linux";
  };
}
