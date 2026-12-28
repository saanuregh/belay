# Names the source of a belay package, for `belay doctor` to compare two of them. A hash of the store path and
# not the path itself, which would make the source a runtime dependency of what holds it.
src: builtins.hashString "sha256" (builtins.unsafeDiscardStringContext "${src}")
