use super::*;

fn host(name: &str, outcome: Outcome, details: &[&str], look: Option<Look>) -> HostOutcome {
    HostOutcome {
        host: name.to_string(),
        outcome,
        build: "here".to_string(),
        trial: "kept".to_string(),
        restart: RestartStep::Untried,
        runs: "new".to_string(),
        boots: "new".to_string(),
        new: None,
        message: (!details.is_empty()).then(|| details.join("; ")),
        details: details.iter().map(|detail| detail.to_string()).collect(),
        look,
    }
}

fn mixed() -> Vec<HostOutcome> {
    let owed = "the kernel changed; protected (oneshot)";
    let mut restarted = host("web-1", Outcome::Done, &[], None);
    restarted.restart = RestartStep::Done;
    vec![
        host("api", Outcome::Done, &[], None),
        host(
            "db",
            Outcome::NeedsHuman,
            &[
                "the rollback did not finish cleanly",
                "runs the old system and boots it next",
            ],
            Some(Look::Status),
        ),
        restarted,
        host("cache-1", Outcome::RestartOwed, &[owed], None),
        host("cache-2", Outcome::RestartOwed, &[owed], None),
        host(
            "web-2",
            Outcome::RolledBack,
            &["check api: HTTP 503"],
            Some(Look::Journal("belay-check-api.service".to_string())),
        ),
        host("gw", Outcome::Skipped, &["an earlier wave failed"], None),
    ]
}

fn plain(outcomes: &[HostOutcome], typed: &[&str], width: usize) -> String {
    let typed: Vec<String> = typed.iter().map(|word| word.to_string()).collect();
    let took = Duration::from_secs(134);
    let text = render(outcomes, took, &typed, width, Palette::styled());
    console::strip_ansi_codes(&text).into_owned()
}

#[test]
fn the_report_groups_hosts_that_ended_alike_and_puts_the_worst_last() {
    assert_eq!(
        plain(&mixed(), &["--parallel", "2"], 100),
        "\
✓ switched        api, web-1 (restarted)
– skipped         gw
    an earlier wave failed
▲ restart needed  cache-1, cache-2
    the kernel changed; protected (oneshot)
✗ rolled back     web-2
    check api: HTTP 503
    look: belay exec web-2 --sudo -- journalctl -b -u belay-check-api.service -n 50
✗ needs a human   db
    the rollback did not finish cleanly
    runs the old system and boots it next
    look: belay status db -v
7 hosts: 2 switched, 1 skipped, 2 restart needed, 1 rolled back, 1 needs a human · 2m 14s
now: belay status db -v
after the fix: belay deploy web-2 gw --parallel 2
when ready: belay restart cache-1 cache-2
"
    );
}

#[test]
fn a_narrow_report_wraps_below_its_own_column() {
    let hosts: Vec<_> = (1..=8)
        .map(|n| host(&format!("web-server-{n}"), Outcome::Done, &[], None))
        .collect();
    assert_eq!(
        plain(&hosts, &[], 60),
        "\
✓ switched  web-server-1, web-server-2, web-server-3,
            web-server-4, web-server-5, web-server-6,
            web-server-7, web-server-8
8 hosts: 8 switched · 2m 14s
"
    );
}

#[test]
fn a_log_has_a_line_per_host_and_one_for_the_run() {
    let hosts = mixed();
    assert_eq!(
        log_line(&hosts[5]),
        "web-2: rolled back; check api: HTTP 503; build here; runs new, boots new"
    );
    assert_eq!(
        log_line(&hosts[2]),
        "web-1: switched; restarted; build here; runs new, boots new"
    );
    assert_eq!(
        log_summary(&hosts[..1], Duration::from_secs(9), &[]),
        "summary: 1 host: 1 switched; 9.0s"
    );
}

#[test]
fn a_host_that_needs_a_human_is_never_deployed_again_by_the_next_command() {
    let hosts = [
        host("db", Outcome::NeedsHuman, &[], None),
        host("gw", Outcome::Skipped, &[], None),
    ];
    assert_eq!(
        next_steps(&hosts, &[]),
        [("now", "belay status db -v".to_string())]
    );
    let cut = [host("gw", Outcome::Interrupted, &[], None)];
    assert_eq!(
        next_steps(&cut, &[]),
        [("to go on", "belay deploy gw".to_string())]
    );
}

#[test]
fn the_next_command_repeats_the_options_but_not_the_hosts() {
    let typed = |line: &str| {
        let words: Vec<String> = line.split(' ').map(String::from).collect();
        repeated_options(&words).join(" ")
    };
    assert_eq!(
        typed("deploy @web --flake .#x --ask --parallel=2 --keep-going -v"),
        "--flake .#x --parallel=2 --keep-going"
    );
    assert_eq!(typed("deploy --all --json --goal boot"), "--goal boot");
}
