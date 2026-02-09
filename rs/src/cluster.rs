use crate::clusapi;
use crate::error::CauError;
use crate::remote::RemoteNodeOps;
use crate::rpc::BlockingRpcClient;
use anyhow::{Context, Result};
use log::{error, info, warn};
use std::thread;
use std::time::{Duration, Instant};

pub struct ClusterOps {
    cluster_name: String,
}

impl ClusterOps {
    pub fn new(cluster_name: &str) -> Self {
        Self {
            cluster_name: cluster_name.to_string(),
        }
    }

    /// Open a fresh cluster handle. Thread-safe: each thread opens its own.
    fn open(&self) -> Result<clusapi::ClusterHandle> {
        clusapi::open_cluster(Some(&self.cluster_name))
            .with_context(|| format!("Connecting to cluster '{}'", self.cluster_name))
    }

    /// Get all node names in the cluster.
    pub fn enumerate_nodes(&self) -> Result<Vec<String>> {
        let handle = self.open()?;
        clusapi::enumerate_nodes(&handle)
    }

    /// Get only nodes currently in the "Up" state.
    pub fn get_up_nodes(&self) -> Result<Vec<String>> {
        let handle = self.open()?;
        let all_nodes = clusapi::enumerate_nodes(&handle)?;
        let mut up_nodes = Vec::new();
        for name in &all_nodes {
            let node = clusapi::open_node(&handle, name)?;
            if clusapi::is_node_up(&node) {
                up_nodes.push(name.clone());
            }
        }
        Ok(up_nodes)
    }

    /// Get a human-readable state string for a node.
    pub fn get_node_state_str(&self, node_name: &str) -> Result<&'static str> {
        let handle = self.open()?;
        let node = clusapi::open_node(&handle, node_name)?;
        Ok(clusapi::node_state_str(clusapi::get_node_state(&node)))
    }

    /// Multi-stage drain with escalation.
    ///
    /// - Stage 1: Normal drain via PauseClusterNodeEx (waits up to `timeout`)
    /// - Stage 2: Log stuck resources, continue waiting (extended by 50%)
    /// - Stage 3: Force-move each stuck group individually
    /// - Stage 4 (only if `force_drain`): Stop clussvc via agent RPC
    pub fn drain_node(
        &self,
        node_name: &str,
        timeout: Duration,
        force_drain: bool,
        rpc: Option<&BlockingRpcClient>,
    ) -> Result<()> {
        info!("[Drain] Starting drain on '{}' (Stage 1: normal)...", node_name);
        let handle = self.open()?;
        let node = clusapi::open_node(&handle, node_name)?;
        let overall_start = Instant::now();

        // ---- Stage 1: Normal drain ----
        clusapi::pause_node_drain(&node, node_name)?;

        if self.wait_for_paused(&node, node_name, timeout) {
            return Ok(());
        }

        // ---- Stage 2: Log stuck resources, extend wait ----
        warn!(
            "[Drain] Stage 1 timed out for '{}' after {:.0}s — escalating to Stage 2",
            node_name,
            overall_start.elapsed().as_secs_f64()
        );

        // Log which groups are still on this node
        match clusapi::groups_on_node(&handle, node_name) {
            Ok(groups) if !groups.is_empty() => {
                warn!(
                    "[Drain] {} group(s) still on '{}': [{}]",
                    groups.len(),
                    node_name,
                    groups.join(", ")
                );
            }
            Ok(_) => info!("[Drain] No groups remaining on '{}' — waiting for Paused state", node_name),
            Err(e) => warn!("[Drain] Could not enumerate groups on '{}': {:#}", node_name, e),
        }

        // Extended wait: 50% more time
        let stage2_timeout = Duration::from_secs(timeout.as_secs() / 2);
        if self.wait_for_paused(&node, node_name, stage2_timeout) {
            return Ok(());
        }

        // ---- Stage 3: Force-move stuck groups individually ----
        warn!(
            "[Drain] Stage 2 timed out for '{}' after {:.0}s — escalating to Stage 3 (force-move)",
            node_name,
            overall_start.elapsed().as_secs_f64()
        );

        match clusapi::groups_on_node(&handle, node_name) {
            Ok(groups) => {
                for group_name in &groups {
                    info!("[Drain] Force-moving group '{}' off '{}'...", group_name, node_name);
                    match clusapi::open_group(&handle, group_name) {
                        Ok(gh) => {
                            if let Err(e) = clusapi::move_cluster_group(&gh, group_name) {
                                error!(
                                    "[Drain] Failed to move group '{}': {:#}",
                                    group_name, e
                                );
                            } else {
                                info!("[Drain] Group '{}' move initiated", group_name);
                            }
                        }
                        Err(e) => {
                            error!("[Drain] Could not open group '{}': {:#}", group_name, e);
                        }
                    }
                }
            }
            Err(e) => {
                error!("[Drain] Could not enumerate groups for force-move: {:#}", e);
            }
        }

        // Wait for paused after force-moves (up to 60s)
        let stage3_wait = Duration::from_secs(60);
        if self.wait_for_paused(&node, node_name, stage3_wait) {
            info!(
                "[Drain] '{}' drained after force-move ({:.0}s total)",
                node_name,
                overall_start.elapsed().as_secs_f64()
            );
            return Ok(());
        }

        // ---- Stage 4: Stop clussvc (last resort, gated by --force-drain) ----
        if !force_drain {
            return Err(CauError::DrainTimeout(
                overall_start.elapsed().as_secs_f64(),
                node_name.to_string(),
            )
            .into());
        }

        let rpc = match rpc {
            Some(r) => r,
            None => {
                return Err(CauError::DrainTimeout(
                    overall_start.elapsed().as_secs_f64(),
                    node_name.to_string(),
                )
                .into());
            }
        };

        warn!(
            "[Drain] Stage 4: Stopping clussvc on '{}' (--force-drain) — \
             this will force failover of all remaining resources",
            node_name
        );

        let remote = RemoteNodeOps::new(rpc.clone());
        match remote.stop_service(node_name, "clussvc") {
            Ok(r) if r.stopped => {
                info!("[Drain] clussvc stopped on '{}': {}", node_name, r.message);
            }
            Ok(r) => {
                error!("[Drain] clussvc stop incomplete on '{}': {}", node_name, r.message);
                return Err(CauError::DrainTimeout(
                    overall_start.elapsed().as_secs_f64(),
                    node_name.to_string(),
                )
                .into());
            }
            Err(e) => {
                error!("[Drain] Failed to stop clussvc on '{}': {:#}", node_name, e);
                return Err(CauError::DrainTimeout(
                    overall_start.elapsed().as_secs_f64(),
                    node_name.to_string(),
                )
                .into());
            }
        }

        // Wait for node to register as Down/Paused after clussvc stop
        let stage4_wait = Duration::from_secs(120);
        let s4_start = Instant::now();
        while s4_start.elapsed() < stage4_wait {
            let state = clusapi::get_node_state(&node);
            let state_str = clusapi::node_state_str(state);
            if state_str == "Down" || state_str == "Paused" {
                info!(
                    "[Drain] '{}' reached '{}' state after clussvc stop ({:.0}s total)",
                    node_name,
                    state_str,
                    overall_start.elapsed().as_secs_f64()
                );
                return Ok(());
            }
            thread::sleep(Duration::from_secs(5));
        }

        Err(CauError::DrainTimeout(
            overall_start.elapsed().as_secs_f64(),
            node_name.to_string(),
        )
        .into())
    }

    /// Poll until node reaches Paused state, or timeout expires.
    /// Returns true if paused, false if timed out.
    fn wait_for_paused(&self, node: &clusapi::NodeHandle, node_name: &str, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if clusapi::is_node_paused(node) {
                info!(
                    "[Drain] '{}' fully drained and paused ({:.0}s)",
                    node_name,
                    start.elapsed().as_secs_f64()
                );
                return true;
            }
            info!(
                "[Drain] '{}' draining... ({:.0}s)",
                node_name,
                start.elapsed().as_secs_f64()
            );
            thread::sleep(Duration::from_secs(5));
        }
        false
    }

    /// Resume a paused node.
    pub fn resume_node(&self, node_name: &str, failback: bool) -> Result<()> {
        info!(
            "[Resume] Resuming '{}' (failback={})...",
            node_name, failback
        );
        let handle = self.open()?;
        let node = clusapi::open_node(&handle, node_name)?;
        clusapi::resume_node(&node, failback, node_name)?;
        info!("[Resume] '{}' resumed successfully", node_name);
        Ok(())
    }

    /// Calculate quorum requirement: floor(total_votes / 2) + 1.
    pub fn quorum_needed(total_nodes: usize, has_witness: bool) -> usize {
        let total_votes = total_nodes + usize::from(has_witness);
        (total_votes / 2) + 1
    }
}
