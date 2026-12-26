# Security

belay handles sudo passwords and decides which system a host runs, so please report a vulnerability in private:
open the repository's **Security** tab on GitHub and choose **Report a vulnerability**. Say which version or
commit you used and how to reproduce it. Do not open a public issue for it.

Only the latest commit on `main` gets fixes until there is a first release.

## What belay promises

- A sudo password reaches a host only as the first line of `sudo --stdin`. It is never in an argument, an
  environment variable, a file, a log or a core dump, and a hook never sees one.
- A host cannot write escape sequences to your terminal through belay's own messages. `belay exec` passes the
  output of your command on as it is.
- `belay --flake REF` runs the programs that `REF` names, as `nix run REF` does. Use only flakes you trust.
