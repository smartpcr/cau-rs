use crate::rpc::BlockingRpcClient;
use crate::types::{HealthCheckArgs, HealthCheckResult, RebootArgs};
use anyhow::Result;
use chrono::{DateTime, Utc};
use log::{error, info};
use std::thread;
use std::time::{Duration, Instant};

pub struct RemoteNodeOps {
    rpc: BlockingRpcClient,
}

impl RemoteNodeOps {
    pub fn new(rpc: BlockingRpcClient) -> Self {
        Self { rpc }
    }

    /// Initiate remote reboot via the agent and wait for the node to come back online.
    pub fn reboot_and_wait(&self, node_name: &str, timeout: Duration) -> Result<bool> {
        info!("[Reboot] Initiating reboot on '{}' via agent...", node_name);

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

    /// Check if a node is reachable by pinging the win-rpc agent.
    pub fn is_node_reachable(&self, node_name: &str) -> bool {
        self.rpc.ping(node_name)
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
