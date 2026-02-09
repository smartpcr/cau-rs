//! RPC argument and result types for agent handlers.
//! These mirror the types in rs/src/types.rs for JSON wire compatibility.

use serde::{Deserialize, Serialize};

// ---- WUA types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanArgs {
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallArgs {
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum UpdateResultCode {
    NotStarted,
    InProgress,
    Succeeded,
    SucceededWithErrors,
    Failed,
    Aborted,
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

// ---- Health check types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckArgs {
    pub since: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckResult {
    pub reboots: u32,
    pub bsods: u32,
}

// ---- Storage types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageCheckArgs {
    pub cluster: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageCheckResult {
    pub healthy: bool,
    pub details: Vec<String>,
}

// ---- Boot time types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootTimeArgs {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootTimeResult {
    /// CIM_DATETIME format: "yyyyMMddHHmmss.ffffff±UUU"
    /// Lexicographic comparison is safe for ordering.
    pub last_boot_time: String,
}

// ---- Storage maintenance validation types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaintenanceValidationArgs {
    /// Node name to validate (used to find the MSFT_StorageScaleUnit).
    pub node_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaintenanceValidationResult {
    /// True if S2D can safely tolerate losing this node.
    pub safe: bool,
    /// CIM method return value (0 = OK).
    pub return_value: u32,
    /// Human-readable detail.
    pub message: String,
}

// ---- OS version types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsVersionArgs {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsVersionResult {
    /// e.g. "10.0.20348"
    pub version: String,
    /// e.g. "20348"
    pub build: String,
}

// ---- Service control types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopServiceArgs {
    pub service_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopServiceResult {
    pub stopped: bool,
    pub message: String,
}

// ---- Reboot types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebootArgs {
    pub delay_secs: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebootResult {
    pub initiated: bool,
}
