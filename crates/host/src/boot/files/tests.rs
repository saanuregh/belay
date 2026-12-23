use super::*;

#[test]
fn the_system_is_the_directory_of_init() {
    assert_eq!(
        system_of_cmdline("init=/nix/store/a-nixos/init quiet panic=10").as_deref(),
        Some("/nix/store/a-nixos")
    );
    assert_eq!(system_of_cmdline("quiet root=/dev/vda"), None);
}

/// Entry files with their generations, each starting `/nix/store/<generation>`.
fn systemd_boot_menu(files: &[(&str, u64)]) -> Vec<SystemdBootEntry> {
    files
        .iter()
        .map(|(name, generation)| SystemdBootEntry {
            file_name: name.to_string(),
            text: format!(
                "title NixOS\nversion {generation}\noptions init=/nix/store/{generation}/init\n\
                 sort-key nixos"
            ),
        })
        .collect()
}

#[test]
fn systemd_boot_starts_the_preferred_entry_until_its_tries_are_used_up() {
    let counting = "timeout 0\npreferred nixos-c.conf\ndefault nixos-*\neditor 0\n";
    let default = |conf: &str, files: &[(&str, u64)]| {
        systemd_boot_default(conf, &systemd_boot_menu(files)).map(|entry| entry.file_name.clone())
    };
    let found = |files: &[(&str, u64)]| default(counting, files);
    let given_up = |conf: &str, files: &[(&str, u64)]| {
        systemd_boot_given_up(conf, &systemd_boot_menu(files)).and_then(SystemdBootEntry::system)
    };

    let old = [("nixos-b.conf", 9), ("nixos-a.conf", 10)];
    let with = |new| [old[0], old[1], (new, 11)];
    assert_eq!(
        found(&with("nixos-c+3.conf")).as_deref(),
        Some("nixos-c+3.conf")
    );
    assert_eq!(
        found(&with("nixos-c+1-2.conf")).as_deref(),
        Some("nixos-c+1-2.conf")
    );
    assert_eq!(
        found(&with("nixos-c.conf")).as_deref(),
        Some("nixos-c.conf")
    );
    // Exhausted: the newest one that is not, by generation and not by name.
    assert_eq!(
        found(&with("nixos-c+0-3.conf")).as_deref(),
        Some("nixos-a.conf")
    );
    assert_eq!(
        given_up(counting, &with("nixos-c+0-3.conf")).as_deref(),
        Some("/nix/store/11")
    );
    assert_eq!(given_up(counting, &with("nixos-c+1-2.conf")), None);
    assert_eq!(found(&old).as_deref(), Some("nixos-a.conf"));
    // Every entry is exhausted: the newest one.
    assert_eq!(
        found(&[("nixos-a+0-3.conf", 10), ("nixos-c+0-3.conf", 11)]).as_deref(),
        Some("nixos-c+0-3.conf")
    );

    // Without boot counting `default` names the entry, whatever its counters say.
    let named = "timeout 0\ndefault nixos-c.conf\n";
    assert_eq!(
        default(named, &with("nixos-c+0-3.conf")).as_deref(),
        Some("nixos-c+0-3.conf")
    );
    assert_eq!(given_up(named, &with("nixos-c+0-3.conf")), None);
    assert_eq!(default(named, &old), None);
    assert_eq!(default("default *-c?.conf\n", &old), None);
}

#[test]
fn systemd_boot_entry_ids_drop_the_counters() {
    assert_eq!(systemd_boot_entry_id("nixos-abc+3.conf"), "nixos-abc.conf");
    assert_eq!(
        systemd_boot_entry_id("nixos-abc+0-2.conf"),
        "nixos-abc.conf"
    );
    assert_eq!(systemd_boot_entry_id("nixos-abc.conf"), "nixos-abc.conf");
    assert_eq!(systemd_boot_entry_id("a+b.conf"), "a+b.conf");
    assert_eq!(systemd_boot_counters("nixos-abc+2-1.conf"), Some((2, 1)));
    assert_eq!(systemd_boot_counters("nixos-abc+3.conf"), Some((3, 0)));
    assert_eq!(systemd_boot_counters("nixos-abc.conf"), None);
}

#[test]
fn systemd_boot_entries_name_their_system() {
    let entry = SystemdBootEntry {
        file_name: "nixos-abc+2-1.conf".into(),
        text: "title NixOS (Generation 2 …)\nversion 2\nlinux /EFI/nixos/k.efi\n\
               options init=/nix/store/b-nixos/init belay-test-good\nsort-key nixos"
            .into(),
    };
    assert_eq!(entry.system().as_deref(), Some("/nix/store/b-nixos"));
    assert_eq!(entry.id(), "nixos-abc.conf");
    assert_eq!(entry.version(), Some(2));
}

#[test]
fn systemd_boot_starts_the_newest_generation_nixos_26_11_wrote() {
    let entry = |file_name: &str, generation: u64| SystemdBootEntry {
        file_name: file_name.into(),
        text: format!(
            "title NixOS\nversion Generation {generation} NixOS Zokor 26.11.20261121.2786a2a \
             (Linux 7.1.13), built on 2026-11-24\nsort-key nixos"
        ),
    };
    let entries = [entry("nixos-b.conf", 9), entry("nixos-a.conf", 10)];
    let newest = systemd_boot_default("default nixos-*\n", &entries);
    assert_eq!(
        newest.map(SystemdBootEntry::id).as_deref(),
        Some("nixos-a.conf")
    );
}

// The shape of NixOS's limine-install.py output, with one generation with specialisations.
const LIMINE: &str = "timeout: 0
default_entry: 1

# NixOS boot entries start here
/NixOS
comment: Generation 1, built on 2026-12-21
protocol: linux
cmdline: init=/nix/store/a-nixos/init quiet
/+NixOS generations
//Generation 2
comment: Generation 2
protocol: linux
cmdline: init=/nix/store/b-nixos/init quiet
//Generation 1
///Default
protocol: linux
cmdline: init=/nix/store/a-nixos/init quiet
///web/edge#1
protocol: linux
cmdline: init=/nix/store/c-web/init quiet

# NixOS boot entries end here";

#[test]
fn limine_entries_carry_the_identifiers_limine_publishes() {
    let entries = limine_entries(LIMINE);
    let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "NixOS",
            "NixOS-generations.Generation-2",
            "NixOS-generations.Generation-1.Default",
            "NixOS-generations.Generation-1.web-.edge--1",
        ]
    );
    assert_eq!(entries[0].system.as_deref(), Some("/nix/store/a-nixos"));
    assert_eq!(entries[1].system.as_deref(), Some("/nix/store/b-nixos"));
    assert_eq!(entries[3].system.as_deref(), Some("/nix/store/c-web"));
}

#[test]
fn limine_entries_that_map_to_one_identifier_get_a_suffix() {
    let conf = "/A B\ncmdline: init=/x/init\n/A-B\ncmdline: init=/y/init\n";
    let ids: Vec<String> = limine_entries(conf).into_iter().map(|e| e.id).collect();
    assert_eq!(ids, ["A-B", "A-B-2"]);
}

// The shape of NixOS's install-grub.pl output.
const GRUB: &str = r#"
if [ -s $prefix/grubenv ]; then
  load_env
fi
if [ "${next_entry}" ]; then
  set default="${next_entry}"
  set next_entry=
  save_env next_entry
else
  set default=0
  set timeout=0
fi
function savedefault {
  saved_entry="${chosen}"
}
menuentry "NixOS" --class nixos --unrestricted {
  search --set=drive1 --fs-uuid 1234
  linux ($drive1)//kernels/k-bzImage init=/nix/store/a-nixos/init quiet
  initrd ($drive1)//kernels/i-initrd
}

submenu "NixOS - All configurations" --class submenu {
menuentry "NixOS - Configuration 2 (2026-12-21 - 26.11)" --class nixos {
  linux ($drive1)//kernels/k-bzImage init=/nix/store/b-nixos/init quiet
}

submenu "NixOS - Configuration 1 (2026-12-21 - 26.11)" --class submenu {
menuentry "NixOS - Default (2026-12-21 - 26.11)" --class nixos {
  linux ($drive1)//kernels/k-bzImage init=/nix/store/a-nixos/init quiet
}
}
}
"#;

#[test]
fn grub_entries_carry_their_submenu_path() {
    let entries = grub_entries(GRUB);
    let paths: Vec<(&str, Option<&str>, Option<usize>)> = entries
        .iter()
        .map(|e| (e.path.as_str(), e.system.as_deref(), e.top_index))
        .collect();
    assert_eq!(
        paths,
        [
            ("NixOS", Some("/nix/store/a-nixos"), Some(0)),
            (
                "NixOS - All configurations>NixOS - Configuration 2 (2026-12-21 - 26.11)",
                Some("/nix/store/b-nixos"),
                None
            ),
            (
                "NixOS - All configurations>NixOS - Configuration 1 (2026-12-21 - 26.11)>NixOS - Default (2026-12-21 - 26.11)",
                Some("/nix/store/a-nixos"),
                None
            ),
        ]
    );
    assert_eq!(
        grub_default(GRUB, &entries).and_then(|e| e.system.as_deref()),
        Some("/nix/store/a-nixos")
    );
    let saved = GRUB.replace("set default=0", "set default=\"${saved_entry}\"");
    assert_eq!(grub_default(&saved, &entries), None);
}

#[test]
fn grub_entries_handle_single_quotes_and_nested_blocks() {
    let cfg = r#"
menuentry 'NixOS Custom' {
  function helper {
    set x=1
  }
  linux /k init=/nix/store/custom-nixos/init quiet
}
"#;
    let entries = grub_entries(cfg);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "NixOS Custom");
    assert_eq!(
        entries[0].system.as_deref(),
        Some("/nix/store/custom-nixos")
    );
}

#[test]
fn grubenv_values() {
    let env =
        "# GRUB Environment Block\nnext_entry=NixOS - All configurations>X\nsaved_entry=\n####";
    assert_eq!(
        grubenv_value(env, "next_entry").as_deref(),
        Some("NixOS - All configurations>X")
    );
    assert_eq!(grubenv_value(env, "saved_entry"), None);
    assert_eq!(grubenv_value(env, "next"), None);
}

const MOUNTINFO: &str = "\
22 1 254:1 / / rw,relatime shared:1 - ext4 /dev/vda2 rw
23 22 0:21 / /proc rw shared:5 - proc proc rw
30 22 254:1 / /boot rw,relatime shared:9 - vfat /dev/vda1 rw,fmask=0077
31 22 0:30 / /boot\\040two rw - tmpfs none rw
";

#[test]
fn the_mount_that_holds_a_path() {
    let boot = mount_of(MOUNTINFO, "/boot/grub").expect("mount");
    assert_eq!(
        (
            boot.mount_point.as_str(),
            boot.fstype.as_str(),
            boot.source.as_str()
        ),
        ("/boot", "vfat", "/dev/vda1")
    );
    assert_eq!(mount_of(MOUNTINFO, "/bootx").unwrap().mount_point, "/");
    assert_eq!(mount_of(MOUNTINFO, "/boot two/x").unwrap().fstype, "tmpfs");
}
