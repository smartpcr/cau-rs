use crate::rpc::BlockingRpcClient;
use crate::types::{InstallArgs, ScanArgs, UpdateInfo, UpdateInstallResult};
use anyhow::Result;
use log::info;

pub struct WuaUpdater {
    node_name: String,
    query_string: String,
    rpc: BlockingRpcClient,
}

impl WuaUpdater {
    pub fn new(node_name: &str, query_string: &str, rpc: BlockingRpcClient) -> Self {
        Self {
            node_name: node_name.to_string(),
            query_string: query_string.to_string(),
            rpc,
        }
    }

    /// Scan for available updates via the remote agent's WUA handler.
    pub fn scan(&self) -> Result<Vec<UpdateInfo>> {
        info!("[WUA] Scanning for updates on '{}'...", self.node_name);

        let args = ScanArgs {
            query: self.query_string.clone(),
        };
        let updates: Vec<UpdateInfo> = self.rpc.call(
            &self.node_name,
            "wua.scan_updates",
            &args,
        )?;

        info!(
            "[WUA] Found {} updates on '{}'",
            updates.len(),
            self.node_name
        );
        Ok(updates)
    }

    /// Full update cycle (search → download → install) via the remote agent.
    pub fn install_updates(&self) -> Result<Vec<UpdateInstallResult>> {
        info!("[WUA] Starting update cycle on '{}'...", self.node_name);

        let args = InstallArgs {
            query: self.query_string.clone(),
        };
        let results: Vec<UpdateInstallResult> = self.rpc.call(
            &self.node_name,
            "wua.install_updates",
            &args,
        )?;

        for r in &results {
            info!(
                "[WUA] {}: KB{} -> {} (HR={:#010X})",
                self.node_name, r.kb_id, r.result_code, r.hresult
            );
        }

        Ok(results)
    }
}
