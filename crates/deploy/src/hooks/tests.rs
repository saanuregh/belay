use super::*;

#[test]
fn only_hooks_before_a_change_stop_the_run() {
    assert!(Point::BeforeRun.stops());
    assert!(Point::BeforeBuild.stops());
    assert!(Point::BeforeActivate.stops());
    assert!(!Point::AfterHost.stops());
    assert!(!Point::AfterRun.stops());
}
