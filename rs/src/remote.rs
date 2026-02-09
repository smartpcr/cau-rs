use crate::rpc::BlockingRpcClient;
use crate::types::{
    BootTimeArgs, BootTimeResult, ClusterFunctionalLevelArgs, ClusterFunctionalLevelResult,
    ConfigureFirewallArgs, ConfigureFirewallResult, HealthCheckArgs, HealthCheckResult,
    MaintenanceValidationArgs, MaintenanceValidationResult, OsVersionArgs, OsVersionResult,
    RebootArgs, RollingUpgradeArgs, RollingUpgradeResult, ScriptArgs, ScriptResult,
    StopServiceArgs, StopServiceResult, SuspendBitlockerArgs, SuspendBitlockerResult,
    UpdateStoragePoolArgs, UpdateStoragePoolResult, VhdxBootCheckArgs, VhdxBootCheckResult,
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use log::{error, info, warn};
use std::thread;
use std::time::{Duration, Instant};

pub struct RemoteNodeOps {
    rpc: BlockingRpcClient,
}

impl RemoteNodeOps {
    pub fn new(rpc: BlockingRpcClient) -> Self {
        Self { rpc }
    }

    /// Query the node's LastBootUpTime via the agent.
    fn get_boot_time(&self, node_name: &str) -> Result<String> {
        let result: BootTimeResult =
            self.rpc.call(node_name, "system.get_boot_time", &BootTimeArgs {})?;
        Ok(result.last_boot_time)
    }

    /// Initiate remote reboot via the agent and wait for the node to come back online.
    /// Confirms reboot by comparing LastBootUpTime before and after.
    /// Falls back to ping-only if the boot time handler is unavailable.
    pub fn reboot_and_wait(&self, node_name: &str, timeout: Duration) -> Result<bool> {
        info!("[Reboot] Initiating reboot on '{}' via agent...", node_name);

        // Record pre-reboot boot time for confirmation.
        let pre_boot_time = match self.get_boot_time(node_name) {
            Ok(t) => {
                info!("[Reboot] '{}' LastBootUpTime before reboot: {}", node_name, t);
                Some(t)
            }
            Err(e) => {
                warn!(
                    "[Reboot] Could not get boot time for '{}' (falling back to ping): {:#}",
                    node_name, e
                );
                None
            }
        };

        let args = RebootArgs {
            delay_secs: 30,
            reason: "CAU: Post-update reboot".into(),
        };

        if let Err(e) = self.rpc.call::<_, serde_json::Value>(node_name, "system.reboot", &args) {
            error!("[Reboot] Failed to request reboot on '{}': {:#}", node_name, e);
            return Ok(false);
        }

        // Wait for node to go offline
        info!("[Reboot] Waiting for '{}' to go offline...", node_name);
        thread::sleep(Duration::from_secs(45));

        // Poll until node is reachable again via agent ping
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.is_node_reachable(node_name) {
                info!(
                    "[Reboot] '{}' is back online ({:.0}s)",
                    node_name,
                    start.elapsed().as_secs_f64()
                );

                // Confirm the reboot actually happened via boot time comparison.
                if let Some(ref old_boot) = pre_boot_time {
                    return self.confirm_reboot(node_name, old_boot, timeout - start.elapsed());
                }

                // No boot time available — ping-only mode, assume OK.
                return Ok(true);
            }
            info!(
                "[Reboot] Waiting for '{}' ({:.0}s)...",
                node_name,
                start.elapsed().as_secs_f64()
            );
            thread::sleep(Duration::from_secs(10));
        }

        error!(
            "[Reboot] TIMEOUT: '{}' did not return within {:.0}s",
            node_name,
            timeout.as_secs_f64()
        );
        Ok(false)
    }

    /// Poll boot time until it changes from the pre-reboot value, confirming actual reboot.
    fn confirm_reboot(
        &self,
        node_name: &str,
        old_boot_time: &str,
        remaining: Duration,
    ) -> Result<bool> {
        let start = Instant::now();
        let poll_interval = Duration::from_secs(5);

        while start.elapsed() < remaining {
            match self.get_boot_time(node_name) {
                Ok(new_boot) => {
                    if new_boot != old_boot_time {
                        info!(
                            "[Reboot] '{}' confirmed reboot: boot time {} -> {}",
                            node_name, old_boot_time, new_boot
                        );
                        return Ok(true);
                    }
                    // Boot time unchanged — service restarted without OS reboot?
                    warn!(
                        "[Reboot] '{}' reachable but boot time unchanged ({}), retrying...",
                        node_name, new_boot
                    );
                }
                Err(e) => {
                    // Agent might still be starting up — keep polling.
                    info!(
                        "[Reboot] '{}' boot time query failed (agent starting?): {:#}",
                        node_name, e
                    );
                }
            }
            thread::sleep(poll_interval);
        }

        error!(
            "[Reboot] '{}' came online but boot time never changed — reboot may not have occurred",
            node_name
        );
        Ok(false)
    }

    /// Validate whether S2D can safely tolerate losing a node.
    /// Retries up to `timeout` on transient failures.
    /// Returns Ok(true) if safe, Ok(false) if unsafe, Err on handler failure.
    pub fn validate_maintenance(
        &self,
        node_name: &str,
        timeout: Duration,
    ) -> Result<MaintenanceValidationResult> {
        let args = MaintenanceValidationArgs {
            node_name: node_name.to_string(),
        };

        let start = Instant::now();
        let poll_interval = Duration::from_secs(5);

        loop {
            match self.rpc.call::<_, MaintenanceValidationResult>(
                node_name,
                "storage.validate_maintenance",
                &args,
            ) {
                Ok(result) => {
                    if result.safe {
                        return Ok(result);
                    }
                    // Unsafe — retry if we have time (storage might be temporarily rebuilding).
                    if start.elapsed() >= timeout {
                        return Ok(result);
                    }
                    warn!(
                        "[Maintenance] '{}' not ready: {} — retrying ({:.0}s remaining)...",
                        node_name,
                        result.message,
                        (timeout - start.elapsed()).as_secs_f64()
                    );
                }
                Err(e) => {
                    if start.elapsed() >= timeout {
                        return Err(e);
                    }
                    warn!(
                        "[Maintenance] '{}' validation error: {:#} — retrying...",
                        node_name, e
                    );
                }
            }
            thread::sleep(poll_interval);
        }
    }

    /// Query the node's OS version and build number via the agent.
    pub fn get_os_version(&self, node_name: &str) -> Result<OsVersionResult> {
        let result: OsVersionResult =
            self.rpc.call(node_name, "system.get_os_version", &OsVersionArgs {})?;
        Ok(result)
    }

    /// Stop a Windows service on a remote node via the agent.
    pub fn stop_service(&self, node_name: &str, service_name: &str) -> Result<StopServiceResult> {
        let args = StopServiceArgs {
            service_name: service_name.to_string(),
        };
        let result: StopServiceResult =
            self.rpc.call(node_name, "system.stop_service", &args)?;
        Ok(result)
    }

    /// Execute a script on a remote node via the agent.
    pub fn run_script(
        &self,
        node_name: &str,
        path: &str,
        args: &[String],
        timeout_secs: u64,
    ) -> Result<ScriptResult> {
        let script_args = ScriptArgs {
            path: path.to_string(),
            args: args.to_vec(),
            timeout_secs,
        };
        let result: ScriptResult =
            self.rpc.call(node_name, "system.run_script", &script_args)?;
        Ok(result)
    }

    /// Start a rolling OS upgrade on a remote node via the agent.
    /// Mounts the ISO, runs setup.exe, and returns the result.
    /// If setup.exe triggers a reboot, the RPC call will fail (expected).
    pub fn rolling_upgrade(
        &self,
        node_name: &str,
        iso_path: &str,
        timeout_secs: u64,
    ) -> Result<RollingUpgradeResult> {
        let args = RollingUpgradeArgs {
            iso_path: iso_path.to_string(),
            extra_setup_args: vec![],
            timeout_secs,
        };
        let result: RollingUpgradeResult =
            self.rpc.call(node_name, "system.rolling_upgrade", &args)?;
        Ok(result)
    }

    /// Update cluster functional level on a remote node via the agent.
    /// Should be called on one node after all nodes have been upgraded.
    pub fn set_cluster_functional_level(
        &self,
        node_name: &str,
    ) -> Result<ClusterFunctionalLevelResult> {
        let result: ClusterFunctionalLevelResult = self.rpc.call(
            node_name,
            "system.set_cluster_functional_level",
            &ClusterFunctionalLevelArgs {},
        )?;
        Ok(result)
    }

    /// Update S2D storage pool version on a remote node via the agent.
    /// Should be called after cluster functional level has been updated.
    pub fn update_storage_pool(&self, node_name: &str) -> Result<UpdateStoragePoolResult> {
        let result: UpdateStoragePoolResult = self.rpc.call(
            node_name,
            "system.update_storage_pool",
            &UpdateStoragePoolArgs {},
        )?;
        Ok(result)
    }

    /// Detect whether a node boots from a VHD/VHDX file.
    pub fn detect_vhdx_boot(&self, node_name: &str) -> Result<VhdxBootCheckResult> {
        let result: VhdxBootCheckResult =
            self.rpc
                .call(node_name, "system.detect_vhdx_boot", &VhdxBootCheckArgs {})?;
        Ok(result)
    }

    /// Suspend Bitlocker protection on a node for a reboot cycle.
    pub fn suspend_bitlocker(
        &self,
        node_name: &str,
        mount_point: &str,
        reboot_count: u32,
    ) -> Result<SuspendBitlockerResult> {
        let args = SuspendBitlockerArgs {
            mount_point: mount_point.to_string(),
            reboot_count,
        };
        let result: SuspendBitlockerResult =
            self.rpc.call(node_name, "system.suspend_bitlocker", &args)?;
        Ok(result)
    }

    /// Check if a node is reachable by pinging the win-rpc agent.
    pub fn is_node_reachable(&self, node_name: &str) -> bool {
        self.rpc.ping(node_name)
    }

    /// Configure a firewall rule on a remote node to allow the agent port.
    pub fn configure_firewall(
        &self,
        node_name: &str,
        rule_name: &str,
        port: u16,
    ) -> Result<ConfigureFirewallResult> {
        let args = ConfigureFirewallArgs {
            rule_name: rule_name.to_string(),
            port,
        };
        let result: ConfigureFirewallResult =
            self.rpc.call(node_name, "system.configure_firewall", &args)?;
        Ok(result)
    }

    /// Check for unexpected reboots (Event ID 6008) and BSODs (Event ID 1001)
    /// via the remote agent's health-check handler.
    pub fn check_node_health(
        &self,
        node_name: &str,
        since: DateTime<Utc>,
    ) -> Result<(u32, u32)> {
        let args = HealthCheckArgs {
            since: since.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        };

        let result: HealthCheckResult = self.rpc.call(
            node_name,
            "system.check_health",
            &args,
        )?;

        Ok((result.reboots, result.bsods))
    }
}
