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
