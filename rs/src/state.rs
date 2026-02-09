use crate::types::NodeUpdateResult;
use anyhow::{Context, Result};
use chrono::{Local, Timelike};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// High-level phase of the CAU run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunPhase {
    Canary,
    Fleet,
    Paused,
    Complete,
}

impl std::fmt::Display for RunPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Canary => write!(f, "Canary"),
            Self::Fleet => write!(f, "Fleet"),
            Self::Paused => write!(f, "Paused"),
            Self::Complete => write!(f, "Complete"),
        }
    }
}

/// Per-node status within a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeStatus {
    Pending,
    Draining,
    Installing,
    Rebooting,
    Resuming,
    Done,
    Failed,
}

impl std::fmt::Display for NodeStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "Pending"),
            Self::Draining => write!(f, "Draining"),
            Self::Installing => write!(f, "Installing"),
            Self::Rebooting => write!(f, "Rebooting"),
            Self::Resuming => write!(f, "Resuming"),
            Self::Done => write!(f, "Done"),
            Self::Failed => write!(f, "Failed"),
        }
    }
}

/// Fine-grained per-node stage within a batch update cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeStage {
    Pending,
    ValidatingMaintenance,
    Draining,
    WaitingForStorage,
    Scanning,
    Downloading,
    Installing,
    Rebooting,
    WaitingForBoot,
    Stabilizing,
    Resuming,
    Verifying,
    Complete,
    Failed,
}

impl std::fmt::Display for NodeStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "Pending"),
            Self::ValidatingMaintenance => write!(f, "ValidatingMaintenance"),
            Self::Draining => write!(f, "Draining"),
            Self::WaitingForStorage => write!(f, "WaitingForStorage"),
            Self::Scanning => write!(f, "Scanning"),
            Self::Downloading => write!(f, "Downloading"),
            Self::Installing => write!(f, "Installing"),
            Self::Rebooting => write!(f, "Rebooting"),
            Self::WaitingForBoot => write!(f, "WaitingForBoot"),
            Self::Stabilizing => write!(f, "Stabilizing"),
            Self::Resuming => write!(f, "Resuming"),
            Self::Verifying => write!(f, "Verifying"),
            Self::Complete => write!(f, "Complete"),
            Self::Failed => write!(f, "Failed"),
        }
    }
}

/// A record of when a node entered a particular stage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageEntry {
    pub stage: NodeStage,
    pub entered_at: String,
}

/// Default timeout and poll interval for each stage.
pub struct StageConfig {
    pub timeout: Duration,
    pub poll_interval: Duration,
}

/// Returns the default StageConfig for a given stage.
/// These match the PS CAU default timeouts where applicable.
pub fn default_stage_config(stage: &NodeStage) -> StageConfig {
    match stage {
        NodeStage::Pending => StageConfig {
            timeout: Duration::from_secs(0),
            poll_interval: Duration::from_secs(0),
        },
        NodeStage::ValidatingMaintenance => StageConfig {
            timeout: Duration::from_secs(60),
            poll_interval: Duration::from_secs(10),
        },
        NodeStage::Draining => StageConfig {
            timeout: Duration::from_secs(15 * 60),
            poll_interval: Duration::from_secs(15),
        },
        NodeStage::WaitingForStorage => StageConfig {
            timeout: Duration::from_secs(60 * 60),
            poll_interval: Duration::from_secs(30),
        },
        NodeStage::Scanning => StageConfig {
            timeout: Duration::from_secs(10 * 60),
            poll_interval: Duration::from_secs(30),
        },
        NodeStage::Downloading => StageConfig {
            timeout: Duration::from_secs(30 * 60),
            poll_interval: Duration::from_secs(30),
        },
        NodeStage::Installing => StageConfig {
            timeout: Duration::from_secs(60 * 60),
            poll_interval: Duration::from_secs(30),
        },
        NodeStage::Rebooting => StageConfig {
            timeout: Duration::from_secs(30 * 60),
            poll_interval: Duration::from_secs(15),
        },
        NodeStage::WaitingForBoot => StageConfig {
            timeout: Duration::from_secs(30 * 60),
            poll_interval: Duration::from_secs(15),
        },
        NodeStage::Stabilizing => StageConfig {
            timeout: Duration::from_secs(5 * 60),
            poll_interval: Duration::from_secs(30),
        },
        NodeStage::Resuming => StageConfig {
            timeout: Duration::from_secs(10 * 60),
            poll_interval: Duration::from_secs(15),
        },
        NodeStage::Verifying => StageConfig {
            timeout: Duration::from_secs(5 * 60),
            poll_interval: Duration::from_secs(15),
        },
        NodeStage::Complete => StageConfig {
            timeout: Duration::from_secs(0),
            poll_interval: Duration::from_secs(0),
        },
        NodeStage::Failed => StageConfig {
            timeout: Duration::from_secs(0),
            poll_interval: Duration::from_secs(0),
        },
    }
}

/// Per-node state within the persistent run state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeRunState {
    pub name: String,
    pub status: NodeStatus,
    #[serde(default = "default_node_stage")]
    pub current_stage: NodeStage,
    #[serde(default)]
    pub stage_history: Vec<StageEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<NodeUpdateResult>,
}

fn default_node_stage() -> NodeStage {
    NodeStage::Pending
}

/// Persistent run state — checkpointed to disk after each batch.
/// Enables crash recovery via `--resume` and failed-node retry via `--retry-failed`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: String,
    pub cluster: String,
    pub started_at: String,
    pub phase: RunPhase,
    pub current_batch: usize,
    pub total_batches: usize,
    #[serde(default)]
    pub pause_requested: bool,
    pub node_states: Vec<NodeRunState>,
}

impl RunState {
    /// Create a new run state for a fresh run.
    pub fn new(run_id: &str, cluster: &str, started_at: &str, nodes: &[String]) -> Self {
        Self {
            run_id: run_id.to_string(),
            cluster: cluster.to_string(),
            started_at: started_at.to_string(),
            phase: RunPhase::Canary,
            current_batch: 0,
            total_batches: 0,
            pause_requested: false,
            node_states: nodes
                .iter()
                .map(|n| NodeRunState {
                    name: n.clone(),
                    status: NodeStatus::Pending,
                    current_stage: NodeStage::Pending,
                    stage_history: vec![],
                    os_version_before: None,
                    os_version_after: None,
                    result: None,
                })
                .collect(),
        }
    }

    /// Save state to disk atomically (write .tmp then rename).
    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(self)
            .context("Serializing run state")?;

        let tmp_path = path.with_extension("json.tmp");

        // Ensure parent directory exists
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Creating state directory {:?}", parent))?;
        }

        std::fs::write(&tmp_path, &json)
            .with_context(|| format!("Writing temp state file {:?}", tmp_path))?;

        std::fs::rename(&tmp_path, path)
            .with_context(|| format!("Renaming {:?} -> {:?}", tmp_path, path))?;

        Ok(())
    }

    /// Load state from a JSON file on disk.
    pub fn load(path: &Path) -> Result<Self> {
        let json = std::fs::read_to_string(path)
            .with_context(|| format!("Reading state file {:?}", path))?;
        let state: Self = serde_json::from_str(&json)
            .with_context(|| format!("Parsing state file {:?}", path))?;
        Ok(state)
    }

    /// Returns names of nodes that are still pending (not started).
    pub fn pending_nodes(&self) -> Vec<&str> {
        self.node_states
            .iter()
            .filter(|n| n.status == NodeStatus::Pending)
            .map(|n| n.name.as_str())
            .collect()
    }

    /// Returns names of nodes that failed.
    pub fn failed_nodes(&self) -> Vec<&str> {
        self.node_states
            .iter()
            .filter(|n| n.status == NodeStatus::Failed)
            .map(|n| n.name.as_str())
            .collect()
    }

    /// Returns names of nodes that completed successfully.
    pub fn done_nodes(&self) -> Vec<&str> {
        self.node_states
            .iter()
            .filter(|n| n.status == NodeStatus::Done)
            .map(|n| n.name.as_str())
            .collect()
    }

    /// Update a node's status by name (case-insensitive).
    pub fn set_node_status(&mut self, name: &str, status: NodeStatus) {
        if let Some(ns) = self
            .node_states
            .iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case(name))
        {
            ns.status = status;
        }
    }

    /// Transition a node to a new stage, recording the change in stage_history.
    /// Returns the previous stage (if the node was found).
    pub fn set_node_stage(&mut self, name: &str, stage: NodeStage) -> Option<NodeStage> {
        if let Some(ns) = self
            .node_states
            .iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case(name))
        {
            let prev = ns.current_stage.clone();
            ns.current_stage = stage.clone();
            ns.stage_history.push(StageEntry {
                stage,
                entered_at: chrono::Utc::now().to_rfc3339(),
            });
            Some(prev)
        } else {
            None
        }
    }

    /// Get a node's current stage history (clone).
    pub fn get_stage_history(&self, name: &str) -> Vec<StageEntry> {
        self.node_states
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(name))
            .map(|ns| ns.stage_history.clone())
            .unwrap_or_default()
    }

    /// Update a node's result after batch completion.
    pub fn set_node_result(&mut self, name: &str, result: &NodeUpdateResult) {
        if let Some(ns) = self
            .node_states
            .iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case(name))
        {
            ns.os_version_before = result.os_version_before.clone();
            ns.os_version_after = result.os_version_after.clone();
            ns.status = if result.update_succeeded && result.resume_succeeded {
                NodeStatus::Done
            } else {
                NodeStatus::Failed
            };
            ns.result = Some(result.clone());
        }
    }

    /// Build the state file path from a directory and cluster name.
    pub fn file_path(state_dir: &Path, cluster: &str) -> PathBuf {
        state_dir.join(format!("cau-state-{}.json", cluster))
    }

    /// Archive a completed state file by renaming it with a timestamp suffix.
    pub fn archive(path: &Path) -> Result<()> {
        if !path.exists() {
            return Ok(());
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let archived = path.with_extension(format!("done-{}.json", ts));
        std::fs::rename(path, &archived)
            .with_context(|| format!("Archiving state file {:?} -> {:?}", path, archived))?;
        info!("[State] Archived completed state to {:?}", archived);
        Ok(())
    }

    /// Log a summary of node statuses.
    pub fn log_summary(&self) {
        let pending = self.pending_nodes().len();
        let done = self.done_nodes().len();
        let failed = self.failed_nodes().len();
        let in_progress = self.node_states.len() - pending - done - failed;
        info!(
            "[State] Run '{}' phase={} batch={}/{} — {} pending, {} done, {} failed, {} in-progress",
            self.run_id, self.phase, self.current_batch, self.total_batches,
            pending, done, failed, in_progress,
        );
    }

    /// Path to the out-of-band pause signal file for this cluster.
    pub fn pause_signal_path(state_dir: &Path, cluster: &str) -> PathBuf {
        state_dir.join(format!("cau-pause-{}.signal", cluster))
    }

    /// Write a pause signal file so the running orchestrator stops after the current batch.
    pub fn request_pause(state_dir: &Path, cluster: &str) -> Result<()> {
        let signal_path = Self::pause_signal_path(state_dir, cluster);
        if let Some(parent) = signal_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Creating state directory {:?}", parent))?;
        }
        std::fs::write(&signal_path, "pause")
            .with_context(|| format!("Writing pause signal {:?}", signal_path))?;
        info!("[Pause] Pause signal written to {:?}", signal_path);
        Ok(())
    }

    /// Check if a pause signal file exists.
    pub fn is_pause_signaled(state_dir: &Path, cluster: &str) -> bool {
        Self::pause_signal_path(state_dir, cluster).exists()
    }

    /// Remove the pause signal file.
    pub fn clear_pause_signal(state_dir: &Path, cluster: &str) -> Result<()> {
        let signal_path = Self::pause_signal_path(state_dir, cluster);
        if signal_path.exists() {
            std::fs::remove_file(&signal_path)
                .with_context(|| format!("Removing pause signal {:?}", signal_path))?;
            info!("[Pause] Pause signal cleared");
        }
        Ok(())
    }
}

/// Check if the current time has exceeded the maintenance window end.
/// `window_end` is in "HH:MM" 24-hour format (local time).
/// Returns `true` if the current local time is past the window end.
pub fn is_past_maintenance_window(window_end: &str) -> bool {
    let parts: Vec<&str> = window_end.split(':').collect();
    if parts.len() != 2 {
        warn!("[Window] Invalid --maintenance-window-end format '{}' (expected HH:MM)", window_end);
        return false;
    }
    let (hour, minute) = match (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
        (Ok(h), Ok(m)) if h < 24 && m < 60 => (h, m),
        _ => {
            warn!("[Window] Invalid --maintenance-window-end value '{}' (expected HH:MM)", window_end);
            return false;
        }
    };
    let now = Local::now();
    let current_minutes = now.hour() * 60 + now.minute();
    let end_minutes = hour * 60 + minute;
    current_minutes >= end_minutes
}

/// Check for an existing state file and decide how to proceed.
/// Returns `Some(RunState)` if resuming, `None` for a fresh start.
pub fn check_existing_state(
    state_path: &Path,
    resume: bool,
    retry_failed: bool,
) -> Result<Option<RunState>> {
    if !state_path.exists() {
        if resume || retry_failed {
            warn!(
                "[State] --resume/--retry-failed specified but no state file found at {:?} — starting fresh",
                state_path
            );
        }
        return Ok(None);
    }

    let state = RunState::load(state_path)?;

    if state.phase == RunPhase::Complete && !retry_failed {
        info!(
            "[State] Previous run '{}' completed successfully — starting fresh",
            state.run_id
        );
        return Ok(None);
    }

    if resume || retry_failed {
        state.log_summary();
        return Ok(Some(state));
    }

    // State file exists but neither --resume nor --retry-failed was given.
    warn!(
        "[State] Found incomplete state file for run '{}' (phase={}, batch={}/{}) — \
         use --resume to continue or --retry-failed to retry failures. Starting fresh.",
        state.run_id, state.phase, state.current_batch, state.total_batches,
    );
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::NodeUpdateResult;

    fn sample_state() -> RunState {
        RunState::new(
            "cau-test-123",
            "TESTCLUSTER",
            "2025-01-15T10:00:00Z",
            &["NODE1".into(), "NODE2".into(), "NODE3".into(), "NODE4".into()],
        )
    }

    fn make_result(node: &str, succeeded: bool) -> NodeUpdateResult {
        NodeUpdateResult {
            node_name: node.to_string(),
            drain_succeeded: true,
            update_succeeded: succeeded,
            reboot_succeeded: true,
            resume_succeeded: succeeded,
            updates: vec![],
            error: if succeeded { None } else { Some("test error".into()) },
            duration_secs: 60.0,
            attempts: 1,
            os_version_before: Some("10.0.20348".into()),
            os_version_after: if succeeded { Some("10.0.20349".into()) } else { None },
            error_category: None,
            remediation: None,
            phases: vec![],
            stage_history: vec![],
        }
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join("cau-state-test-roundtrip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = sample_state();
        state.phase = RunPhase::Fleet;
        state.current_batch = 2;
        state.total_batches = 3;
        state.set_node_status("NODE1", NodeStatus::Done);
        state.set_node_status("NODE2", NodeStatus::Failed);

        let path = dir.join("state.json");
        state.save(&path).unwrap();

        let loaded = RunState::load(&path).unwrap();
        assert_eq!(loaded.run_id, "cau-test-123");
        assert_eq!(loaded.cluster, "TESTCLUSTER");
        assert_eq!(loaded.phase, RunPhase::Fleet);
        assert_eq!(loaded.current_batch, 2);
        assert_eq!(loaded.total_batches, 3);
        assert_eq!(loaded.node_states.len(), 4);
        assert_eq!(loaded.node_states[0].status, NodeStatus::Done);
        assert_eq!(loaded.node_states[1].status, NodeStatus::Failed);
        assert_eq!(loaded.node_states[2].status, NodeStatus::Pending);
        assert_eq!(loaded.node_states[3].status, NodeStatus::Pending);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_nodes_returns_correct_subset() {
        let mut state = sample_state();
        state.set_node_status("NODE1", NodeStatus::Done);
        state.set_node_status("NODE2", NodeStatus::Failed);
        // NODE3, NODE4 remain Pending

        let pending = state.pending_nodes();
        assert_eq!(pending.len(), 2);
        assert!(pending.contains(&"NODE3"));
        assert!(pending.contains(&"NODE4"));
    }

    #[test]
    fn failed_nodes_returns_correct_subset() {
        let mut state = sample_state();
        state.set_node_status("NODE1", NodeStatus::Done);
        state.set_node_status("NODE2", NodeStatus::Failed);
        state.set_node_status("NODE3", NodeStatus::Failed);

        let failed = state.failed_nodes();
        assert_eq!(failed.len(), 2);
        assert!(failed.contains(&"NODE2"));
        assert!(failed.contains(&"NODE3"));
    }

    #[test]
    fn done_nodes_returns_correct_subset() {
        let mut state = sample_state();
        state.set_node_status("NODE1", NodeStatus::Done);
        state.set_node_status("NODE4", NodeStatus::Done);

        let done = state.done_nodes();
        assert_eq!(done.len(), 2);
        assert!(done.contains(&"NODE1"));
        assert!(done.contains(&"NODE4"));
    }

    #[test]
    fn set_node_result_updates_status_and_versions() {
        let mut state = sample_state();
        let result = make_result("NODE2", true);
        state.set_node_result("NODE2", &result);

        let ns = &state.node_states[1];
        assert_eq!(ns.status, NodeStatus::Done);
        assert_eq!(ns.os_version_before.as_deref(), Some("10.0.20348"));
        assert_eq!(ns.os_version_after.as_deref(), Some("10.0.20349"));
        assert!(ns.result.is_some());
    }

    #[test]
    fn set_node_result_failed_sets_failed_status() {
        let mut state = sample_state();
        let result = make_result("NODE3", false);
        state.set_node_result("NODE3", &result);

        let ns = &state.node_states[2];
        assert_eq!(ns.status, NodeStatus::Failed);
        assert!(ns.result.is_some());
    }

    #[test]
    fn set_node_status_case_insensitive() {
        let mut state = sample_state();
        state.set_node_status("node1", NodeStatus::Draining);
        assert_eq!(state.node_states[0].status, NodeStatus::Draining);

        state.set_node_status("Node2", NodeStatus::Installing);
        assert_eq!(state.node_states[1].status, NodeStatus::Installing);
    }

    #[test]
    fn new_state_all_pending() {
        let state = sample_state();
        assert_eq!(state.pending_nodes().len(), 4);
        assert!(state.failed_nodes().is_empty());
        assert!(state.done_nodes().is_empty());
    }

    #[test]
    fn archive_renames_file() {
        let dir = std::env::temp_dir().join("cau-state-test-archive");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let path = dir.join("state.json");
        std::fs::write(&path, "{}").unwrap();
        assert!(path.exists());

        RunState::archive(&path).unwrap();
        assert!(!path.exists());

        // Verify archived file exists (with .done-*.json extension)
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);
        let archived_name = entries[0].file_name().to_string_lossy().to_string();
        assert!(archived_name.starts_with("state.done-"));
        assert!(archived_name.ends_with(".json"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_nonexistent_is_noop() {
        let path = std::env::temp_dir().join("cau-state-test-nonexist.json");
        assert!(RunState::archive(&path).is_ok());
    }

    #[test]
    fn check_existing_no_file_fresh_start() {
        let path = std::env::temp_dir().join("cau-state-test-nofile.json");
        let _ = std::fs::remove_file(&path);

        let result = check_existing_state(&path, false, false).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn check_existing_complete_without_retry_starts_fresh() {
        let dir = std::env::temp_dir().join("cau-state-test-complete");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = sample_state();
        state.phase = RunPhase::Complete;
        let path = dir.join("state.json");
        state.save(&path).unwrap();

        let result = check_existing_state(&path, false, false).unwrap();
        assert!(result.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_existing_resume_returns_state() {
        let dir = std::env::temp_dir().join("cau-state-test-resume");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = sample_state();
        state.phase = RunPhase::Fleet;
        state.current_batch = 1;
        let path = dir.join("state.json");
        state.save(&path).unwrap();

        let result = check_existing_state(&path, true, false).unwrap();
        assert!(result.is_some());
        let loaded = result.unwrap();
        assert_eq!(loaded.phase, RunPhase::Fleet);
        assert_eq!(loaded.current_batch, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_existing_retry_failed_on_complete() {
        let dir = std::env::temp_dir().join("cau-state-test-retry");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = sample_state();
        state.phase = RunPhase::Complete;
        state.set_node_status("NODE2", NodeStatus::Failed);
        let path = dir.join("state.json");
        state.save(&path).unwrap();

        // --retry-failed should return the state even for Complete phase
        let result = check_existing_state(&path, false, true).unwrap();
        assert!(result.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_path_format() {
        let path = RunState::file_path(Path::new("/tmp"), "MYCLUSTER");
        assert_eq!(path, PathBuf::from("/tmp/cau-state-MYCLUSTER.json"));
    }

    #[test]
    fn save_creates_parent_directories() {
        let dir = std::env::temp_dir().join("cau-state-test-mkdir/nested/deep");
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("cau-state-test-mkdir"));

        let state = sample_state();
        let path = dir.join("state.json");
        state.save(&path).unwrap();
        assert!(path.exists());

        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("cau-state-test-mkdir"));
    }

    #[test]
    fn pause_signal_roundtrip() {
        let dir = std::env::temp_dir().join("cau-state-test-pause-signal");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(!RunState::is_pause_signaled(&dir, "TESTCLUSTER"));

        RunState::request_pause(&dir, "TESTCLUSTER").unwrap();
        assert!(RunState::is_pause_signaled(&dir, "TESTCLUSTER"));

        RunState::clear_pause_signal(&dir, "TESTCLUSTER").unwrap();
        assert!(!RunState::is_pause_signaled(&dir, "TESTCLUSTER"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_signal_path_format() {
        let path = RunState::pause_signal_path(Path::new("/tmp"), "MYCLUSTER");
        assert_eq!(path, PathBuf::from("/tmp/cau-pause-MYCLUSTER.signal"));
    }

    #[test]
    fn clear_pause_signal_nonexistent_is_noop() {
        let dir = std::env::temp_dir().join("cau-state-test-clear-nopause");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Should not error when no signal file exists
        assert!(RunState::clear_pause_signal(&dir, "TESTCLUSTER").is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_existing_resume_paused_returns_state() {
        let dir = std::env::temp_dir().join("cau-state-test-resume-paused");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = sample_state();
        state.phase = RunPhase::Paused;
        state.pause_requested = true;
        state.current_batch = 2;
        state.total_batches = 4;
        state.set_node_status("NODE1", NodeStatus::Done);
        state.set_node_status("NODE2", NodeStatus::Done);
        let path = dir.join("state.json");
        state.save(&path).unwrap();

        let result = check_existing_state(&path, true, false).unwrap();
        assert!(result.is_some());
        let loaded = result.unwrap();
        assert_eq!(loaded.phase, RunPhase::Paused);
        assert!(loaded.pause_requested);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_requested_field_serializes() {
        let dir = std::env::temp_dir().join("cau-state-test-pause-field");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = sample_state();
        state.pause_requested = true;
        state.phase = RunPhase::Paused;
        let path = dir.join("state.json");
        state.save(&path).unwrap();

        let loaded = RunState::load(&path).unwrap();
        assert!(loaded.pause_requested);
        assert_eq!(loaded.phase, RunPhase::Paused);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn maintenance_window_past() {
        // Use a time that's definitely in the past today (00:01)
        assert!(is_past_maintenance_window("00:01"));
    }

    #[test]
    fn maintenance_window_future() {
        // Use a time that's definitely in the future (23:59)
        assert!(!is_past_maintenance_window("23:59"));
    }

    #[test]
    fn maintenance_window_invalid_format() {
        assert!(!is_past_maintenance_window("invalid"));
        assert!(!is_past_maintenance_window("25:00"));
        assert!(!is_past_maintenance_window("12:60"));
        assert!(!is_past_maintenance_window(""));
    }

    #[test]
    fn no_pause_when_no_signal_and_no_window() {
        let dir = std::env::temp_dir().join("cau-state-test-no-pause");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // No signal file, should not be paused
        assert!(!RunState::is_pause_signaled(&dir, "TESTCLUSTER"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_transitions_correct_sequence() {
        let mut state = sample_state();
        let stages = [
            NodeStage::Draining,
            NodeStage::WaitingForStorage,
            NodeStage::Installing,
            NodeStage::Rebooting,
            NodeStage::Stabilizing,
            NodeStage::Resuming,
            NodeStage::Verifying,
            NodeStage::Complete,
        ];
        for stage in &stages {
            state.set_node_stage("NODE1", stage.clone());
        }
        let history = state.get_stage_history("NODE1");
        assert_eq!(history.len(), stages.len());
        for (i, entry) in history.iter().enumerate() {
            assert_eq!(entry.stage, stages[i]);
            assert!(!entry.entered_at.is_empty());
        }
        assert_eq!(state.node_states[0].current_stage, NodeStage::Complete);
    }

    #[test]
    fn failed_node_ends_in_failed_stage() {
        let mut state = sample_state();
        state.set_node_stage("NODE2", NodeStage::Draining);
        state.set_node_stage("NODE2", NodeStage::Installing);
        state.set_node_stage("NODE2", NodeStage::Failed);

        assert_eq!(state.node_states[1].current_stage, NodeStage::Failed);
        let history = state.get_stage_history("NODE2");
        assert_eq!(history.len(), 3);
        assert_eq!(history.last().unwrap().stage, NodeStage::Failed);
    }

    #[test]
    fn set_node_stage_returns_previous() {
        let mut state = sample_state();
        let prev = state.set_node_stage("NODE1", NodeStage::Draining);
        assert_eq!(prev, Some(NodeStage::Pending));

        let prev = state.set_node_stage("NODE1", NodeStage::Installing);
        assert_eq!(prev, Some(NodeStage::Draining));

        let prev = state.set_node_stage("NONEXISTENT", NodeStage::Failed);
        assert!(prev.is_none());
    }

    #[test]
    fn stage_history_serializes_in_state() {
        let dir = std::env::temp_dir().join("cau-state-test-stages");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = sample_state();
        state.set_node_stage("NODE1", NodeStage::Draining);
        state.set_node_stage("NODE1", NodeStage::Installing);
        state.set_node_stage("NODE1", NodeStage::Complete);

        let path = dir.join("state.json");
        state.save(&path).unwrap();

        let loaded = RunState::load(&path).unwrap();
        let history = loaded.get_stage_history("NODE1");
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].stage, NodeStage::Draining);
        assert_eq!(history[1].stage, NodeStage::Installing);
        assert_eq!(history[2].stage, NodeStage::Complete);
        assert_eq!(loaded.node_states[0].current_stage, NodeStage::Complete);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_stage_config_timeouts_are_sensible() {
        // Active stages should have non-zero timeouts
        let active_stages = [
            NodeStage::ValidatingMaintenance,
            NodeStage::Draining,
            NodeStage::WaitingForStorage,
            NodeStage::Scanning,
            NodeStage::Downloading,
            NodeStage::Installing,
            NodeStage::Rebooting,
            NodeStage::WaitingForBoot,
            NodeStage::Stabilizing,
            NodeStage::Resuming,
            NodeStage::Verifying,
        ];
        for stage in &active_stages {
            let config = default_stage_config(stage);
            assert!(config.timeout.as_secs() > 0, "{} should have non-zero timeout", stage);
            assert!(config.poll_interval.as_secs() > 0, "{} should have non-zero poll_interval", stage);
        }

        // Terminal stages should have zero timeouts
        let terminal_stages = [NodeStage::Pending, NodeStage::Complete, NodeStage::Failed];
        for stage in &terminal_stages {
            let config = default_stage_config(stage);
            assert_eq!(config.timeout.as_secs(), 0, "{} should have zero timeout", stage);
        }
    }

    #[test]
    fn new_state_nodes_start_at_pending_stage() {
        let state = sample_state();
        for ns in &state.node_states {
            assert_eq!(ns.current_stage, NodeStage::Pending);
            assert!(ns.stage_history.is_empty());
        }
    }
}
