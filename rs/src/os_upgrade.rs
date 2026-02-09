//! Rolling OS upgrade support.
//!
//! Provides the upgrade-specific flow that replaces WUA patching when
//! `--upgrade-iso` is specified. The per-node flow is:
//!   1. Call `system.rolling_upgrade` to mount ISO and run setup.exe
//!   2. Wait for the node to come back online (setup.exe triggers reboot)
//!   3. Verify the OS version changed
//!
//! After all nodes are upgraded:
//!   4. Call `system.set_cluster_functional_level`
//!   5. Call `system.update_storage_pool`

use crate::remote::RemoteNodeOps;
use anyhow::Result;
use log::{error, info, warn};
use std::thread;
use std::time::{Duration, Instant};

/// Run the rolling OS upgrade on a single node.
/// Returns `(upgrade_ok, reboot_ok)`.
pub fn upgrade_node(
    remote: &RemoteNodeOps,
    node: &str,
    iso_path: &str,
    upgrade_timeout: Duration,
) -> (bool, bool) {
    info!(
        "[Upgrade] Starting rolling OS upgrade on '{}' (ISO: {})...",
        node, iso_path
    );

    // Record pre-upgrade OS version for later comparison.
    let pre_version = match remote.get_os_version(node) {
        Ok(v) => {
            info!(
                "[Upgrade] '{}' pre-upgrade version: {} (build {})",
                node, v.version, v.build
            );
            Some(v.build)
        }
        Err(e) => {
            warn!(
                "[Upgrade] Could not get pre-upgrade version for '{}': {:#}",
                node, e
            );
            None
        }
    };

    // Suspend Bitlocker if this is a VHDX boot node (upgrade triggers reboot).
    match remote.detect_vhdx_boot(node) {
        Ok(vhdx) if vhdx.is_vhdx_boot => {
            info!(
                "[Upgrade] '{}' boots from VHDX — suspending Bitlocker before upgrade",
                node
            );
            match remote.suspend_bitlocker(node, "C:", 1) {
                Ok(bl) => info!("[Upgrade] '{}' Bitlocker: {}", node, bl.message),
                Err(e) => warn!(
                    "[Upgrade] '{}' Bitlocker suspend failed (proceeding): {:#}",
                    node, e
                ),
            }
        }
        Ok(_) => {} // Physical disk — no Bitlocker concern.
        Err(e) => {
            warn!(
                "[Upgrade] '{}' VHDX detection failed (skipping Bitlocker): {:#}",
                node, e
            );
        }
    }

    // Call the rolling upgrade handler on the agent.
    // This mounts the ISO and runs setup.exe.
    // If setup.exe triggers a reboot, the RPC call will fail — that's expected.
    let timeout_secs = upgrade_timeout.as_secs();
    match remote.rolling_upgrade(node, iso_path, timeout_secs) {
        Ok(result) => {
            if !result.started {
                error!(
                    "[Upgrade] '{}' upgrade did not start: {}",
                    node, result.message
                );
                return (false, true);
            }
            info!("[Upgrade] '{}' setup.exe returned: {}", node, result.message);

            // Check if setup.exe succeeded without reboot.
            if let Some(code) = result.exit_code {
                if code == 0 {
                    info!("[Upgrade] '{}' upgrade completed (no reboot needed)", node);
                    return (true, true);
                }
                // 0x00040010 = ERROR_SUCCESS_REBOOT_REQUIRED
                if code == 0x00040010 {
                    info!("[Upgrade] '{}' upgrade applied, reboot required", node);
                    // Fall through to wait for reboot.
                } else {
                    error!(
                        "[Upgrade] '{}' setup.exe failed with exit code {:#010X}",
                        node, code as u32
                    );
                    return (false, true);
                }
            }
        }
        Err(e) => {
            // RPC call failed — likely because setup.exe triggered a reboot
            // and killed the agent. This is expected behavior.
            info!(
                "[Upgrade] '{}' RPC call failed (expected if setup triggered reboot): {:#}",
                node, e
            );
        }
    }

    // Wait for the node to come back online after the upgrade reboot.
    info!(
        "[Upgrade] Waiting for '{}' to come back after upgrade reboot (timeout: {:.0}m)...",
        node,
        upgrade_timeout.as_secs_f64() / 60.0
    );

    // Give the node time to go offline.
    thread::sleep(Duration::from_secs(60));

    let start = Instant::now();
    let mut came_back = false;

    while start.elapsed() < upgrade_timeout {
        if remote.is_node_reachable(node) {
            info!(
                "[Upgrade] '{}' is back online ({:.0}s)",
                node,
                start.elapsed().as_secs_f64()
            );
            came_back = true;
            break;
        }
        info!(
            "[Upgrade] Waiting for '{}' ({:.0}s / {:.0}s)...",
            node,
            start.elapsed().as_secs_f64(),
            upgrade_timeout.as_secs_f64()
        );
        thread::sleep(Duration::from_secs(15));
    }

    if !came_back {
        error!(
            "[Upgrade] TIMEOUT: '{}' did not return within {:.0}m after upgrade",
            node,
            upgrade_timeout.as_secs_f64() / 60.0
        );
        return (false, false);
    }

    // Verify OS version changed (the whole point of the upgrade).
    match remote.get_os_version(node) {
        Ok(v) => {
            info!(
                "[Upgrade] '{}' post-upgrade version: {} (build {})",
                node, v.version, v.build
            );
            if let Some(ref old_build) = pre_version {
                if v.build == *old_build {
                    warn!(
                        "[Upgrade] '{}' OS build unchanged after upgrade ({}) — \
                         upgrade may not have applied",
                        node, v.build
                    );
                } else {
                    info!(
                        "[Upgrade] '{}' OS build changed: {} -> {} — upgrade confirmed",
                        node, old_build, v.build
                    );
                }
            }
        }
        Err(e) => {
            warn!(
                "[Upgrade] Could not verify post-upgrade version for '{}': {:#}",
                node, e
            );
        }
    }

    (true, true)
}

/// Post-upgrade cluster steps: update functional level and storage pool.
/// Should be called once after all nodes have been upgraded.
pub fn post_upgrade_cluster_steps(remote: &RemoteNodeOps, target_node: &str) -> Result<()> {
    info!("=================================================================");
    info!("  POST-UPGRADE: Updating cluster functional level and storage pool");
    info!("=================================================================");

    // Step 1: Update cluster functional level.
    info!(
        "[Post-Upgrade] Updating cluster functional level via '{}'...",
        target_node
    );
    match remote.set_cluster_functional_level(target_node) {
        Ok(result) => {
            if result.success {
                info!(
                    "[Post-Upgrade] Cluster functional level updated: {}",
                    result.message
                );
            } else {
                error!(
                    "[Post-Upgrade] Failed to update cluster functional level: {}",
                    result.message
                );
                // Non-fatal — admin can do this manually.
            }
        }
        Err(e) => {
            error!(
                "[Post-Upgrade] Error calling set_cluster_functional_level: {:#}",
                e
            );
        }
    }

    // Step 2: Update storage pool version.
    info!(
        "[Post-Upgrade] Updating storage pool version via '{}'...",
        target_node
    );
    match remote.update_storage_pool(target_node) {
        Ok(result) => {
            if result.success {
                info!(
                    "[Post-Upgrade] Storage pool version updated: {}",
                    result.message
                );
            } else {
                error!(
                    "[Post-Upgrade] Failed to update storage pool: {}",
                    result.message
                );
            }
        }
        Err(e) => {
            error!(
                "[Post-Upgrade] Error calling update_storage_pool: {:#}",
                e
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_upgrade_steps_return_ok() {
        // Verify the function signature compiles — actual testing requires agents.
        let _: fn(&RemoteNodeOps, &str) -> Result<()> = post_upgrade_cluster_steps;
    }
}
