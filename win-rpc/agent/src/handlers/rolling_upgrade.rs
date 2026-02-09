//! Rolling OS upgrade handler.
//!
//! Mounts an ISO image, runs setup.exe with `/auto upgrade /quiet` flags,
//! and returns the result. If setup.exe triggers a reboot during the upgrade,
//! the agent process will be killed and the RPC call will fail — the orchestrator
//! handles this by polling for the node to come back with the new OS version.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct RollingUpgradeHandler;

#[async_trait]
impl RpcHandler for RollingUpgradeHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let parsed: RollingUpgradeArgs = serde_json::from_str(json)?;
        let result = tokio::task::spawn_blocking(move || {
            rolling_upgrade_impl(&parsed.iso_path, &parsed.extra_setup_args, parsed.timeout_secs)
        })
        .await
        .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
        .map_err(|e| RpcError::Internal(format!("rolling_upgrade: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.rolling_upgrade".into(),
            description: "Mount ISO and run setup.exe for in-place OS upgrade".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn rolling_upgrade_impl(
    iso_path: &str,
    extra_args: &[String],
    timeout_secs: u64,
) -> anyhow::Result<RollingUpgradeResult> {
    use std::process::Command;
    use std::time::{Duration, Instant};

    // Validate ISO path exists.
    if !std::path::Path::new(iso_path).exists() {
        return Ok(RollingUpgradeResult {
            started: false,
            exit_code: None,
            drive_letter: None,
            message: format!("ISO file not found: {}", iso_path),
        });
    }

    // Mount ISO via PowerShell Mount-DiskImage.
    // Returns the drive letter of the mounted volume.
    let mount_output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "$img = Mount-DiskImage -ImagePath '{}' -PassThru; \
                 ($img | Get-Volume).DriveLetter",
                iso_path.replace('\'', "''")
            ),
        ])
        .output()?;

    if !mount_output.status.success() {
        let stderr = String::from_utf8_lossy(&mount_output.stderr);
        return Ok(RollingUpgradeResult {
            started: false,
            exit_code: None,
            drive_letter: None,
            message: format!("Failed to mount ISO: {}", stderr.trim()),
        });
    }

    let drive_letter = String::from_utf8_lossy(&mount_output.stdout)
        .trim()
        .to_string();

    if drive_letter.is_empty() {
        return Ok(RollingUpgradeResult {
            started: false,
            exit_code: None,
            drive_letter: None,
            message: "Mount-DiskImage succeeded but no drive letter returned".into(),
        });
    }

    let drive = format!("{}:", drive_letter);
    let setup_path = format!("{}\\setup.exe", drive);

    if !std::path::Path::new(&setup_path).exists() {
        // Dismount before returning error.
        let _ = dismount_iso(iso_path);
        return Ok(RollingUpgradeResult {
            started: false,
            exit_code: None,
            drive_letter: Some(drive),
            message: format!("setup.exe not found at {}", setup_path),
        });
    }

    // Build setup.exe arguments.
    let mut setup_args = vec![
        "/auto".to_string(),
        "upgrade".to_string(),
        "/quiet".to_string(),
        "/dynamicupdate".to_string(),
        "disable".to_string(),
        "/compat".to_string(),
        "ignorewarning".to_string(),
        "/copylogs".to_string(),
        r"C:\Windows\Temp\OsUpgradeLogs".to_string(),
    ];
    setup_args.extend_from_slice(extra_args);

    // Run setup.exe. This may take hours and may reboot the machine.
    let mut child = Command::new(&setup_path).args(&setup_args).spawn()?;

    let start = Instant::now();
    let timeout = if timeout_secs > 0 {
        Duration::from_secs(timeout_secs)
    } else {
        Duration::from_secs(u64::MAX / 2)
    };

    // Poll until completion or timeout.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // setup.exe completed (may have succeeded or failed without reboot).
                let code = status.code().unwrap_or(-1);
                let _ = dismount_iso(iso_path);

                let msg = match code {
                    0 => "OS upgrade completed successfully".to_string(),
                    0x00040010 => {
                        // ERROR_SUCCESS_REBOOT_REQUIRED — setup says reboot needed.
                        "OS upgrade applied — reboot required to complete".to_string()
                    }
                    _ => format!("setup.exe exited with code {:#010X}", code as u32),
                };

                return Ok(RollingUpgradeResult {
                    started: true,
                    exit_code: Some(code),
                    drive_letter: Some(drive),
                    message: msg,
                });
            }
            Ok(None) => {
                // Still running — check timeout.
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = dismount_iso(iso_path);
                    return Ok(RollingUpgradeResult {
                        started: true,
                        exit_code: None,
                        drive_letter: Some(drive),
                        message: format!("setup.exe timed out after {}s", timeout_secs),
                    });
                }
                std::thread::sleep(Duration::from_secs(10));
            }
            Err(e) => {
                let _ = dismount_iso(iso_path);
                anyhow::bail!("Error waiting for setup.exe: {}", e);
            }
        }
    }
}

#[cfg(windows)]
fn dismount_iso(iso_path: &str) -> anyhow::Result<()> {
    use std::process::Command;

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Dismount-DiskImage -ImagePath '{}'",
                iso_path.replace('\'', "''")
            ),
        ])
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("Dismount-DiskImage failed: {}", stderr.trim());
    }
    Ok(())
}

#[cfg(not(windows))]
fn rolling_upgrade_impl(
    _iso_path: &str,
    _extra_args: &[String],
    _timeout_secs: u64,
) -> anyhow::Result<RollingUpgradeResult> {
    anyhow::bail!("Rolling OS upgrade is only available on Windows")
}
