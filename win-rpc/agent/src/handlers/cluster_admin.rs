//! Cluster administration handlers for upgrade and maintenance steps.
//!
//! - `system.set_cluster_functional_level`: Updates the cluster functional level
//!   after all nodes have been upgraded to a new OS version.
//! - `system.update_storage_pool`: Updates S2D storage pool version after the
//!   cluster functional level has been raised.
//! - `system.detect_vhdx_boot`: Detects whether the OS boots from a VHD/VHDX file.
//! - `system.suspend_bitlocker`: Suspends Bitlocker protection for a reboot cycle.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

// ---- SetClusterFunctionalLevelHandler ----

pub struct SetClusterFunctionalLevelHandler;

#[async_trait]
impl RpcHandler for SetClusterFunctionalLevelHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let _parsed: ClusterFunctionalLevelArgs = serde_json::from_str(json)?;
        let result = tokio::task::spawn_blocking(set_cluster_functional_level_impl)
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("set_cluster_functional_level: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.set_cluster_functional_level".into(),
            description: "Update cluster functional level after OS rolling upgrade".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn set_cluster_functional_level_impl() -> anyhow::Result<ClusterFunctionalLevelResult> {
    use std::process::Command;

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Update-ClusterFunctionalLevel -Force -ErrorAction Stop | Out-String",
        ])
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if output.status.success() {
        Ok(ClusterFunctionalLevelResult {
            success: true,
            message: if stdout.is_empty() {
                "Cluster functional level updated successfully".into()
            } else {
                stdout
            },
        })
    } else {
        Ok(ClusterFunctionalLevelResult {
            success: false,
            message: format!("Update-ClusterFunctionalLevel failed: {}", stderr),
        })
    }
}

#[cfg(not(windows))]
fn set_cluster_functional_level_impl() -> anyhow::Result<ClusterFunctionalLevelResult> {
    anyhow::bail!("Update-ClusterFunctionalLevel is only available on Windows")
}

// ---- UpdateStoragePoolHandler ----

pub struct UpdateStoragePoolHandler;

#[async_trait]
impl RpcHandler for UpdateStoragePoolHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let _parsed: UpdateStoragePoolArgs = serde_json::from_str(json)?;
        let result = tokio::task::spawn_blocking(update_storage_pool_impl)
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("update_storage_pool: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.update_storage_pool".into(),
            description: "Update S2D storage pool version after cluster functional level upgrade"
                .into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn update_storage_pool_impl() -> anyhow::Result<UpdateStoragePoolResult> {
    use std::process::Command;

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-StoragePool | Where-Object IsPrimordial -eq $false | \
             Update-StoragePool -Confirm:$false -ErrorAction Stop | Out-String",
        ])
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if output.status.success() {
        Ok(UpdateStoragePoolResult {
            success: true,
            message: if stdout.is_empty() {
                "Storage pool version updated successfully".into()
            } else {
                stdout
            },
        })
    } else {
        Ok(UpdateStoragePoolResult {
            success: false,
            message: format!("Update-StoragePool failed: {}", stderr),
        })
    }
}

#[cfg(not(windows))]
fn update_storage_pool_impl() -> anyhow::Result<UpdateStoragePoolResult> {
    anyhow::bail!("Update-StoragePool is only available on Windows")
}

// ---- DetectVhdxBootHandler ----

pub struct DetectVhdxBootHandler;

#[async_trait]
impl RpcHandler for DetectVhdxBootHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let _parsed: VhdxBootCheckArgs = serde_json::from_str(json)?;
        let result = tokio::task::spawn_blocking(detect_vhdx_boot_impl)
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("detect_vhdx_boot: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.detect_vhdx_boot".into(),
            description: "Detect whether the OS boots from a VHD/VHDX file".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn detect_vhdx_boot_impl() -> anyhow::Result<VhdxBootCheckResult> {
    use std::process::Command;

    // Check if the boot disk is "File Backed Virtual" (VHD/VHDX).
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$d = Get-Disk | Where-Object IsBoot -eq $true; \
             $info = \"BusType=$($d.BusType) Model=$($d.Model) Size=$([math]::Round($d.Size/1GB,1))GB\"; \
             if ($d.BusType -eq 'File Backed Virtual') { \"VHDX|$info\" } else { \"DISK|$info\" }",
        ])
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();

    if stdout.starts_with("VHDX|") {
        Ok(VhdxBootCheckResult {
            is_vhdx_boot: true,
            boot_disk_info: stdout.trim_start_matches("VHDX|").to_string(),
        })
    } else if stdout.starts_with("DISK|") {
        Ok(VhdxBootCheckResult {
            is_vhdx_boot: false,
            boot_disk_info: stdout.trim_start_matches("DISK|").to_string(),
        })
    } else {
        // Couldn't determine — assume physical disk.
        Ok(VhdxBootCheckResult {
            is_vhdx_boot: false,
            boot_disk_info: format!("Could not determine boot disk type: {}", stdout),
        })
    }
}

#[cfg(not(windows))]
fn detect_vhdx_boot_impl() -> anyhow::Result<VhdxBootCheckResult> {
    anyhow::bail!("VHDX boot detection is only available on Windows")
}

// ---- SuspendBitlockerHandler ----

pub struct SuspendBitlockerHandler;

#[async_trait]
impl RpcHandler for SuspendBitlockerHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let parsed: SuspendBitlockerArgs = serde_json::from_str(json)?;
        let result =
            tokio::task::spawn_blocking(move || {
                suspend_bitlocker_impl(&parsed.mount_point, parsed.reboot_count)
            })
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("suspend_bitlocker: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.suspend_bitlocker".into(),
            description: "Suspend Bitlocker protection for one or more reboot cycles".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn suspend_bitlocker_impl(
    mount_point: &str,
    reboot_count: u32,
) -> anyhow::Result<SuspendBitlockerResult> {
    use std::process::Command;

    // First check if Bitlocker is enabled on the volume.
    let check_output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "$vol = Get-BitLockerVolume -MountPoint '{}' -ErrorAction SilentlyContinue; \
                 if ($vol) {{ $vol.ProtectionStatus.ToString() }} else {{ 'NotFound' }}",
                mount_point.replace('\'', "''")
            ),
        ])
        .output()?;

    let status = String::from_utf8_lossy(&check_output.stdout)
        .trim()
        .to_string();

    if status == "NotFound" || status == "Off" {
        return Ok(SuspendBitlockerResult {
            suspended: true,
            message: format!(
                "Bitlocker not active on '{}' (status: {}) — no action needed",
                mount_point, status
            ),
        });
    }

    // Suspend Bitlocker for the specified number of reboot cycles.
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Suspend-BitLocker -MountPoint '{}' -RebootCount {} -ErrorAction Stop | Out-String",
                mount_point.replace('\'', "''"),
                reboot_count
            ),
        ])
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if output.status.success() {
        Ok(SuspendBitlockerResult {
            suspended: true,
            message: format!(
                "Bitlocker suspended on '{}' for {} reboot(s){}",
                mount_point,
                reboot_count,
                if stdout.is_empty() {
                    String::new()
                } else {
                    format!(": {}", stdout)
                }
            ),
        })
    } else {
        Ok(SuspendBitlockerResult {
            suspended: false,
            message: format!("Suspend-BitLocker failed on '{}': {}", mount_point, stderr),
        })
    }
}

#[cfg(not(windows))]
fn suspend_bitlocker_impl(
    _mount_point: &str,
    _reboot_count: u32,
) -> anyhow::Result<SuspendBitlockerResult> {
    anyhow::bail!("Suspend-BitLocker is only available on Windows")
}
