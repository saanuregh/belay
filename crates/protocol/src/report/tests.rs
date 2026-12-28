use super::*;

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("serializes")
}

fn strings<T: Serialize>(values: &[T]) -> Vec<String> {
    values.iter().map(json).collect()
}

#[test]
fn every_result_value() {
    use ResultKind::*;
    assert_eq!(
        strings(&[
            Started,
            Unchanged,
            Unconfirmed,
            Refused,
            Busy,
            NeedsReboot,
            Ok
        ]),
        [
            r#""started""#,
            r#""unchanged""#,
            r#""unconfirmed""#,
            r#""refused""#,
            r#""busy""#,
            r#""needs-reboot""#,
            r#""ok""#
        ]
    );
}

#[test]
fn every_phase_value() {
    use Phase::*;
    assert_eq!(
        strings(&[
            Activating,
            Checking,
            AwaitingConfirm,
            Confirming,
            Confirmed,
            RollingBack,
            RolledBack
        ]),
        [
            r#""activating""#,
            r#""checking""#,
            r#""awaiting-confirm""#,
            r#""confirming""#,
            r#""confirmed""#,
            r#""rolling-back""#,
            r#""rolled-back""#
        ]
    );
}

#[test]
fn every_reason_kind() {
    use Reason::*;
    let name = || "x.service".to_string();
    assert_eq!(
        strings(&[
            Kernel,
            Initrd,
            KernelModules,
            KernelParams,
            Dtbs,
            InitInterface,
            Inhibitor { name: name() },
            Unit { name: name() },
            Firmware,
            ModuleOptions,
            Fstab,
            Crypttab,
            Trigger { name: name() },
            NotActivated,
        ]),
        [
            r#"{"kind":"kernel"}"#,
            r#"{"kind":"initrd"}"#,
            r#"{"kind":"kernel-modules"}"#,
            r#"{"kind":"kernel-params"}"#,
            r#"{"kind":"dtbs"}"#,
            r#"{"kind":"init-interface"}"#,
            r#"{"kind":"inhibitor","name":"x.service"}"#,
            r#"{"kind":"unit","name":"x.service"}"#,
            r#"{"kind":"firmware"}"#,
            r#"{"kind":"module-options"}"#,
            r#"{"kind":"fstab"}"#,
            r#"{"kind":"crypttab"}"#,
            r#"{"kind":"trigger","name":"x.service"}"#,
            r#"{"kind":"not-activated"}"#,
        ]
    );
}

#[test]
fn every_small_enum_value() {
    assert_eq!(
        strings(&[Goal::Switch, Goal::Test, Goal::Boot]),
        [r#""switch""#, r#""test""#, r#""boot""#]
    );
    assert_eq!(
        strings(&[ConfirmMode::SelfConfirm, ConfirmMode::Remote]),
        [r#""self""#, r#""remote""#]
    );
    assert_eq!(
        strings(&[DecisionLink::Confirmed, DecisionLink::RollingBack]),
        [r#""confirmed""#, r#""rolling-back""#]
    );
    assert_eq!(
        strings(&[
            CheckStatus::Passed,
            CheckStatus::Pending,
            CheckStatus::Failed
        ]),
        [r#""passed""#, r#""pending""#, r#""failed""#]
    );
    use Protection as P;
    assert_eq!(
        strings(&[
            P::Auto,
            P::Counting,
            P::Oneshot,
            P::GrubReboot,
            P::Kexec,
            P::None
        ]),
        [
            r#""auto""#,
            r#""counting""#,
            r#""oneshot""#,
            r#""grub-reboot""#,
            r#""kexec""#,
            r#""none""#
        ]
    );
    use BootCheckState as B;
    assert_eq!(
        strings(&[B::None, B::Pending, B::Passed, B::Failed, B::Skipped]),
        [
            r#""none""#,
            r#""pending""#,
            r#""passed""#,
            r#""failed""#,
            r#""skipped""#
        ]
    );
    use RefusalReason as R;
    assert_eq!(
        strings(&[
            R::Busy,
            R::Locked,
            R::Inhibitors,
            R::InitInterface,
            R::BootSpace,
            R::BeforeTrialHook,
            R::NoEngine
        ]),
        [
            r#""busy""#,
            r#""locked""#,
            r#""inhibitors""#,
            r#""init-interface""#,
            r#""boot-space""#,
            r#""before-trial-hook""#,
            r#""no-engine""#
        ]
    );
}

fn minimal() -> Report {
    Report {
        protocol: 1,
        engine: "0.1.0".into(),
        result: ResultKind::Ok,
        boot_id: "b".into(),
        running: "/nix/store/r".into(),
        booted: "/nix/store/b".into(),
        boot_default: None,
        trial: None,
        boot: None,
        boot_check: None,
        failed_units: vec![],
        restart: None,
        checks: None,
        refusal: None,
    }
}

#[test]
fn absent_options_are_omitted_and_lists_written() {
    assert_eq!(
        json(&minimal()),
        r#"{"protocol":1,"engine":"0.1.0","result":"ok","boot_id":"b","running":"/nix/store/r","booted":"/nix/store/b","failed_units":[]}"#
    );
}

#[test]
fn full_report() {
    let report = Report {
        result: ResultKind::Started,
        boot_default: Some("/nix/store/b".into()),
        trial: Some(TrialReport {
            id: "20261221T101500Z".into(),
            phase: Phase::AwaitingConfirm,
            goal: Goal::Switch,
            confirm: ConfirmMode::Remote,
            old: "/nix/store/o".into(),
            new: "/nix/store/n".into(),
            seconds_left: Some(142),
            stable_for: Some(9),
            decision: None,
            checks: vec![CheckReport {
                name: "router".into(),
                unit: "router-health.service".into(),
                state: CheckStatus::Passed,
                message: None,
            }],
            rollback: Some(RollbackReport {
                clean: false,
                exit: Some(4),
                failed_units: vec!["x.service".into()],
                cause: Some(RollbackCause::TimeLimit),
            }),
            confirm_exit: Some(4),
            message: Some("m".into()),
        }),
        boot: Some(BootReport {
            protection: Protection::Oneshot,
            resolved_from: Some(Protection::Auto),
            staged: None,
            armed: true,
            proof: vec!["p".into()],
            warnings: vec![],
        }),
        boot_check: Some(BootCheckReport {
            state: BootCheckState::None,
            checks: vec![],
        }),
        failed_units: vec!["x.service".into()],
        restart: Some(RestartReport {
            needed: true,
            reasons: vec![
                Reason::Kernel,
                Reason::Unit {
                    name: "held.service".into(),
                },
            ],
        }),
        refusal: Some(Refusal {
            reason: RefusalReason::Busy,
            output: "o".into(),
        }),
        ..minimal()
    };
    let text = json(&report);
    assert_eq!(
        text,
        concat!(
            r#"{"protocol":1,"engine":"0.1.0","result":"started","boot_id":"b","running":"/nix/store/r","booted":"/nix/store/b","boot_default":"/nix/store/b","#,
            r#""trial":{"id":"20261221T101500Z","phase":"awaiting-confirm","goal":"switch","confirm":"remote","old":"/nix/store/o","new":"/nix/store/n","seconds_left":142,"stable_for":9,"#,
            r#""checks":[{"name":"router","unit":"router-health.service","state":"passed"}],"rollback":{"clean":false,"exit":4,"failed_units":["x.service"],"cause":"time-limit"},"confirm_exit":4,"message":"m"},"#,
            r#""boot":{"protection":"oneshot","resolved_from":"auto","armed":true,"proof":["p"],"warnings":[]},"#,
            r#""boot_check":{"state":"none","checks":[]},"failed_units":["x.service"],"#,
            r#""restart":{"needed":true,"reasons":[{"kind":"kernel"},{"kind":"unit","name":"held.service"}]},"#,
            r#""refusal":{"reason":"busy","output":"o"}}"#
        )
    );
    let back: Report = serde_json::from_str(&text).expect("reads its own output");
    assert_eq!(back, report);
}

#[test]
fn a_newer_engine_is_read_tolerantly() {
    let text = r#"{"protocol":1,"engine":"9.0.0","result":"teleported","boot_id":"b",
        "running":"r","booted":"b","boot_default":null,"new_top_level":{"x":1},
        "trial":{"id":"i","phase":"levitating","goal":"hover","confirm":"telepathic","old":"o","new":"n",
          "decision":"maybe","extra":true,
          "checks":[{"name":"c","unit":"u","state":"flaky","since":3}]},
        "boot":{"protection":"limine","armed":false,"resolved_from":"auto"},
        "boot_check":{"state":"sleeping"},
        "restart":{"needed":true,"reasons":[{"kind":"cosmic-ray","strength":9},{"kind":"unit","name":"u","pid":1}]},
        "refusal":{"reason":"tired"}}"#;
    let report: Report = serde_json::from_str(text).expect("tolerant read");
    assert_eq!(report.result, ResultKind::Unknown);
    assert_eq!(report.boot_default, None);
    assert!(report.failed_units.is_empty());
    let trial = report.trial.expect("trial");
    assert_eq!(trial.phase, Phase::Unknown);
    assert_eq!(trial.goal, Goal::Unknown);
    assert_eq!(trial.confirm, ConfirmMode::Unknown);
    assert_eq!(trial.decision, Some(DecisionLink::Unknown));
    assert_eq!(trial.checks[0].state, CheckStatus::Unknown);
    let boot = report.boot.expect("boot");
    assert_eq!(boot.protection, Protection::Unknown);
    assert_eq!(boot.resolved_from, Some(Protection::Auto));
    assert_eq!(
        report.boot_check.expect("boot check").state,
        BootCheckState::Unknown
    );
    assert_eq!(
        report.restart.expect("restart").reasons,
        [Reason::Unknown, Reason::Unit { name: "u".into() }]
    );
    let refusal = report.refusal.expect("refusal");
    assert_eq!(refusal.reason, RefusalReason::Unknown);
    assert_eq!(refusal.output, "");
}

#[test]
fn the_report_is_the_last_json_line() {
    let stdout = "activating the configuration...\n{\"protocol\":1,\"engine\":\"1.0.0\",\
        \"result\":\"ok\",\"boot_id\":\"b\",\"running\":\"/r\",\"booted\":\"/r\"}\n";
    let report = Report::last_in(stdout).unwrap();
    assert_eq!(report.running, "/r");
    assert!(Report::last_in("no report\n").is_none());
    assert!(Report::last_in("{not json\n").is_none());
}
