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

// ---- Script runner types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptArgs {
    /// Path to the script/executable to run.
    pub path: String,
    /// Arguments to pass to the script.
    #[serde(default)]
    pub args: Vec<String>,
    /// Timeout in seconds (0 = no timeout).
    #[serde(default = "default_script_timeout")]
    pub timeout_secs: u64,
}

fn default_script_timeout() -> u64 {
    300
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

// ---- Rolling OS upgrade types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollingUpgradeArgs {
    /// Path to the ISO file (UNC or local path on the node).
    pub iso_path: String,
    /// Additional arguments for setup.exe (optional).
    #[serde(default)]
    pub extra_setup_args: Vec<String>,
    /// Timeout in seconds for setup.exe to complete (0 = no timeout).
    #[serde(default = "default_upgrade_timeout")]
    pub timeout_secs: u64,
}

fn default_upgrade_timeout() -> u64 {
    7200 // 2 hours
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollingUpgradeResult {
    /// Whether the upgrade was started successfully.
    pub started: bool,
    /// setup.exe exit code (None if setup triggered reboot or timed out).
    pub exit_code: Option<i32>,
    /// Drive letter of the mounted ISO (e.g. "D:").
    pub drive_letter: Option<String>,
    /// Human-readable status message.
    pub message: String,
}

// ---- Cluster admin types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterFunctionalLevelArgs {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterFunctionalLevelResult {
    pub success: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStoragePoolArgs {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStoragePoolResult {
    pub success: bool,
    pub message: String,
}

// ---- VHDX boot detection types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VhdxBootCheckArgs {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VhdxBootCheckResult {
    /// True if the OS boots from a VHD/VHDX file.
    pub is_vhdx_boot: bool,
    /// Descriptive info about the boot disk.
    pub boot_disk_info: String,
}

// ---- Bitlocker suspend types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuspendBitlockerArgs {
    /// Mount point to suspend (default: "C:").
    #[serde(default = "default_mount_point")]
    pub mount_point: String,
    /// Number of reboots to suspend protection for (default: 1).
    #[serde(default = "default_reboot_count")]
    pub reboot_count: u32,
}

fn default_mount_point() -> String {
    "C:".into()
}

fn default_reboot_count() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuspendBitlockerResult {
    /// True if Bitlocker was suspended (or was already off).
    pub suspended: bool,
    pub message: String,
}

// ---- Firewall configuration types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigureFirewallArgs {
    /// Firewall rule name (default: "WinRPC Agent").
    #[serde(default = "default_firewall_rule_name")]
    pub rule_name: String,
    /// TCP port to allow (default: 50051).
    #[serde(default = "default_firewall_port")]
    pub port: u16,
}

fn default_firewall_rule_name() -> String {
    "WinRPC Agent".into()
}

fn default_firewall_port() -> u16 {
    50051
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigureFirewallResult {
    /// True if the rule was created or already existed.
    pub success: bool,
    /// Whether the rule already existed (idempotent).
    pub already_existed: bool,
    pub message: String,
}
