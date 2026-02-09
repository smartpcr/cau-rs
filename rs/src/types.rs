use crate::error_classifier::ErrorCategory;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_category: Option<ErrorCategory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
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

#[derive(Debug, Serialize, Deserialize)]
pub struct ScriptArgs {
    pub path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_script_timeout")]
    pub timeout_secs: u64,
}

fn default_script_timeout() -> u64 {
    300
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ScriptResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

// ---- Rolling OS upgrade types ----

#[derive(Debug, Serialize, Deserialize)]
pub struct RollingUpgradeArgs {
    pub iso_path: String,
    #[serde(default)]
    pub extra_setup_args: Vec<String>,
    #[serde(default = "default_upgrade_timeout")]
    pub timeout_secs: u64,
}

fn default_upgrade_timeout() -> u64 {
    7200
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RollingUpgradeResult {
    pub started: bool,
    pub exit_code: Option<i32>,
    pub drive_letter: Option<String>,
    pub message: String,
}

// ---- Cluster admin types ----

#[derive(Debug, Serialize, Deserialize)]
pub struct ClusterFunctionalLevelArgs {}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClusterFunctionalLevelResult {
    pub success: bool,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UpdateStoragePoolArgs {}

#[derive(Debug, Serialize, Deserialize)]
pub struct UpdateStoragePoolResult {
    pub success: bool,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VhdxBootCheckArgs {}

#[derive(Debug, Serialize, Deserialize)]
pub struct VhdxBootCheckResult {
    pub is_vhdx_boot: bool,
    pub boot_disk_info: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SuspendBitlockerArgs {
    #[serde(default = "default_mount_point")]
    pub mount_point: String,
    #[serde(default = "default_reboot_count")]
    pub reboot_count: u32,
}

fn default_mount_point() -> String {
    "C:".into()
}

fn default_reboot_count() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SuspendBitlockerResult {
    pub suspended: bool,
    pub message: String,
}

// ---- Firewall configuration types ----

#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigureFirewallArgs {
    #[serde(default = "default_firewall_rule_name")]
    pub rule_name: String,
    #[serde(default = "default_firewall_port")]
    pub port: u16,
}

fn default_firewall_rule_name() -> String {
    "WinRPC Agent".into()
}

fn default_firewall_port() -> u16 {
    50051
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigureFirewallResult {
    pub success: bool,
    pub already_existed: bool,
    pub message: String,
}
