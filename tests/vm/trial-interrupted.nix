# Trials that something ends in the middle: failing hooks, killed processes, a full /run, failed rollbacks
# and reboots.
args: import ./trial-machine.nix args "trial-interrupted" ./trial-interrupted.py
