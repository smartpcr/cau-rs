use crate::rpc::BlockingRpcClient;
use crate::types::{StorageCheckArgs, StorageCheckResult};
use anyhow::Result;
use log::{info, warn};
use std::thread;
use std::time::{Duration, Instant};

pub struct StorageHealth {
    cluster_name: String,
    rpc: BlockingRpcClient,
    /// Any cluster node to route the storage check through.
    target_node: String,
}

impl StorageHealth {
    pub fn new(cluster_name: &str, rpc: BlockingRpcClient, target_node: &str) -> Self {
        Self {
            cluster_name: cluster_name.to_string(),
            rpc,
            target_node: target_node.to_string(),
        }
    }

    /// Update the target node used for storage health queries.
    pub fn set_target_node(&mut self, node: &str) {
        self.target_node = node.to_string();
    }

    /// Check S2D health via the remote agent's storage handler.
    pub fn is_healthy(&self) -> Result<bool> {
        let args = StorageCheckArgs {
            cluster: self.cluster_name.clone(),
        };

        match self.rpc.call::<_, StorageCheckResult>(
            &self.target_node,
            "storage.check_health",
            &args,
        ) {
            Ok(result) => {
                for detail in &result.details {
                    if result.healthy {
                        info!("[S2D] {}", detail);
                    } else {
                        warn!("[S2D] {}", detail);
                    }
                }
                if result.healthy {
                    info!("[S2D] Storage health: OK");
                } else {
                    warn!("[S2D] Storage is NOT healthy");
                }
                Ok(result.healthy)
            }
            Err(e) => {
                warn!("[S2D] Could not query S2D ({}): {:#}", self.target_node, e);
                warn!("[S2D] Assuming non-S2D cluster — proceeding");
                Ok(true)
            }
        }
    }

    /// Wait for S2D to become healthy, polling at `interval` until `timeout`.
    pub fn wait_for_healthy(&self, timeout: Duration, interval: Duration) -> Result<bool> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            match self.is_healthy() {
                Ok(true) => return Ok(true),
                Ok(false) => {
                    info!(
                        "[S2D] Waiting for storage health... ({:.0}s)",
                        start.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    warn!("[S2D] Health check error: {:#}", e);
                }
            }
            thread::sleep(interval);
        }
        warn!(
            "[S2D] Timeout ({:.0}s) waiting for storage health",
            timeout.as_secs_f64()
        );
        Ok(false)
    }
}
