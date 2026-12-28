use super::*;

#[test]
fn color_resolution_honors_mode_no_color_force_and_dumb_term() {
    assert!(resolve_color(ColorMode::Auto, true, false, false, false));
    assert!(!resolve_color(ColorMode::Auto, false, false, false, false));
    assert!(!resolve_color(ColorMode::Auto, true, true, false, false));
    assert!(!resolve_color(ColorMode::Auto, true, false, false, true));
    assert!(resolve_color(ColorMode::Auto, false, true, true, true));
    assert!(resolve_color(ColorMode::Always, false, true, false, true));
    assert!(!resolve_color(ColorMode::Never, true, false, true, false));
}

#[test]
fn plain_palette_adds_no_escape_codes_and_styled_wraps_cleanly() {
    let plain = Palette::plain();
    assert_eq!(plain.ok_bold("kept"), "kept");
    assert_eq!(plain.bold("gw"), "gw");
    assert_eq!(visible_len(&plain.ok_bold("kept")), 4);

    let styled = Palette::styled();
    let ok = styled.ok_bold("kept");
    assert!(ok.contains('\x1b'));
    assert_eq!(visible_len(&ok), 4);
    assert_eq!(visible_len(&styled.bold("日本語")), 6);
}

#[test]
fn table_matches_plain_layout_and_aligns_styled_cells() {
    let plain = table(
        Palette::plain(),
        &["host", "state", "note"],
        &[
            vec!["gw".into(), "ok".into(), "".into()],
            vec!["web-1".into(), "needed".into(), "kernel changed".into()],
        ],
        &[],
    );
    assert_eq!(
        plain,
        "\
host   state   note
gw     ok
web-1  needed  kernel changed
"
    );

    let p = Palette::styled();
    let styled = table(
        p,
        &["host", "state"],
        &[
            vec![p.bold("gw"), p.ok_bold("ok")],
            vec![p.bold("web-1"), p.warn_bold("needed")],
        ],
        &[],
    );
    let lines: Vec<&str> = styled.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[1].contains('─'), "{styled}");
    assert_eq!(visible_len(lines[1]), visible_len(lines[3]));
    for line in &lines {
        assert!(!line.ends_with(' '), "trailing space in {line:?}");
    }
}

fn at_width(width: usize) -> String {
    let row = |cells: [&str; 4]| cells.map(String::from).to_vec();
    let rows = [
        row(["gw", "gw.tail.example.net", "never", "short"]),
        row([
            "web-1",
            "web-1",
            "ask",
            "the last column says more than there is room for",
        ]),
    ];
    let text = fitted_table(
        Palette::styled(),
        &["host", "address", "restart", "notes"],
        &rows,
        &["address", "restart"],
        Some(width),
    );
    console::strip_ansi_codes(&text).into_owned()
}

#[test]
fn a_table_fits_the_terminal_and_says_what_it_leaves_out() {
    assert_eq!(
        at_width(60),
        "\
host   address              restart  notes
────────────────────────────────────────────────────────────
gw     gw.tail.example.net  never    short
web-1  web-1                ask      the last column says
                                     more than there is room
                                     for
"
    );
    assert_eq!(
        at_width(40),
        "\
host   restart  notes
───────────────────────────────────────
gw     never    short
web-1  ask      the last column says
                more than there is room
                for
(not shown at this width: address)
"
    );
}

#[test]
fn the_time_of_day() {
    let time = clock(SystemTime::UNIX_EPOCH);
    assert_eq!(time.len(), 8, "{time}");
}

#[test]
fn formats_durations_and_relative_ages() {
    assert_eq!(format_duration(Duration::from_millis(42)), "42ms");
    assert_eq!(format_duration(Duration::from_millis(450)), "0.5s");
    assert_eq!(format_duration(Duration::from_millis(3250)), "3.2s");
    assert_eq!(format_duration(Duration::from_secs(42)), "42s");
    assert_eq!(format_duration(Duration::from_secs(134)), "2m 14s");
    assert_eq!(format_duration(Duration::from_secs(3900)), "1h 05m");

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    assert_eq!(relative_age(now - Duration::from_secs(10), now), "just now");
    assert_eq!(relative_age(now - Duration::from_secs(300), now), "5m ago");
    assert_eq!(relative_age(now - Duration::from_secs(7200), now), "2h ago");
    assert_eq!(
        relative_age(now - Duration::from_secs(86_400 * 4), now),
        "4d ago"
    );
    assert_eq!(
        relative_age(now + Duration::from_secs(5), now),
        "in the future"
    );
}

#[test]
fn suggests_likely_typos_and_ignores_unrelated_words() {
    let commands = [
        "switch",
        "build",
        "rollback",
        "generations",
        "status",
        "check",
        "plan",
        "deploy",
        "restart",
        "confirm",
        "exec",
    ];
    assert_eq!(suggest("deply", &commands), Some("deploy"));
    assert_eq!(suggest("statu", &commands), Some("status"));
    assert_eq!(suggest("rolback", &commands), Some("rollback"));
    assert_eq!(suggest("swicth", &commands), Some("switch"));
    assert_eq!(suggest("frobnicate", &commands), None);

    let hosts = ["canary", "web-1", "web-2", "gw"];
    assert_eq!(suggest("wbe-1", &hosts), Some("web-1"));
    assert_eq!(suggest("canry", &hosts), Some("canary"));
    assert_eq!(suggest("totally-unknown", &hosts), None);
}

#[test]
fn wrap_indent_aligns_first_and_continuation_lines_to_width() {
    let long = "the boot protection could not be armed because the EFI variable storage is full and needs attention";
    let wrapped = wrap_indent(long, 19, 80);
    let lines: Vec<&str> = wrapped.lines().collect();
    assert!(lines.len() >= 2, "{wrapped}");
    assert!(
        19 + lines[0].len() <= 80,
        "line 1 exceeded 80 cols: {:?}",
        lines[0]
    );
    for line in &lines[1..] {
        assert!(line.starts_with(&" ".repeat(19)), "{line:?}");
        assert!(line.len() <= 80, "continuation exceeded 80 cols: {line:?}");
    }
}

#[test]
fn a_limit_has_no_zero_seconds() {
    for (seconds, text) in [(45, "45s"), (90, "1m 30s"), (300, "5m"), (3_600, "1h")] {
        assert_eq!(format_limit(seconds), text);
    }
}
