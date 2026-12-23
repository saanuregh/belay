# What the belay command reads from the host configurations, by name (`inventory.rs`), and what
# `lib.fakeHosts` gives its fakes. Only options, so it stays fast and builds nothing.
builtins.mapAttrs (
  name: host:
  if !(host.config.belay.enable or false) then
    { enable = false; }
  else if !(host.config.belay.deploy.enable or true) then
    {
      enable = false;
      switchesItself = true;
    }
  else
    {
      enable = true;
      deploy = builtins.removeAttrs host.config.belay.deploy [ "enable" ];
      protocols = host.config.belay.protocols;
      system = host.pkgs.stdenv.hostPlatform.system;
      bootCheckTimeout = host.config.belay.bootCheck.timeout or 300;
      optionalChecks = builtins.any (check: !(check.required or true)) (
        builtins.attrValues host.config.belay.checks
      );
    }
)
