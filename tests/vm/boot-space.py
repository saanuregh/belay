# A `/boot` without room for a new initrd: refused before any change, and kept once there is room.
# ruff: noqa: F821

FOLDER = {"extlinux": "/boot/nixos", "grub": "/boot/kernels"}[values["loader"]]
CONFIG = {
    "extlinux": "/boot/extlinux/extlinux.conf",
    "grub": "/boot/grub/grub.cfg",
}[values["loader"]]


def fill():
    """Leaves 1 MiB, enough for the installer's own small files."""
    machine.execute("dd if=/dev/zero of=/boot/fill bs=1M")
    machine.succeed("truncate -s -1M /boot/fill && sync")


def copies():
    return sorted(sh(f"ls {FOLDER}").split())


def use(system):
    """Makes `system` a generation and the default, as a tool without belay does."""
    machine.succeed(f"nix-env -p {PROFILE} --set {system}")
    machine.succeed(f"{system}/bin/switch-to-configuration-direct boot")


with subtest("a small /boot holds the running system and an older generation"):
    wait_for_boot_check()
    base, other, new = running(), candidates["other"], candidates["initrd"]
    machine.succeed("mkdir -p /boot")
    if values["loader"] == "grub":
        machine.succeed(
            "truncate -s 300M /var/boot.img && mkfs.ext4 -q /var/boot.img",
            "mount -o loop /var/boot.img /boot",
        )
    else:
        machine.succeed("mount -t tmpfs -o size=300M tmpfs /boot")
    use(other)
    use(base)
    assert len(copies()) == 3, copies()

with subtest("a system whose initrd has no room is refused before any change"):
    fill()
    before = copies(), sh(f"cat {CONFIG}")
    code, report = call(new, "start", "--confirm", "self")
    assert code == 3 and report["refusal"]["reason"] == "boot-space", (code, report)
    assert FOLDER in report["refusal"]["output"], report
    assert (running(), profile()) == (base, base)
    # A tool points the profile at the new system first.
    machine.succeed(f"nix-env -p {PROFILE} --set {new}")
    machine.fail(f"{new}/bin/switch-to-configuration boot")
    machine.fail(f"{new}/bin/switch-to-configuration switch")
    assert running() == base
    assert (copies(), sh(f"cat {CONFIG}")) == before

with subtest("the documented way to make room leaves only the running system"):
    machine.succeed(
        f"nix-env -p {PROFILE} --set $(readlink -f /run/current-system)",
    )
    report = status()
    assert report["boot_default"] == base and not report["restart"]["needed"], report
    machine.succeed(
        f"nix-env -p {PROFILE} --delete-generations old",
        "/run/current-system/bin/switch-to-configuration boot",
    )
    assert profile() == base and staged() is None, staged()
    assert len(copies()) == 2, copies()
    config = sh(f"cat {CONFIG}")
    assert f"init={base}/init" in config and other not in config, config

with subtest("the system is kept once there is room"):
    machine.succeed("rm /boot/fill")
    trial(new)
    assert running() == new and profile() == new
    assert f"init={new}/init" in sh(f"cat {CONFIG}")
