# What `belay doctor` reads from the host configurations (`doctor.rs`): the inventory of the `chosen` ones,
# what the flake holds for this machine, the source of the belay command that it installs, and with `engines` where the engine of each
# chosen host will be in the store. It builds nothing.
{
  inventory,
  sourceId,
  # This machine's name, or null.
  here,
  engines,
}:
configurations: chosen:
let
  enabled = name: configurations.${name}.config.belay.enable or false;
  hosts = builtins.filter enabled (builtins.attrNames chosen);
  # A machine that was not chosen is not evaluated: its mistakes do not stop the others.
  chosenHere = here != null && chosen ? ${here};
  # Every host takes belay from the same input, but this machine may set a package of its own.
  installs = if chosenHere && enabled here then [ here ] else hosts;
  inherit (configurations.${builtins.head installs}.config) belay;
  # An older belay has one package for both.
  command = belay.command.package or belay.package;
  # `belay.package` may be the command, whose engine is a link into another package.
  separate = name: (configurations.${name}.config.belay.package.meta.mainProgram or null) != "belay";
in
{
  hosts = inventory chosen;
  # What a `belay switch` of this machine would do.
  here =
    if here == null || (configurations ? ${here} && !chosenHere) then
      "unread"
    else if !chosenHere then
      "missing"
    else if !enabled here then
      "without-belay"
    else if configurations.${here}.config.belay.command.enable or true then
      "with-command"
    else
      "with-engine";
  command = if installs == [ ] || !(command ? src) then null else sourceId command.src;
  engines =
    if engines then
      builtins.listToAttrs (
        map (name: {
          inherit name;
          value = builtins.unsafeDiscardStringContext configurations.${name}.config.belay.package.outPath;
        }) (builtins.filter separate hosts)
      )
    else
      { };
}
