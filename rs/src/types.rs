use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum UpdateResultCode {
    NotStarted,
    InProgress,
    Succeeded,
    SucceededWithErrors,
    Failed,
    Aborted,
}

impl UpdateResultCode {
    /// Returns true if the update was installed (possibly with minor issues).
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Succeeded | Self::SucceededWithErrors)
    }
}

impl From<i32> for UpdateResultCode {
    fn from(code: i32) -> Self {
        match code {
            0 => Self::NotStarted,
            1 => Self::InProgress,
            2 => Self::Succeeded,
            3 => Self::SucceededWithErrors,
            4 => Self::Failed,
            5 => Self::Aborted,
            _ => Self::Failed,
        }
    }
}

impl std::fmt::Display for UpdateResultCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotStarted => write!(f, "NotStarted"),
            Self::InProgress => write!(f, "InProgress"),
            Self::Succeeded => write!(f, "Succeeded"),
            Self::SucceededWithErrors => write!(f, "SucceededWithErrors"),
            Self::Failed => write!(f, "Failed"),
            Self::Aborted => write!(f, "Aborted"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub kb_id: String,
    pub title: String,
    pub size_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInstallResult {
    pub kb_id: String,
    pub title: String,
    pub result_code: UpdateResultCode,
    pub hresult: i32,
    pub reboot_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeUpdateResult {
    pub node_name: String,
    pub drain_succeeded: bool,
    pub update_succeeded: bool,
    pub reboot_succeeded: bool,
    pub resume_succeeded: bool,
    pub updates: Vec<UpdateInstallResult>,
    pub error: Option<String>,
    pub duration_secs: f64,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version_after: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CauRunReport {
    pub cluster_name: String,
    pub start_time: String,
    pub end_time: String,
    pub duration_secs: f64,
    pub total_nodes: usize,
    pub succeeded_nodes: usize,
    pub failed_nodes: usize,
    pub skipped_nodes: usize,
    pub node_results: Vec<NodeUpdateResult>,
}

// ---- RPC argument / result types ----
// These are serialized as JSON inside TypedValue when calling remote agent handlers.

#[derive(Debug, Serialize, Deserialize)]
pub struct ScanArgs {
    pub query: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct InstallArgs {
    pub query: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthCheckArgs {
    pub since: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthCheckResult {
    pub reboots: u32,
    pub bsods: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StorageCheckArgs {
    pub cluster: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StorageCheckResult {
    pub healthy: bool,
    pub details: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BootTimeArgs {}

#[derive(Debug, Serialize, Deserialize)]
pub struct BootTimeResult {
    pub last_boot_time: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MaintenanceValidationArgs {
    pub node_name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MaintenanceValidationResult {
    pub safe: bool,
    pub return_value: u32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsVersionArgs {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsVersionResult {
    pub version: String,
    pub build: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StopServiceArgs {
    pub service_name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StopServiceResult {
    pub stopped: bool,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RebootArgs {
    pub delay_secs: u32,
    pub reason: String,
}
