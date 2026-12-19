use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PathStatus {
    Unknown,
    Ready,
    NotReady,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PathsStatus {
    pub ingress0: PathStatus,
    pub normalized: PathStatus,
}

impl Default for PathsStatus {
    fn default() -> Self {
        Self {
            ingress0: PathStatus::Unknown,
            normalized: PathStatus::Unknown,
        }
    }
}
