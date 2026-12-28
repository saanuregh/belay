# Trials on a real systemd: a healthy trial is kept, an unhealthy one is rolled back, an abandoned one
# reverts by its timer, and a hung activation by the activation timer.
args: import ./trial-machine.nix args "trial" ./trial.py
