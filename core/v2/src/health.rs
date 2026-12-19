pub use strimserver_status_types::{
    ControlHealth, GpuHealth, HealthReason, HealthSnapshot, HealthStatus, SrtHealth,
    SupervisorHealth,
};

impl From<crate::supervisor::task::SupervisorState> for SupervisorHealth {
    fn from(state: crate::supervisor::task::SupervisorState) -> Self {
        use crate::supervisor::task::SupervisorState;
        match state {
            SupervisorState::Starting => Self::Starting,
            SupervisorState::Healthy => Self::Healthy,
            SupervisorState::Degraded => Self::Degraded,
            SupervisorState::Failed => Self::Failed,
        }
    }
}

#[cfg(test)]
#[path = "health_test.rs"]
mod tests;
