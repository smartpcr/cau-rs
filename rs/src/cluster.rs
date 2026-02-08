use crate::clusapi;
use crate::error::CauError;
use anyhow::{Context, Result};
use log::info;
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

    /// Drain a node and poll until it reaches Paused state, or timeout.
    pub fn drain_node(&self, node_name: &str, timeout: Duration) -> Result<()> {
        info!("[Drain] Starting drain on '{}'...", node_name);
        let handle = self.open()?;
        let node = clusapi::open_node(&handle, node_name)?;

        clusapi::pause_node_drain(&node, node_name)?;

        let start = Instant::now();
        loop {
            if start.elapsed() > timeout {
                return Err(CauError::DrainTimeout(
                    timeout.as_secs_f64(),
                    node_name.to_string(),
                )
                .into());
            }
            if clusapi::is_node_paused(&node) {
                info!(
                    "[Drain] '{}' fully drained and paused ({:.0}s)",
                    node_name,
                    start.elapsed().as_secs_f64()
                );
                return Ok(());
            }
            info!(
                "[Drain] '{}' draining... ({:.0}s)",
                node_name,
                start.elapsed().as_secs_f64()
            );
            thread::sleep(Duration::from_secs(5));
        }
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
