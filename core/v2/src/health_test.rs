    use super::*;
    use crate::supervisor::task::SupervisorState;

    #[test]
    fn supervisor_state_maps_to_every_health_variant() {
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Starting),
            SupervisorHealth::Starting
        );
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Healthy),
            SupervisorHealth::Healthy
        );
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Degraded),
            SupervisorHealth::Degraded
        );
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Failed),
            SupervisorHealth::Failed
        );
    }
