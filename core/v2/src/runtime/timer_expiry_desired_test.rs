use super::super::*;

#[test]
fn settling_timer_expiry_clears_desired_and_reports_stopped() {
    let mut supervisor =
        Supervisor::new(Vec::<TaskSpec>::new()).expect("empty supervisor");
    let _ = supervisor.apply_desired(DesiredCommand::StartEgress);
    assert!(supervisor.egress_desired());

    settle_timer_expiry(&mut supervisor);

    assert!(
        !supervisor.egress_desired(),
        "timer expiry must commit desired=stopped so /status cannot lie"
    );
    assert_eq!(supervisor.actual_egress(), ActualEgress::Stopped);
}
