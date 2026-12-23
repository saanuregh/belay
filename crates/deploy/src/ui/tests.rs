use std::time::{Duration, UNIX_EPOCH};

use super::*;

#[test]
fn color_resolution_honors_mode_no_color_force_and_dumb_term() {
    assert!(resolve_color(ColorMode::Always, false, true, false, true));
    assert!(!resolve_color(ColorMode::Never, true, false, true, false));
    assert!(resolve_color(ColorMode::Auto, true, false, false, false));
    assert!(!resolve_color(ColorMode::Auto, false, false, false, false));
    assert!(!resolve_color(ColorMode::Auto, true, true, false, false));
    assert!(!resolve_color(ColorMode::Auto, true, false, false, true));
    assert!(resolve_color(ColorMode::Auto, false, true, true, true));
}

#[test]
fn plain_palette_adds_no_escape_codes_and_styled_wraps_cleanly() {
    let plain = Palette::plain();
    assert_eq!(plain.bold("hi"), "hi");
    assert_eq!(plain.ok("ok"), "ok");
    assert_eq!(plain.err("fail"), "fail");

    let styled = Palette::styled();
    assert_eq!(styled.ok("ok"), "\x1b[32mok\x1b[0m");
    assert_eq!(styled.bold(""), "");
    assert_eq!(visible_len(&styled.ok("ok")), 2);
    assert_eq!(visible_len(&styled.err_bold("failed")), 6);
}

#[test]
fn table_matches_plain_layout_and_aligns_styled_cells() {
    let rows = vec![
        vec!["canary".into(), "kept".into()],
        vec!["web-1".into(), "rolled-back".into()],
    ];
    assert_eq!(
        table(Palette::plain(), &["host", "trial"], &rows),
        "host    trial\ncanary  kept\nweb-1   rolled-back\n"
    );

    let p = Palette::styled();
    let styled_rows = vec![
        vec![p.bold("canary"), p.ok("kept")],
        vec![p.bold("web-1"), p.err("rolled-back")],
    ];
    let rendered = table(p, &["host", "trial"], &styled_rows);
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(visible_len(lines[1]), visible_len("canary  rolled-back"));
    assert_eq!(visible_len(lines[2]), visible_len("canary  kept"));
    assert_eq!(visible_len(lines[3]), visible_len("web-1   rolled-back"));
}

#[test]
fn formats_durations_and_relative_ages() {
    assert_eq!(format_duration(Duration::from_millis(45)), "45ms");
    assert_eq!(format_duration(Duration::from_millis(1250)), "1.2s");
    assert_eq!(format_duration(Duration::from_secs(42)), "42s");
    assert_eq!(format_duration(Duration::from_secs(134)), "2m 14s");
    assert_eq!(format_duration(Duration::from_secs(3900)), "1h 05m");

    let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(relative_age(now - Duration::from_secs(10), now), "just now");
    assert_eq!(relative_age(now - Duration::from_secs(300), now), "5m ago");
    assert_eq!(
        relative_age(now - Duration::from_secs(3 * 3600), now),
        "3h ago"
    );
    assert_eq!(
        relative_age(now - Duration::from_secs(4 * 86_400), now),
        "4d ago"
    );
    assert_eq!(
        relative_age(now - Duration::from_secs(90 * 86_400), now),
        "3mo ago"
    );
    assert_eq!(
        relative_age(now - Duration::from_secs(400 * 86_400), now),
        "1y ago"
    );
}

#[test]
fn suggests_likely_typos_and_ignores_unrelated_words() {
    let commands = [
        "switch",
        "deploy",
        "plan",
        "status",
        "build",
        "rollback",
        "confirm",
        "restart",
        "exec",
        "check",
        "generations",
        "completions",
        "help",
    ];
    assert_eq!(suggest("deply", &commands), Some("deploy"));
    assert_eq!(suggest("stauts", &commands), Some("status"));
    assert_eq!(suggest("swicth", &commands), Some("switch"));
    assert_eq!(suggest("rolback", &commands), Some("rollback"));
    assert_eq!(suggest("frobnicate", &commands), None);

    let hosts = ["canary", "web-1", "web-2", "gw"];
    assert_eq!(suggest("wbe-1", &hosts), Some("web-1"));
    assert_eq!(suggest("cnary", &hosts), Some("canary"));
    assert_eq!(suggest("database", &hosts), None);
}
