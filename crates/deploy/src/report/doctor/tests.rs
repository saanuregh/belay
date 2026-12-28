use super::*;

fn finding(check: Check, level: Level, text: &str, advice: Vec<Advice>) -> Finding {
    Finding {
        check,
        level,
        text: text.to_string(),
        advice,
    }
}

fn fine(check: Check, text: &str) -> Finding {
    finding(check, Level::Fine, text, Vec::new())
}

fn machine(name: &str, findings: Vec<Finding>) -> Machine {
    Machine {
        name: name.to_string(),
        here: name == "desk",
        findings,
    }
}

fn unreachable() -> Finding {
    let look = Advice::command("look", "ssh -v deploy@sr-f1".to_string());
    finding(
        Check::Login,
        Level::Problem,
        "cannot be reached over SSH: Connection refused",
        vec![look],
    )
}

fn stays_down() -> Finding {
    finding(
        Check::FailedBoot,
        Level::Warning,
        "a failed boot would stay down: extlinux has no one-time entry",
        vec![Advice::command(
            "to accept this",
            "belay.boot.protection = \"none\"".to_string(),
        )],
    )
}

fn diagnosis(belay: Finding, machines: Vec<Machine>) -> Diagnosis {
    Diagnosis {
        belay,
        looked_up: true,
        machines,
        took: Duration::from_millis(6200),
    }
}

fn mixed() -> Diagnosis {
    let old = finding(
        Check::Newest,
        Level::Warning,
        "is from 26 Dec, the one your flake locks; the newest is from 28 Dec",
        vec![
            Advice::command("fix", "nix flake update belay --flake /infra".to_string()),
            Advice::command("then", "belay switch".to_string()),
        ],
    );
    let login = || fine(Check::Login, "deploy@x");
    diagnosis(
        old,
        vec![
            machine("desk", vec![fine(Check::OpenTrial, "none")]),
            machine("sr-f1", vec![unreachable()]),
            machine("sr-a5e", vec![login(), stays_down()]),
            machine("sr-a14", vec![login()]),
        ],
    )
}

fn plain(text: &str) -> String {
    console::strip_ansi_codes(text).into_owned()
}

#[test]
fn machines_that_stand_the_same_way_share_a_line_and_the_worst_is_last() {
    let shown = render(&mixed(), &Typed::default(), 100, Palette::styled());
    assert!(shown.contains("\u{1b}[1mbelay switch\u{1b}[0m"), "{shown}");
    assert_eq!(
        plain(&shown),
        "\
▲ this belay  is from 26 Dec, the one your flake locks; the newest is from 28 Dec
    fix: nix flake update belay --flake /infra
    then: belay switch
✓ ready       desk (here), sr-a14
▲ ready       sr-a5e
    a failed boot would stay down: extlinux has no one-time entry
    to accept this: belay.boot.protection = \"none\"
✗ not ready   sr-f1
    cannot be reached over SSH: Connection refused
    look: ssh -v deploy@sr-f1
4 machines: 3 ready, 1 not ready · 6.2s
to go on without them: belay deploy sr-a5e sr-a14
"
    );
}

#[test]
fn all_fine_is_short_and_says_what_was_checked() {
    let newest = || fine(Check::Newest, "x");
    let both = diagnosis(
        newest(),
        vec![machine("desk", vec![]), machine("sr-m1", vec![])],
    );
    let shown = |diagnosis: &Diagnosis| {
        plain(&render(
            diagnosis,
            &Typed::default(),
            100,
            Palette::styled(),
        ))
    };
    assert_eq!(
        shown(&both),
        "\
✓ ready  desk (here), sr-m1
2 machines: 2 ready · 6.2s
checked: newest belay, login, open trials, builds, sudo, failed boot
"
    );
    let mut here = diagnosis(newest(), vec![machine("desk", vec![])]);
    here.looked_up = false;
    assert!(shown(&here).ends_with("checked: open trials, failed boot\n"));
}

#[test]
fn the_checklist_shows_every_check() {
    let mut all = mixed();
    all.machines.drain(..1);
    all.machines.pop();
    assert_eq!(
        plain(&checklist(&all, &Typed::default(), 60, Palette::styled())),
        "\
this belay
  ▲ newest       is from 26 Dec, the one your flake locks;
                 the newest is from 28 Dec
                 fix: nix flake update belay --flake /infra
                 then: belay switch

sr-f1
  ✗ login        cannot be reached over SSH: Connection
                 refused
                 look: ssh -v deploy@sr-f1
  – the rest     not checked without a login

sr-a5e
  ✓ login        deploy@x
  ▲ failed boot  a failed boot would stay down: extlinux has
                 no one-time entry
                 to accept this: belay.boot.protection = \"none\"

2 machines: 1 ready, 1 not ready · 6.2s
to go on without them: belay deploy sr-a5e
"
    );
}

#[test]
fn a_log_has_a_line_for_each_machine() {
    assert_eq!(
        log(&mixed(), false, &Typed::default()),
        "\
belay: this belay is from 26 Dec, the one your flake locks; the newest is from 28 Dec; fix: nix flake update belay --flake /infra; then: belay switch
desk: ready
sr-f1: not ready; cannot be reached over SSH: Connection refused; look: ssh -v deploy@sr-f1
sr-a5e: ready; a failed boot would stay down: extlinux has no one-time entry; to accept this: belay.boot.protection = \"none\"
sr-a14: ready
summary: 4 machines: 3 ready, 1 not ready; 6.2s; to go on without them: belay deploy sr-a5e sr-a14
"
    );
    let detailed = log(&mixed(), true, &Typed::default());
    assert!(
        detailed.contains("sr-a14: ready; login: deploy@x\n"),
        "{detailed}"
    );
}
