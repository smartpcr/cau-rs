/// CAU cluster role management.
///
/// Manages a "ClusterAwareUpdater" cluster resource for coordination:
/// - Ensures single-writer: only the node owning the resource can run updates
/// - Provides failover: if orchestrator crashes, role moves to another node
/// - Discoverable: `Get-ClusterResource ClusterAwareUpdater` shows current owner
///
/// This is the Rust equivalent of `Add-CauClusterRole` / `Remove-CauClusterRole`.

use crate::clusapi;
use anyhow::{bail, Context, Result};
use log::{info, warn};

const CAU_RESOURCE_TYPE: &str = "Generic Script";
const CAU_RESOURCE_NAME: &str = "ClusterAwareUpdater";
const CAU_GROUP_NAME: &str = "ClusterAwareUpdating";

/// Represents the CAU cluster role.
pub struct CauRole {
    cluster_name: String,
}

impl CauRole {
    pub fn new(cluster_name: &str) -> Self {
        Self {
            cluster_name: cluster_name.to_string(),
        }
    }

    /// Create the CAU cluster role (group + resource) if it doesn't already exist.
    #[cfg(windows)]
    pub fn create(&self) -> Result<()> {
        use std::process::Command;

        info!("[CauRole] Creating CAU cluster role on '{}'...", self.cluster_name);

        // Check if the group already exists
        let check = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Get-ClusterGroup -Cluster '{}' -Name '{}' -ErrorAction SilentlyContinue",
                    self.cluster_name, CAU_GROUP_NAME
                ),
            ])
            .output()
            .context("Failed to run Get-ClusterGroup")?;

        if check.status.success() && !check.stdout.is_empty() {
            info!("[CauRole] CAU group '{}' already exists", CAU_GROUP_NAME);
            return Ok(());
        }

        // Create the cluster group
        let create_group = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Add-ClusterGroup -Cluster '{}' -Name '{}' -GroupType ClusterAwareUpdating",
                    self.cluster_name, CAU_GROUP_NAME
                ),
            ])
            .output()
            .context("Failed to create CAU cluster group")?;

        if !create_group.status.success() {
            let stderr = String::from_utf8_lossy(&create_group.stderr);
            bail!("Failed to create CAU group: {}", stderr.trim());
        }

        info!("[CauRole] Created CAU group '{}'", CAU_GROUP_NAME);

        // Add a generic script resource to the group
        let add_resource = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Add-ClusterResource -Cluster '{}' -Name '{}' -ResourceType '{}' -Group '{}'",
                    self.cluster_name, CAU_RESOURCE_NAME, CAU_RESOURCE_TYPE, CAU_GROUP_NAME
                ),
            ])
            .output()
            .context("Failed to add CAU cluster resource")?;

        if !add_resource.status.success() {
            let stderr = String::from_utf8_lossy(&add_resource.stderr);
            warn!("[CauRole] Add resource warning: {}", stderr.trim());
        }

        info!("[CauRole] CAU cluster role created successfully");
        Ok(())
    }

    /// Remove the CAU cluster role.
    #[cfg(windows)]
    pub fn remove(&self) -> Result<()> {
        use std::process::Command;

        info!("[CauRole] Removing CAU cluster role from '{}'...", self.cluster_name);

        // Remove the resource first
        let _ = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Remove-ClusterResource -Cluster '{}' -Name '{}' -Force -ErrorAction SilentlyContinue",
                    self.cluster_name, CAU_RESOURCE_NAME
                ),
            ])
            .output();

        // Remove the group
        let remove_group = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Remove-ClusterGroup -Cluster '{}' -Name '{}' -RemoveResources -Force -ErrorAction SilentlyContinue",
                    self.cluster_name, CAU_GROUP_NAME
                ),
            ])
            .output()
            .context("Failed to remove CAU cluster group")?;

        if !remove_group.status.success() {
            let stderr = String::from_utf8_lossy(&remove_group.stderr);
            warn!("[CauRole] Remove group warning: {}", stderr.trim());
        }

        info!("[CauRole] CAU cluster role removed");
        Ok(())
    }

    /// Get the current owner node of the CAU role. Returns None if role doesn't exist.
    #[cfg(windows)]
    pub fn get_owner(&self) -> Result<Option<String>> {
        use std::process::Command;

        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "(Get-ClusterGroup -Cluster '{}' -Name '{}' -ErrorAction SilentlyContinue).OwnerNode.Name",
                    self.cluster_name, CAU_GROUP_NAME
                ),
            ])
            .output()
            .context("Failed to query CAU role owner")?;

        if output.status.success() {
            let owner = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if owner.is_empty() {
                Ok(None)
            } else {
                Ok(Some(owner))
            }
        } else {
            Ok(None)
        }
    }

    /// Check if this node is the current owner of the CAU role.
    #[cfg(windows)]
    pub fn is_local(&self) -> Result<bool> {
        let hostname = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_default()
            .to_uppercase();

        match self.get_owner()? {
            Some(owner) => Ok(owner.to_uppercase() == hostname),
            None => Ok(true), // No role → anyone can run
        }
    }

    // Non-Windows stubs

    #[cfg(not(windows))]
    pub fn create(&self) -> Result<()> {
        bail!("CAU role management is only available on Windows")
    }

    #[cfg(not(windows))]
    pub fn remove(&self) -> Result<()> {
        bail!("CAU role management is only available on Windows")
    }

    #[cfg(not(windows))]
    pub fn get_owner(&self) -> Result<Option<String>> {
        Ok(None)
    }

    #[cfg(not(windows))]
    pub fn is_local(&self) -> Result<bool> {
        Ok(true)
    }
}
