use crate::cli::Cli;
use crate::cluster::ClusterOps;
use crate::cluster_state::{self, ClusterSnapshot};
use crate::error::CauError;
use crate::error_classifier::{self, ErrorCategory};
use crate::events::{EventBus, EventLevel};
use crate::lock::RunLock;
use crate::os_upgrade;
use crate::remote::RemoteNodeOps;
use crate::rpc::BlockingRpcClient;
use crate::progress_server::SharedRunState;
use crate::state::{self, is_past_maintenance_window, NodeStage, NodeStatus, RunPhase, RunState, StageEntry};
use crate::storage::StorageHealth;
use crate::types::{CauRunReport, NodeUpdateResult, PhaseResult, UpdateInstallResult, UpdateResultCode};
use crate::util::parallel_map;
use crate::wua::WuaUpdater;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use log::{error, info, warn};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub struct CauOrchestrator {
    cli: Cli,
    cluster: ClusterOps,
    rpc: BlockingRpcClient,
    events: Arc<EventBus>,
    shared_state: SharedRunState,
}

impl CauOrchestrator {
    pub fn new(cli: Cli, rpc: BlockingRpcClient, events: Arc<EventBus>, shared_state: SharedRunState) -> Self {
        let cluster = ClusterOps::new(&cli.cluster);
        Self { cli, cluster, rpc, events, shared_state }
    }

    /// Sync a snapshot of the run state to the shared progress state.
    fn sync_shared_state(&self, run_state: &RunState) {
        *self.shared_state.lock().unwrap() = Some(run_state.clone());
    }

    /// Record a stage transition for a set of nodes, emitting a stage_changed event.
    fn set_stages(
        &self,
        stages: &mut HashMap<String, Vec<StageEntry>>,
        nodes: &[String],
        stage: NodeStage,
    ) {
        let ts = Utc::now().to_rfc3339();
        for node in nodes {
            let entry = StageEntry {
                stage: stage.clone(),
                entered_at: ts.clone(),
            };
            stages.entry(node.clone()).or_default().push(entry);
            self.events.emit(
                EventLevel::Info,
                "node.stage_changed",
                Some(node),
                &format!("{} -> {}", node, stage),
                json!({"stage": stage.to_string()}),
            );
        }
    }

    /// Force-recover from a stuck/crashed CAU run.
    ///
    /// Enumerates all nodes, resumes any that are paused, clears the run lock,
    /// and archives the stale state file.
    pub fn force_recovery(&self) -> Result<()> {
        let separator = "=".repeat(65);
        info!("{}", separator);
        info!("  CAU Force Recovery — Cluster: {}", self.cli.cluster);
        info!("{}", separator);

        self.events.emit(
            EventLevel::Info,
            "run.force_recovery",
            None,
            &format!("Force recovery started on cluster '{}'", self.cli.cluster),
            json!({"cluster": self.cli.cluster}),
        );

        // Step 1: Enumerate all nodes (not just Up nodes — we want Paused ones too)
        let all_nodes = self.cluster.enumerate_nodes()?;
        info!("[Recovery] Found {} node(s): {}", all_nodes.len(), all_nodes.join(", "));

        // Step 2: Resume any paused nodes
        let mut resumed = Vec::new();
        let mut resume_errors = Vec::new();
        for node in &all_nodes {
            match self.cluster.get_node_state_str(node) {
                Ok("Paused") => {
                    info!("[Recovery] Node '{}' is Paused — resuming...", node);
                    match self.cluster.resume_node(node, !self.cli.no_failback) {
                        Ok(()) => {
                            info!("[Recovery] Successfully resumed '{}'", node);
                            resumed.push(node.clone());
                        }
                        Err(e) => {
                            error!("[Recovery] Failed to resume '{}': {:#}", node, e);
                            resume_errors.push((node.clone(), format!("{:#}", e)));
                        }
                    }
                }
                Ok(state) => {
                    info!("[Recovery] Node '{}' is {} — no action needed", node, state);
                }
                Err(e) => {
                    warn!("[Recovery] Could not query state of '{}': {:#}", node, e);
                }
            }
        }

        // Step 3: Clear stale run lock
        info!("[Recovery] Clearing run lock...");
        RunLock::force_unlock(&self.cli.cluster)?;

        // Step 4: Archive any existing state file
        let state_dir = std::path::PathBuf::from(&self.cli.state_dir);
        let state_path = RunState::file_path(&state_dir, &self.cli.cluster);
        if state_path.exists() {
            let recovered_path = state_path.with_extension("recovered.json");
            std::fs::rename(&state_path, &recovered_path)
                .with_context(|| format!("Archiving state file {:?}", state_path))?;
            info!("[Recovery] Archived state file to {:?}", recovered_path);
        }

        // Summary
        info!("{}", separator);
        info!("[Recovery] Complete:");
        info!("  Nodes resumed: {}", if resumed.is_empty() { "none".to_string() } else { resumed.join(", ") });
        if !resume_errors.is_empty() {
            error!("  Resume failures: {}", resume_errors.iter().map(|(n, e)| format!("{}: {}", n, e)).collect::<Vec<_>>().join("; "));
        }
        info!("  Run lock: cleared");
        info!("  State file: archived");
        info!("{}", separator);

        self.events.emit(
            EventLevel::Info,
            "run.force_recovery_complete",
            None,
            &format!("Force recovery complete: {} node(s) resumed", resumed.len()),
            json!({
                "resumed_nodes": resumed,
                "resume_errors": resume_errors.iter().map(|(n, e)| json!({"node": n, "error": e})).collect::<Vec<_>>(),
            }),
        );

        if !resume_errors.is_empty() {
            bail!(
                "Recovery completed with {} resume failure(s). Manual intervention may be needed.",
                resume_errors.len()
            );
        }

        Ok(())
    }

    /// Execute the full CAU run: enumerate -> canary -> fleet batches -> report.
    pub fn run(&self) -> Result<CauRunReport> {
        let start_time = Utc::now();
        let start_instant = Instant::now();
        let separator = "=".repeat(65);

        info!("{}", separator);
        info!(
            "  CAU Orchestrator (Rust) v0.3.0 — Cluster: {}",
            self.cli.cluster
        );
        info!("  Started: {}", start_time.format("%Y-%m-%d %H:%M:%S UTC"));
        info!("{}", separator);

        // ---- Acquire cluster-wide run lock ----
        let mut _lock = RunLock::acquire(&self.cli.cluster)?;

        // ---- State file setup ----
        let state_dir = PathBuf::from(&self.cli.state_dir);
        let state_path = RunState::file_path(&state_dir, &self.cli.cluster);
        let existing_state =
            state::check_existing_state(&state_path, self.cli.resume, self.cli.retry_failed)?;

        // ---- Step 1: Enumerate online nodes ----
        let mut all_nodes = self.cluster.get_up_nodes()?;
        let total_nodes = all_nodes.len();
        info!(
            "[Plan] {} nodes online: {}",
            total_nodes,
            all_nodes.join(", ")
        );
        if total_nodes == 0 {
            bail!("No online nodes found in cluster '{}'", self.cli.cluster);
        }

        self.events.emit(EventLevel::Info, "run.started", None,
            &format!("CAU run started on cluster '{}' with {} node(s)", self.cli.cluster, total_nodes),
            json!({
                "cluster": self.cli.cluster,
                "total_nodes": total_nodes,
                "node_list": all_nodes,
            }));

        // ---- Pre-flight: Firewall auto-configuration (opt-in) ----
        if self.cli.configure_firewall {
            info!("[Pre-flight] Configuring firewall rules on {} node(s)...", all_nodes.len());
            let remote = RemoteNodeOps::new(&self.rpc);
            for node in &all_nodes {
                match remote.configure_firewall(node, self.cli.rpc_port) {
                    Ok(_) => info!("[Pre-flight] Firewall configured on '{}'", node),
                    Err(e) => warn!("[Pre-flight] Firewall config failed on '{}': {:#}", node, e),
                }
            }
        }

        // ---- Pre-flight: Agent reachability check ----
        if !self.cli.skip_reachability_check {
            info!("[Pre-flight] Pinging win-rpc agents on {} node(s)...", all_nodes.len());
            let unreachable = preflight_reachability_check(&all_nodes, &self.rpc);
            if !unreachable.is_empty() {
                self.events.emit(EventLevel::Error, "preflight.reachability", None,
                    &format!("{} node(s) unreachable", unreachable.len()),
                    json!({"unreachable_nodes": unreachable}));
                error!(
                    "[Pre-flight] {} node(s) unreachable: {} — \
                     check that the win-rpc agent is running and firewall port {} is open",
                    unreachable.len(),
                    unreachable.join(", "),
                    self.cli.rpc_port,
                );
                bail!(
                    "Pre-flight failed: {} of {} node(s) unreachable ({}). \
                     Use --skip-reachability-check to bypass.",
                    unreachable.len(),
                    total_nodes,
                    unreachable.join(", "),
                );
            }
            info!("[Pre-flight] All {} node(s) reachable via agent ping", all_nodes.len());
        }

        let all_results: Arc<Mutex<Vec<NodeUpdateResult>>> = Arc::new(Mutex::new(Vec::new()));

        // ---- Handle resume / retry-failed ----
        let mut run_state = if let Some(prev) = existing_state {
            if self.cli.retry_failed {
                // Collect failed nodes from previous run into a single batch
                let failed: Vec<String> = prev
                    .failed_nodes()
                    .iter()
                    .map(|n| n.to_string())
                    .collect();
                if failed.is_empty() {
                    info!("[State] No failed nodes in previous run — nothing to retry");
                    return self.build_report(start_time, start_instant, total_nodes, all_results);
                }
                info!(
                    "[State] --retry-failed: retrying {} failed node(s): {}",
                    failed.len(),
                    failed.join(", ")
                );
                // Filter all_nodes to only include the failed nodes that are still online
                all_nodes = all_nodes
                    .into_iter()
                    .filter(|n| failed.iter().any(|f| f.eq_ignore_ascii_case(n)))
                    .collect();

                // Carry over completed results from previous run
                for ns in &prev.node_states {
                    if ns.status == NodeStatus::Done {
                        if let Some(ref r) = ns.result {
                            all_results.lock().unwrap().push(r.clone());
                        }
                    }
                }

                // Reset failed nodes to pending for the retry
                let mut new_state = prev;
                for node in &all_nodes {
                    new_state.set_node_status(node, NodeStatus::Pending);
                }
                new_state.phase = RunPhase::Fleet;
                new_state.current_batch = 0;
                new_state
            } else {
                // --resume: filter to pending + failed nodes, continue from last batch
                let remaining: Vec<String> = prev
                    .pending_nodes()
                    .iter()
                    .chain(prev.failed_nodes().iter())
                    .map(|n| n.to_string())
                    .collect();
                if remaining.is_empty() {
                    info!("[State] All nodes already completed — nothing to resume");
                    return self.build_report(start_time, start_instant, total_nodes, all_results);
                }
                info!(
                    "[State] --resume: continuing with {} remaining node(s): {}",
                    remaining.len(),
                    remaining.join(", ")
                );
                // Filter all_nodes to only include remaining nodes that are still online
                all_nodes = all_nodes
                    .into_iter()
                    .filter(|n| remaining.iter().any(|r| r.eq_ignore_ascii_case(n)))
                    .collect();

                // Carry over completed results
                for ns in &prev.node_states {
                    if ns.status == NodeStatus::Done {
                        if let Some(ref r) = ns.result {
                            all_results.lock().unwrap().push(r.clone());
                        }
                    }
                }

                // Clear pause state when resuming
                let mut resumed = prev;
                if resumed.pause_requested || resumed.phase == RunPhase::Paused {
                    info!("[State] Clearing pause state from previous run");
                    resumed.pause_requested = false;
                    resumed.phase = RunPhase::Fleet;
                    let _ = RunState::clear_pause_signal(&state_dir, &self.cli.cluster);
                }
                resumed
            }
        } else {
            RunState::new(
                &format!("cau-{:x}", start_time.timestamp_millis()),
                &self.cli.cluster,
                &start_time.to_rfc3339(),
                &all_nodes,
            )
        };

        // Save initial state
        if let Err(e) = run_state.save(&state_path) {
            warn!("[State] Failed to save initial state: {:#}", e);
        }
        self.sync_shared_state(&run_state);

        let is_upgrade_mode = self.cli.upgrade_iso.is_some();
        if is_upgrade_mode {
            info!(
                "[Plan] Rolling OS upgrade mode — ISO: {}",
                self.cli.upgrade_iso.as_deref().unwrap()
            );
        }

        // ---- Single-node fast path ----
        if total_nodes == 1 {
            info!("[Plan] Single-node cluster detected — using simplified update path");
            info!("[Plan] Drain/resume will be skipped (no other nodes to host workloads)");
            warn!(
                "[Plan] Quorum will be temporarily lost during reboot — \
                 this is expected for a single-node cluster"
            );

            let node = all_nodes[0].clone();

            // Pre-flight applicability check for single-node path too (skip in upgrade mode).
            if !is_upgrade_mode && !self.cli.skip_applicability_check {
                info!("[Pre-flight] Scanning '{}' for available updates...", node);
                let wua = WuaUpdater::new(&node, &self.cli.wua_query, self.rpc.clone());
                match wua.scan() {
                    Ok(updates) if updates.is_empty() => {
                        info!(
                            "[Pre-flight] No applicable updates found on '{}' — nothing to do",
                            node
                        );
                        return self.build_report(
                            start_time, start_instant, total_nodes, all_results,
                        );
                    }
                    Ok(updates) => {
                        info!(
                            "[Pre-flight] {} update(s) available on '{}' — proceeding",
                            updates.len(),
                            node
                        );
                    }
                    Err(e) => {
                        warn!(
                            "[Pre-flight] Could not scan '{}' for updates (proceeding): {:#}",
                            node, e
                        );
                    }
                }
            }

            let result = self.update_single_node(&node)?;
            all_results.lock().unwrap().push(result);

            // Post-upgrade cluster steps for single-node (if in upgrade mode).
            if is_upgrade_mode {
                let remote = RemoteNodeOps::new(self.rpc.clone());
                let _ = os_upgrade::post_upgrade_cluster_steps(&remote, &node);
            }

            return self.build_report(start_time, start_instant, total_nodes, all_results);
        }

        // ---- Step 2: Apply node ordering if specified ----
        if let Some(ref order) = self.cli.node_order {
            let mut ordered: Vec<String> = order
                .iter()
                .filter(|o| all_nodes.iter().any(|n| n.eq_ignore_ascii_case(o)))
                .cloned()
                .collect();
            let remaining: Vec<String> = all_nodes
                .iter()
                .filter(|n| !order.iter().any(|o| n.eq_ignore_ascii_case(o)))
                .cloned()
                .collect();
            ordered.extend(remaining);
            all_nodes = ordered;
            info!("[Plan] Node order applied: {}", all_nodes.join(", "));
        }

        // ---- Step 3: Quorum-safe batch sizing ----
        let quorum_needed = ClusterOps::quorum_needed(total_nodes, true);
        let max_offline = (total_nodes + 1).saturating_sub(quorum_needed);
        let safe_batch = self
            .cli
            .batch_size
            .min(max_offline.saturating_sub(self.cli.quorum_margin))
            .max(1);
        info!(
            "[Plan] Quorum needs {} votes | max offline: {} | safe batch: {}",
            quorum_needed, max_offline, safe_batch
        );

        // ---- Step 4: Pre-flight storage health ----
        // Route storage queries through the first available node.
        let storage_target = all_nodes.first().cloned().unwrap_or_default();
        let storage = StorageHealth::new(&self.cli.cluster, self.rpc.clone(), &storage_target);

        if !self.cli.no_storage_check {
            info!("[Pre-flight] Checking S2D storage health...");
            let healthy = storage.is_healthy()?;
            self.events.emit(EventLevel::Info, "storage.check", None,
                &format!("Pre-flight storage health: {}", if healthy { "healthy" } else { "unhealthy" }),
                json!({"healthy": healthy, "target_node": storage_target}));
            if !healthy {
                return Err(CauError::StorageUnhealthy.into());
            }
        }

        // ---- Step 4.5: Pre-flight update applicability check (skip in upgrade mode) ----
        if !is_upgrade_mode && !self.cli.skip_applicability_check {
            let probe_node = all_nodes.first().cloned().unwrap_or_default();
            info!(
                "[Pre-flight] Scanning '{}' for available updates...",
                probe_node
            );
            let wua = WuaUpdater::new(&probe_node, &self.cli.wua_query, self.rpc.clone());
            match wua.scan() {
                Ok(updates) if updates.is_empty() => {
                    info!(
                        "[Pre-flight] No applicable updates found on '{}' — nothing to do",
                        probe_node
                    );
                    return self.build_report(start_time, start_instant, total_nodes, all_results);
                }
                Ok(updates) => {
                    info!(
                        "[Pre-flight] {} update(s) available on '{}' — proceeding",
                        updates.len(),
                        probe_node
                    );
                }
                Err(e) => {
                    warn!(
                        "[Pre-flight] Could not scan '{}' for updates (proceeding): {:#}",
                        probe_node, e
                    );
                }
            }
        }

        // ---- Step 5: Canary phase ----
        let canary_count = if self.cli.no_canary {
            0
        } else {
            self.cli.canary
        };

        if canary_count > 0 && all_nodes.len() > canary_count {
            info!("");
            info!("{}", separator);
            info!(
                "  CANARY PHASE — Updating {} node(s) first",
                canary_count
            );
            info!("{}", separator);

            run_state.phase = RunPhase::Canary;
            let canary_nodes: Vec<String> = all_nodes.drain(..canary_count).collect();
            let canary_results = self.update_batch(&canary_nodes)?;

            let canary_failed = canary_results
                .iter()
                .any(|r| !r.update_succeeded || !r.resume_succeeded);

            // Update run state with canary results
            for r in &canary_results {
                run_state.set_node_result(&r.node_name, r);
            }
            if let Err(e) = run_state.save(&state_path) {
                warn!("[State] Failed to save canary checkpoint: {:#}", e);
            }
            self.sync_shared_state(&run_state);

            all_results.lock().unwrap().extend(canary_results);

            if canary_failed {
                error!("[ABORT] Canary node(s) failed — aborting fleet update");
                return self.build_report(start_time, start_instant, total_nodes, all_results);
            }

            // Bake period: monitor canaries for a configured duration
            let bake_duration = Duration::from_secs(self.cli.bake_time * 60);
            info!(
                "[Canary] Bake period: {}m — monitoring for issues...",
                self.cli.bake_time
            );
            self.events.emit(EventLevel::Info, "canary.bake_started", None,
                &format!("Canary bake started ({}m)", self.cli.bake_time),
                json!({"duration_mins": self.cli.bake_time, "canary_nodes": canary_nodes}));
            let bake_start = Utc::now();
            let bake_deadline = Instant::now() + bake_duration;
            let remote = RemoteNodeOps::new(self.rpc.clone());

            while Instant::now() < bake_deadline {
                thread::sleep(Duration::from_secs(300));
                let mut bake_ok = true;

                for cn in &canary_nodes {
                    match self.cluster.get_node_state_str(cn) {
                        Ok("Up") => {}
                        Ok(state) => {
                            error!(
                                "[Canary] ALERT: '{}' is '{}' during bake!",
                                cn, state
                            );
                            bake_ok = false;
                        }
                        Err(e) => {
                            error!("[Canary] Cannot query '{}': {:#}", cn, e);
                            bake_ok = false;
                        }
                    }

                    match remote.check_node_health(cn, bake_start) {
                        Ok((reboots, bsods)) if reboots > 0 || bsods > 0 => {
                            error!(
                                "[Canary] ALERT: '{}' — {} unexpected reboots, {} BSODs",
                                cn, reboots, bsods
                            );
                            bake_ok = false;
                        }
                        Err(e) => warn!("[Canary] Health check error for '{}': {:#}", cn, e),
                        _ => {}
                    }
                }

                if !bake_ok {
                    error!("[ABORT] Canary bake detected issues — aborting fleet");
                    return self.build_report(start_time, start_instant, total_nodes, all_results);
                }

                let remaining = bake_deadline
                    .checked_duration_since(Instant::now())
                    .unwrap_or_default();
                info!(
                    "[Canary] Bake: {:.0}m remaining — canaries healthy",
                    remaining.as_secs_f64() / 60.0
                );
            }

            self.events.emit(EventLevel::Info, "canary.bake_completed", None,
                "Canary bake completed — healthy",
                json!({"healthy": true}));
            info!("[Canary] Bake completed — proceeding with fleet.");
        }

        // ---- Step 6: Fleet update in parallel batches ----
        run_state.phase = RunPhase::Fleet;
        let batches: Vec<Vec<String>> = all_nodes
            .chunks(safe_batch)
            .map(|c| c.to_vec())
            .collect();
        run_state.total_batches = batches.len();

        info!("");
        info!("{}", separator);
        info!(
            "  FLEET UPDATE — {} nodes in {} batch(es) of <= {}",
            all_nodes.len(),
            batches.len(),
            safe_batch
        );
        info!("{}", separator);

        for (i, batch) in batches.iter().enumerate() {
            // ---- Role move detection (Gap #37) ----
            // If a CAU cluster role exists, verify we still own it.
            let cau_role = crate::cau_role::CauRole::new(&self.cli.cluster);
            if let Ok(false) = cau_role.is_local() {
                let owner = cau_role.get_owner().unwrap_or(None).unwrap_or_else(|| "unknown".to_string());
                warn!(
                    "[ABORT] CAU role has moved to '{}' — another node is now the coordinator. \
                     Saving state and stopping.",
                    owner
                );
                self.events.emit(EventLevel::Warn, "run.role_moved", None,
                    &format!("CAU role moved to '{}', aborting", owner),
                    json!({"new_owner": owner}));
                run_state.phase = RunPhase::Paused;
                let _ = run_state.save(&state_path);
                break;
            }

            run_state.current_batch = i + 1;
            info!(
                "\n--- Batch {}/{}: [{}] ---",
                i + 1,
                batches.len(),
                batch.join(", ")
            );
            self.events.emit(EventLevel::Info, "batch.started", None,
                &format!("Batch {}/{} started", i + 1, batches.len()),
                json!({"batch_number": i + 1, "total_batches": batches.len(), "nodes": batch}));

            // Pre-batch storage gate
            if !self.cli.no_storage_check {
                let storage_ok = storage.wait_for_healthy(Duration::from_secs(self.cli.storage_wait_timeout), Duration::from_secs(30))?;
                self.events.emit(EventLevel::Info, "storage.check", None,
                    &format!("Pre-batch storage health: {}", if storage_ok { "healthy" } else { "unhealthy" }),
                    json!({"healthy": storage_ok, "target_node": &storage_target}));
                if !storage_ok {
                    error!("[ABORT] Storage unhealthy before batch {} — stopping", i + 1);
                    break;
                }
            }

            let batch_results = self.update_batch(batch)?;
            let batch_failed = batch_results
                .iter()
                .any(|r| !r.update_succeeded || !r.resume_succeeded);

            {
                let succeeded: Vec<&str> = batch_results.iter()
                    .filter(|r| r.update_succeeded && r.resume_succeeded)
                    .map(|r| r.node_name.as_str()).collect();
                let failed: Vec<&str> = batch_results.iter()
                    .filter(|r| !r.update_succeeded || !r.resume_succeeded)
                    .map(|r| r.node_name.as_str()).collect();
                self.events.emit(EventLevel::Info, "batch.completed", None,
                    &format!("Batch {}/{} completed", i + 1, batches.len()),
                    json!({"batch_number": i + 1, "succeeded": succeeded, "failed": failed}));
            }

            // Checkpoint: update run state with batch results
            for r in &batch_results {
                run_state.set_node_result(&r.node_name, r);
            }
            if let Err(e) = run_state.save(&state_path) {
                warn!("[State] Failed to save batch {} checkpoint: {:#}", i + 1, e);
            }
            self.sync_shared_state(&run_state);

            all_results.lock().unwrap().extend(batch_results);

            if batch_failed {
                warn!(
                    "[WARN] Batch {}/{} had failures — continuing with next batch",
                    i + 1,
                    batches.len()
                );
            }

            // ---- Between-batch pause check ----
            if i + 1 < batches.len() {
                let should_pause = RunState::is_pause_signaled(&state_dir, &self.cli.cluster)
                    || self.cli.maintenance_window_end.as_ref().map_or(false, |w| {
                        is_past_maintenance_window(w)
                    });

                if should_pause {
                    let reason = if RunState::is_pause_signaled(&state_dir, &self.cli.cluster) {
                        "pause signal received"
                    } else {
                        "maintenance window expired"
                    };
                    self.events.emit(EventLevel::Info, "run.paused", None,
                        &format!("Run paused after batch {}/{}", i + 1, batches.len()),
                        json!({"reason": reason, "batch_number": i + 1}));
                    info!(
                        "[Pause] Pausing after batch {}/{} ({}) — use --resume to continue",
                        i + 1,
                        batches.len(),
                        reason,
                    );
                    run_state.phase = RunPhase::Paused;
                    run_state.pause_requested = true;
                    if let Err(e) = run_state.save(&state_path) {
                        warn!("[State] Failed to save paused state: {:#}", e);
                    }
                    self.sync_shared_state(&run_state);
                    let _ = RunState::clear_pause_signal(&state_dir, &self.cli.cluster);
                    return self.build_report(start_time, start_instant, total_nodes, all_results);
                }
            }
        }

        // ---- Post-fleet: Rolling OS upgrade cluster steps ----
        if is_upgrade_mode {
            // After all nodes upgraded: update cluster functional level and storage pool.
            let target = all_results
                .lock()
                .unwrap()
                .iter()
                .find(|r| r.update_succeeded && r.reboot_succeeded)
                .map(|r| r.node_name.clone());
            if let Some(ref target_node) = target {
                let remote = RemoteNodeOps::new(self.rpc.clone());
                let _ = os_upgrade::post_upgrade_cluster_steps(&remote, target_node);
            } else {
                warn!(
                    "[Post-Upgrade] No successfully upgraded node available for cluster admin steps"
                );
            }
        }

        // ---- Mark run complete and archive state ----
        run_state.phase = RunPhase::Complete;
        if let Err(e) = run_state.save(&state_path) {
            warn!("[State] Failed to save final state: {:#}", e);
        }
        self.sync_shared_state(&run_state);
        if let Err(e) = RunState::archive(&state_path) {
            warn!("[State] Failed to archive state file: {:#}", e);
        }

        self.build_report(start_time, start_instant, total_nodes, all_results)
    }

    /// Update a single batch of nodes in parallel.
    /// Phases: maintenance check -> drain -> S2D settle -> install (with retry) -> reboot -> stabilize -> resume
    fn update_batch(&self, nodes: &[String]) -> Result<Vec<NodeUpdateResult>> {
        let batch_timer = Instant::now();
        let drain_timeout = Duration::from_secs(self.cli.drain_timeout * 60);
        let reboot_timeout = Duration::from_secs(self.cli.reboot_timeout * 60);
        let stabilization = Duration::from_secs(self.cli.stabilization);
        let failback = !self.cli.no_failback;
        let query = self.cli.wua_query.clone();
        let cluster_name = self.cli.cluster.clone();
        let check_storage = !self.cli.no_storage_check;
        let storage_wait = Duration::from_secs(self.cli.storage_wait_timeout);
        let max_retries = self.cli.max_retries;
        let force_drain = self.cli.force_drain;
        let pre_update_script = self.cli.pre_update_script.clone();
        let post_update_script = self.cli.post_update_script.clone();
        let pre_reboot_script = self.cli.pre_reboot_script.clone();
        let upgrade_iso = self.cli.upgrade_iso.clone();
        let upgrade_timeout = Duration::from_secs(self.cli.upgrade_timeout * 60);
        let rpc = self.rpc.clone();

        // Stage tracking for this batch
        let mut stages: HashMap<String, Vec<StageEntry>> = HashMap::new();

        // ==== Phase 0: Storage maintenance mode validation ====
        if !self.cli.skip_maintenance_check && !self.cli.no_storage_check {
            self.set_stages(&mut stages, nodes, NodeStage::ValidatingMaintenance);
            info!(
                "[Batch] Phase 0: Validating S2D maintenance mode for {} node(s)...",
                nodes.len()
            );
            let validation_timeout = Duration::from_secs(60);
            let validation_results: Vec<(String, Result<bool>)> =
                parallel_map(nodes, {
                    let rpc = rpc.clone();
                    move |node| {
                        let remote = RemoteNodeOps::new(rpc.clone());
                        let result = remote
                            .validate_maintenance(&node, validation_timeout)
                            .map(|r| r.safe);
                        (node, result)
                    }
                });

            let mut any_unsafe = false;
            for (node, result) in &validation_results {
                match result {
                    Ok(true) => {
                        info!("[Maintenance] '{}' — safe to drain", node);
                    }
                    Ok(false) => {
                        error!(
                            "[Maintenance] '{}' — S2D cannot tolerate losing this node",
                            node
                        );
                        any_unsafe = true;
                    }
                    Err(e) => {
                        warn!(
                            "[Maintenance] '{}' — validation failed (proceeding): {:#}",
                            node, e
                        );
                        // Treat handler errors as non-blocking (agent may not support it yet).
                    }
                }
            }

            if any_unsafe {
                error!(
                    "[ABORT] Storage maintenance validation failed — batch aborted to prevent data loss"
                );
                return Ok(nodes
                    .iter()
                    .map(|n| {
                        let err_msg = "Batch aborted: S2D maintenance validation failed";
                        let cat = ErrorCategory::MaintenanceUnsafe;
                        let rem = error_classifier::remediation(&cat).to_string();
                        NodeUpdateResult {
                            node_name: n.clone(),
                            drain_succeeded: false,
                            update_succeeded: false,
                            reboot_succeeded: false,
                            resume_succeeded: false,
                            updates: vec![],
                            error: Some(err_msg.into()),
                            duration_secs: 0.0,
                            attempts: 0,
                            os_version_before: None,
                            os_version_after: None,
                            error_category: Some(cat),
                            remediation: Some(rem),
                            phases: vec![],
                            stage_history: stages.remove(n).unwrap_or_default(),
                        }
                    })
                    .collect());
            }
        }

        // ==== Phase 0.5: Pre-drain cluster state snapshot ====
        let pre_snapshot = match ClusterSnapshot::capture(&cluster_name) {
            Ok(snap) => {
                snap.log_summary("pre-drain");
                Some(snap)
            }
            Err(e) => {
                warn!(
                    "[Snapshot] Failed to capture pre-drain snapshot (proceeding): {:#}",
                    e
                );
                None
            }
        };

        // ==== Phase 1: Parallel drain ====
        self.set_stages(&mut stages, nodes, NodeStage::Draining);
        let drain_ts = Utc::now().to_rfc3339();
        let drain_timer = Instant::now();
        info!("[Batch] Phase 1: Draining {} node(s)...", nodes.len());
        self.events.emit(EventLevel::Info, "node.drain_started", None,
            &format!("Draining {} node(s)", nodes.len()),
            json!({"nodes": nodes, "timeout_secs": drain_timeout.as_secs()}));
        let drain_results: Vec<(String, Result<()>)> =
            parallel_map(nodes, {
                let cn = cluster_name.clone();
                let rpc = rpc.clone();
                move |node| {
                    let ops = ClusterOps::new(&cn);
                    let result = ops.drain_node(
                        &node,
                        drain_timeout,
                        force_drain,
                        Some(&rpc),
                    );
                    (node, result)
                }
            });

        let drain_secs = drain_timer.elapsed().as_secs_f64();

        // Emit drain completed event
        {
            let ok: Vec<&str> = drain_results.iter().filter(|(_, r)| r.is_ok()).map(|(n, _)| n.as_str()).collect();
            let failed: Vec<&str> = drain_results.iter().filter(|(_, r)| r.is_err()).map(|(n, _)| n.as_str()).collect();
            let level = if failed.is_empty() { EventLevel::Info } else { EventLevel::Error };
            self.events.emit(level, "node.drain_completed", None,
                &format!("Drain completed: {} ok, {} failed", ok.len(), failed.len()),
                json!({"ok": ok, "failed": failed}));
        }

        // If any drain failed, roll back and abort the batch
        let any_drain_failed = drain_results.iter().any(|(_, r)| r.is_err());
        if any_drain_failed {
            let failed: Vec<&str> = drain_results
                .iter()
                .filter(|(_, r)| r.is_err())
                .map(|(n, _)| n.as_str())
                .collect();
            error!(
                "[Batch] Drain failed on [{}]. Rolling back.",
                failed.join(", ")
            );

            for (node, result) in &drain_results {
                if result.is_ok() {
                    let ops = ClusterOps::new(&cluster_name);
                    if let Err(e) = ops.resume_node(node, failback) {
                        error!("[Resume] Rollback failed for '{}': {:#}", node, e);
                    }
                }
            }

            return Ok(nodes
                .iter()
                .map(|n| {
                    let drained = drain_results
                        .iter()
                        .find(|(name, _)| name == n)
                        .map(|(_, r)| r.is_ok())
                        .unwrap_or(false);
                    let err_msg: String = if drained {
                        "Batch aborted: another node failed to drain".into()
                    } else {
                        "Drain failed".into()
                    };
                    let cat = classify_error(&err_msg, "drain", n);
                    let rem = error_classifier::remediation(&cat).to_string();
                    NodeUpdateResult {
                        node_name: n.clone(),
                        drain_succeeded: drained,
                        update_succeeded: false,
                        reboot_succeeded: false,
                        resume_succeeded: false,
                        updates: vec![],
                        error: Some(err_msg),
                        duration_secs: drain_secs,
                        attempts: 1,
                        os_version_before: None,
                        os_version_after: None,
                        error_category: Some(cat),
                        remediation: Some(rem),
                        phases: vec![PhaseResult {
                            phase: "drain".into(),
                            started_at: drain_ts.clone(),
                            duration_secs: drain_secs,
                            succeeded: drained,
                            detail: None,
                        }],
                        stage_history: stages.remove(n).unwrap_or_default(),
                    }
                })
                .collect());
        }

        // ==== Phase 1.5: Wait for S2D to settle after drain ====
        if check_storage {
            self.set_stages(&mut stages, nodes, NodeStage::WaitingForStorage);
            info!("[Batch] Phase 1.5: S2D stabilization post-drain...");
            // Use first node in batch that wasn't drained for the storage query.
            // All nodes in the batch are drained, so pick any online node from cluster.
            // Fallback: use the first node anyway (agent may still be running).
            let storage_node = nodes.first().cloned().unwrap_or_default();
            let storage = StorageHealth::new(&cluster_name, rpc.clone(), &storage_node);
            let _ = storage.wait_for_healthy(storage_wait, Duration::from_secs(15));
        }

        // ==== Phase 1.8: Capture pre-install OS versions ====
        let target_version = self.cli.target_version.clone();
        let pre_versions: HashMap<String, String> = {
            let results: Vec<(String, Option<String>)> = parallel_map(nodes, {
                let rpc = rpc.clone();
                move |node| {
                    let remote = RemoteNodeOps::new(rpc.clone());
                    let ver = match remote.get_os_version(&node) {
                        Ok(v) => {
                            info!("[Version] '{}' pre-update: {} (build {})", node, v.version, v.build);
                            Some(v.version)
                        }
                        Err(e) => {
                            warn!("[Version] Could not get OS version for '{}': {:#}", node, e);
                            None
                        }
                    };
                    (node, ver)
                }
            });
            results.into_iter().filter_map(|(n, v)| v.map(|v| (n, v))).collect()
        };

        // ==== Phase 1.9: Pre-update script hook ====
        if let Some(ref script) = pre_update_script {
            info!(
                "[Batch] Phase 1.9: Running pre-update script on {} node(s)...",
                nodes.len()
            );
            let hook_results: Vec<(String, Result<()>)> =
                parallel_map(nodes, {
                    let rpc = rpc.clone();
                    let script = script.clone();
                    let cluster = cluster_name.clone();
                    move |node| {
                        let remote = RemoteNodeOps::new(rpc.clone());
                        let result = run_hook(&remote, &node, &script, "pre-update", &cluster);
                        (node, result)
                    }
                });
            for (node, result) in &hook_results {
                if let Err(e) = result {
                    error!(
                        "[Hook] Pre-update script failed on '{}': {:#}",
                        node, e
                    );
                }
            }
        }

        // ==== Phase 2+3: Install + Reboot (WUA or Rolling OS Upgrade) ====
        let update_results: Vec<(String, Vec<UpdateInstallResult>, u32)>;
        let reboot_results: HashMap<String, bool>;
        let install_ts: String;
        let install_secs: f64;
        let reboot_phase_ts: Option<String>;
        let reboot_phase_secs: Option<f64>;

        if let Some(ref iso_path) = upgrade_iso {
            // ---- Rolling OS Upgrade path ----
            install_ts = Utc::now().to_rfc3339();
            let install_timer = Instant::now();
            self.set_stages(&mut stages, nodes, NodeStage::Installing);
            info!(
                "[Batch] Phase 2: Rolling OS upgrade on {} node(s) (ISO: {})...",
                nodes.len(),
                iso_path
            );
            self.events.emit(EventLevel::Info, "node.install_started", None,
                &format!("Rolling OS upgrade on {} node(s)", nodes.len()),
                json!({"nodes": nodes, "iso_path": iso_path}));
            let upgrade_results: Vec<(String, bool, bool)> = parallel_map(nodes, {
                let rpc = rpc.clone();
                let iso = iso_path.clone();
                let timeout = upgrade_timeout;
                move |node| {
                    let remote = RemoteNodeOps::new(rpc.clone());
                    let (upgrade_ok, reboot_ok) =
                        os_upgrade::upgrade_node(&remote, &node, &iso, timeout);
                    (node, upgrade_ok, reboot_ok)
                }
            });

            // Convert upgrade results to the same types used by WUA path.
            update_results = upgrade_results
                .iter()
                .map(|(node, ok, _)| {
                    let result = if *ok {
                        UpdateInstallResult {
                            kb_id: "OS-UPGRADE".into(),
                            title: "Rolling OS upgrade via setup.exe".into(),
                            result_code: UpdateResultCode::Succeeded,
                            hresult: 0,
                            reboot_required: true,
                        }
                    } else {
                        UpdateInstallResult {
                            kb_id: "OS-UPGRADE".into(),
                            title: "Rolling OS upgrade via setup.exe".into(),
                            result_code: UpdateResultCode::Failed,
                            hresult: -1,
                            reboot_required: true,
                        }
                    };
                    (node.clone(), vec![result], 1u32)
                })
                .collect();
            reboot_results = upgrade_results
                .into_iter()
                .map(|(node, _, reboot_ok)| (node, reboot_ok))
                .collect();

            // Stabilization after upgrade (use configured stabilization time).
            info!(
                "[Batch] Phase 3.5: Post-upgrade stabilization ({:.0}s)...",
                stabilization.as_secs_f64()
            );
            thread::sleep(stabilization);
            install_secs = install_timer.elapsed().as_secs_f64();
            reboot_phase_ts = None;
            reboot_phase_secs = None;
        } else {
            // ---- WUA patching path (original flow) ----
            install_ts = Utc::now().to_rfc3339();
            let install_timer = Instant::now();
            self.set_stages(&mut stages, nodes, NodeStage::Installing);
            info!(
                "[Batch] Phase 2: Installing updates on {} node(s) (max {} attempts)...",
                nodes.len(),
                max_retries
            );
            self.events.emit(EventLevel::Info, "node.install_started", None,
                &format!("Installing updates on {} node(s)", nodes.len()),
                json!({"nodes": nodes, "max_retries": max_retries}));
            update_results = parallel_map(nodes, {
                let q = query.clone();
                let rpc = rpc.clone();
                move |node| {
                    let wua = WuaUpdater::new(&node, &q, rpc.clone());
                    let mut last_results = Vec::new();
                    let mut attempts = 0u32;

                    for attempt in 1..=max_retries {
                        attempts = attempt;
                        match wua.install_updates() {
                            Ok(results) => {
                                let all_ok = results.is_empty()
                                    || results.iter().all(|u| u.result_code.is_success());
                                last_results = results;
                                if all_ok {
                                    break;
                                }
                                if attempt < max_retries {
                                    warn!(
                                        "[WUA] {}: attempt {}/{} had failures, retrying in 30s...",
                                        node, attempt, max_retries
                                    );
                                    thread::sleep(Duration::from_secs(30));
                                }
                            }
                            Err(e) => {
                                error!(
                                    "[WUA] {}: attempt {}/{} error: {:#}",
                                    node, attempt, max_retries, e
                                );
                                last_results = vec![UpdateInstallResult {
                                    kb_id: "ERROR".into(),
                                    title: format!("{:#}", e),
                                    result_code: UpdateResultCode::Failed,
                                    hresult: -1,
                                    reboot_required: false,
                                }];
                                if attempt < max_retries {
                                    thread::sleep(Duration::from_secs(30));
                                }
                            }
                        }
                    }
                    (node, last_results, attempts)
                }
            });
            install_secs = install_timer.elapsed().as_secs_f64();

            // ==== Phase 2.5: Post-update script hook ====
            if let Some(ref script) = post_update_script {
                info!(
                    "[Batch] Phase 2.5: Running post-update script on {} node(s)...",
                    nodes.len()
                );
                let hook_results: Vec<(String, Result<()>)> =
                    parallel_map(nodes, {
                        let rpc = rpc.clone();
                        let script = script.clone();
                        let cluster = cluster_name.clone();
                        move |node| {
                            let remote = RemoteNodeOps::new(rpc.clone());
                            let result =
                                run_hook(&remote, &node, &script, "post-update", &cluster);
                            (node, result)
                        }
                    });
                for (node, result) in &hook_results {
                    if let Err(e) = result {
                        error!(
                            "[Hook] Post-update script failed on '{}': {:#}",
                            node, e
                        );
                    }
                }
            }

            // ==== Phase 2.8: Pre-reboot script hook ====
            let any_reboot = update_results
                .iter()
                .any(|(_, updates, _)| updates.iter().any(|u| u.reboot_required));

            if any_reboot {
                if let Some(ref script) = pre_reboot_script {
                    info!(
                        "[Batch] Phase 2.8: Running pre-reboot script on node(s) needing reboot..."
                    );
                    let needs_reboot: Vec<String> = update_results
                        .iter()
                        .filter(|(_, updates, _)| updates.iter().any(|u| u.reboot_required))
                        .map(|(n, _, _)| n.clone())
                        .collect();
                    let hook_results: Vec<(String, Result<()>)> =
                        parallel_map(&needs_reboot, {
                            let rpc = rpc.clone();
                            let script = script.clone();
                            let cluster = cluster_name.clone();
                            move |node| {
                                let remote = RemoteNodeOps::new(rpc.clone());
                                let result =
                                    run_hook(&remote, &node, &script, "pre-reboot", &cluster);
                                (node, result)
                            }
                        });
                    for (node, result) in &hook_results {
                        if let Err(e) = result {
                            error!(
                                "[Hook] Pre-reboot script failed on '{}': {:#}",
                                node, e
                            );
                        }
                    }
                }
            }

            // ==== Phase 2.9: Suspend Bitlocker for VHDX boot nodes ====
            if any_reboot {
                let needs_reboot: Vec<String> = update_results
                    .iter()
                    .filter(|(_, updates, _)| updates.iter().any(|u| u.reboot_required))
                    .map(|(n, _, _)| n.clone())
                    .collect();
                suspend_bitlocker_for_vhdx_nodes(&needs_reboot, &rpc);
            }

            // ==== Phase 3: Parallel reboot ====
            let reboot_ts_val = Utc::now().to_rfc3339();
            let reboot_timer = Instant::now();
            reboot_results = if any_reboot {
                self.set_stages(&mut stages, nodes, NodeStage::Rebooting);
                let needs_reboot_nodes: Vec<&str> = update_results.iter()
                    .filter(|(_, updates, _)| updates.iter().any(|u| u.reboot_required))
                    .map(|(n, _, _)| n.as_str()).collect();
                self.events.emit(EventLevel::Info, "node.reboot_started", None,
                    &format!("Rebooting {} node(s)", needs_reboot_nodes.len()),
                    json!({"nodes": needs_reboot_nodes}));
                info!("[Batch] Phase 3: Rebooting node(s)...");
                let results: Vec<(String, bool)> = parallel_map(nodes, {
                    let um = update_results
                        .iter()
                        .map(|(n, r, _)| (n.clone(), r.iter().any(|u| u.reboot_required)))
                        .collect::<HashMap<String, bool>>();
                    let rpc = rpc.clone();
                    move |node| {
                        let needs = um.get(&node).copied().unwrap_or(false);
                        if needs {
                            let remote = RemoteNodeOps::new(rpc.clone());
                            let ok = remote
                                .reboot_and_wait(&node, reboot_timeout)
                                .unwrap_or(false);
                            (node, ok)
                        } else {
                            info!("[Reboot] '{}' — no reboot needed", node);
                            (node, true)
                        }
                    }
                });
                results.into_iter().collect()
            } else {
                info!("[Batch] No reboots needed");
                nodes.iter().map(|n| (n.clone(), true)).collect()
            };
            reboot_phase_ts = if any_reboot { Some(reboot_ts_val) } else { None };
            reboot_phase_secs = if any_reboot { Some(reboot_timer.elapsed().as_secs_f64()) } else { None };

            // ==== Phase 3.5: Post-reboot stabilization ====
            self.set_stages(&mut stages, nodes, NodeStage::Stabilizing);
            info!(
                "[Batch] Phase 3.5: Stabilization ({:.0}s)...",
                stabilization.as_secs_f64()
            );
            thread::sleep(stabilization);
        }

        // Emit install_completed event
        {
            let per_node: Vec<serde_json::Value> = update_results.iter().map(|(n, updates, attempts)| {
                let ok = updates.is_empty() || updates.iter().all(|u| u.result_code.is_success());
                json!({"node": n, "success": ok, "update_count": updates.len(), "attempts": attempts})
            }).collect();
            self.events.emit(EventLevel::Info, "node.install_completed", None,
                &format!("Install completed on {} node(s)", nodes.len()),
                json!({"results": per_node}));
        }

        // Emit reboot_completed event
        {
            let ok: Vec<&str> = reboot_results.iter().filter(|(_, v)| **v).map(|(n, _)| n.as_str()).collect();
            let failed: Vec<&str> = reboot_results.iter().filter(|(_, v)| !**v).map(|(n, _)| n.as_str()).collect();
            let level = if failed.is_empty() { EventLevel::Info } else { EventLevel::Error };
            self.events.emit(level, "node.reboot_completed", None,
                &format!("Reboot completed: {} ok, {} failed", ok.len(), failed.len()),
                json!({"ok": ok, "failed": failed}));
        }

        // Index update results for quick lookup
        let update_map: HashMap<&str, (&Vec<UpdateInstallResult>, u32)> = update_results
            .iter()
            .map(|(n, r, a)| (n.as_str(), (r, *a)))
            .collect();

        // ==== Phase 3.8: Post-update OS version validation ====
        self.set_stages(&mut stages, nodes, NodeStage::Verifying);
        let post_versions: HashMap<String, String> = {
            let results: Vec<(String, Option<String>)> = parallel_map(nodes, {
                let rpc = rpc.clone();
                let target = target_version.clone();
                move |node| {
                    let remote = RemoteNodeOps::new(rpc.clone());
                    let ver = match remote.get_os_version(&node) {
                        Ok(v) => {
                            info!("[Version] '{}' post-update: {} (build {})", node, v.version, v.build);
                            if let Some(ref expected) = target {
                                if v.build != *expected {
                                    error!(
                                        "[Version] '{}' build mismatch: expected '{}', got '{}'",
                                        node, expected, v.build
                                    );
                                }
                            }
                            Some(v.version)
                        }
                        Err(e) => {
                            warn!("[Version] Could not get post-update OS version for '{}': {:#}", node, e);
                            None
                        }
                    };
                    (node, ver)
                }
            });
            results.into_iter().filter_map(|(n, v)| v.map(|v| (n, v))).collect()
        };

        // ==== Phase 4: Parallel resume ====
        let resume_ts = Utc::now().to_rfc3339();
        let resume_timer = Instant::now();
        self.set_stages(&mut stages, nodes, NodeStage::Resuming);
        info!("[Batch] Phase 4: Resuming {} node(s)...", nodes.len());
        self.events.emit(EventLevel::Info, "node.resume_started", None,
            &format!("Resuming {} node(s)", nodes.len()),
            json!({"nodes": nodes}));
        let resume_results: Vec<(String, bool)> = parallel_map(nodes, {
            let cn = cluster_name.clone();
            move |node| {
                let ops = ClusterOps::new(&cn);
                let ok = ops.resume_node(&node, failback).is_ok();
                (node, ok)
            }
        });
        let resume_secs = resume_timer.elapsed().as_secs_f64();
        let resume_map: HashMap<&str, bool> = resume_results
            .iter()
            .map(|(n, ok)| (n.as_str(), *ok))
            .collect();

        // Emit resume_completed event
        {
            let ok: Vec<&str> = resume_results.iter().filter(|(_, v)| *v).map(|(n, _)| n.as_str()).collect();
            let failed: Vec<&str> = resume_results.iter().filter(|(_, v)| !*v).map(|(n, _)| n.as_str()).collect();
            let level = if failed.is_empty() { EventLevel::Info } else { EventLevel::Error };
            self.events.emit(level, "node.resume_completed", None,
                &format!("Resume completed: {} ok, {} failed", ok.len(), failed.len()),
                json!({"ok": ok, "failed": failed}));
        }

        // ==== Phase 4.5: Post-resume cluster state validation ====
        if let Some(ref pre) = pre_snapshot {
            match ClusterSnapshot::capture(&cluster_name) {
                Ok(post) => {
                    post.log_summary("post-resume");
                    let changes = pre.diff(&post);
                    let has_critical = cluster_state::log_and_evaluate_changes(&changes);
                    if has_critical {
                        warn!(
                            "[Snapshot] Critical cluster state changes detected after batch — \
                             review the changes above before proceeding"
                        );
                    }
                }
                Err(e) => {
                    warn!(
                        "[Snapshot] Failed to capture post-resume snapshot: {:#}",
                        e
                    );
                }
            }
        }

        // ==== Assemble per-node results ====
        Ok(nodes
            .iter()
            .map(|node| {
                let (updates, attempts) = update_map
                    .get(node.as_str())
                    .map(|(u, a)| ((*u).clone(), *a))
                    .unwrap_or_else(|| (vec![], 1));

                let update_ok =
                    updates.is_empty() || updates.iter().all(|u| u.result_code.is_success());
                let reboot_ok = *reboot_results.get(node).unwrap_or(&true);
                let resume_ok = *resume_map.get(node.as_str()).unwrap_or(&false);

                // Classify errors if any phase failed
                let (error, error_category, remediation) = if !update_ok {
                    let failed_hr = updates
                        .iter()
                        .find(|u| matches!(u.result_code, UpdateResultCode::Failed))
                        .map(|u| u.hresult);
                    let msg = format!("Update installation failed on '{}'", node);
                    let ctx = error_classifier::ErrorContext {
                        phase: "install",
                        node,
                        hresult: failed_hr,
                    };
                    let cat = error_classifier::classify(&msg, &ctx);
                    let rem = error_classifier::remediation(&cat).to_string();
                    self.events.emit(EventLevel::Error, "error", Some(node), &msg,
                        json!({"phase": "install", "node": node, "error_category": format!("{:?}", cat)}));
                    (Some(msg), Some(cat), Some(rem))
                } else if !reboot_ok {
                    let msg = format!("Node '{}' did not return after reboot", node);
                    let cat = ErrorCategory::RebootHang;
                    let rem = error_classifier::remediation(&cat).to_string();
                    self.events.emit(EventLevel::Error, "error", Some(node), &msg,
                        json!({"phase": "reboot", "node": node, "error_category": "RebootHang"}));
                    (Some(msg), Some(cat), Some(rem))
                } else if !resume_ok {
                    let msg = format!("Failed to resume node '{}'", node);
                    let cat = classify_error(&msg, "resume", node);
                    let rem = error_classifier::remediation(&cat).to_string();
                    self.events.emit(EventLevel::Error, "error", Some(node), &msg,
                        json!({"phase": "resume", "node": node, "error_category": format!("{:?}", cat)}));
                    (Some(msg), Some(cat), Some(rem))
                } else {
                    (None, None, None)
                };

                // Record final stage
                let all_ok = update_ok && reboot_ok && resume_ok;
                let final_stage = if all_ok { NodeStage::Complete } else { NodeStage::Failed };
                let ts = Utc::now().to_rfc3339();
                let mut history = stages.remove(node).unwrap_or_default();
                history.push(StageEntry {
                    stage: final_stage.clone(),
                    entered_at: ts,
                });
                self.events.emit(
                    if all_ok { EventLevel::Info } else { EventLevel::Error },
                    "node.stage_changed",
                    Some(node),
                    &format!("{} -> {}", node, final_stage),
                    json!({"stage": final_stage.to_string()}),
                );

                let mut node_phases = vec![
                    PhaseResult {
                        phase: "drain".into(),
                        started_at: drain_ts.clone(),
                        duration_secs: drain_secs,
                        succeeded: true,
                        detail: None,
                    },
                    PhaseResult {
                        phase: "install".into(),
                        started_at: install_ts.clone(),
                        duration_secs: install_secs,
                        succeeded: update_ok,
                        detail: None,
                    },
                ];
                if let (Some(ref rts), Some(rsecs)) = (&reboot_phase_ts, reboot_phase_secs) {
                    node_phases.push(PhaseResult {
                        phase: "reboot".into(),
                        started_at: rts.clone(),
                        duration_secs: rsecs,
                        succeeded: reboot_ok,
                        detail: None,
                    });
                }
                node_phases.push(PhaseResult {
                    phase: "resume".into(),
                    started_at: resume_ts.clone(),
                    duration_secs: resume_secs,
                    succeeded: resume_ok,
                    detail: None,
                });

                NodeUpdateResult {
                    node_name: node.clone(),
                    drain_succeeded: true,
                    update_succeeded: update_ok,
                    reboot_succeeded: reboot_ok,
                    resume_succeeded: resume_ok,
                    updates,
                    error,
                    duration_secs: batch_timer.elapsed().as_secs_f64(),
                    attempts,
                    os_version_before: pre_versions.get(node).cloned(),
                    os_version_after: post_versions.get(node).cloned(),
                    error_category,
                    remediation,
                    phases: node_phases,
                    stage_history: history,
                }
            })
            .collect())
    }

    /// Simplified update path for single-node clusters.
    /// Skips drain/resume (no other nodes to host workloads).
    /// Warns about expected quorum loss during reboot.
    fn update_single_node(&self, node: &str) -> Result<NodeUpdateResult> {
        let reboot_timeout = Duration::from_secs(self.cli.reboot_timeout * 60);
        let max_retries = self.cli.max_retries;
        let node_start = Instant::now();
        let remote = RemoteNodeOps::new(self.rpc.clone());
        let nodes_vec = vec![node.to_string()];
        let mut stages: HashMap<String, Vec<StageEntry>> = HashMap::new();
        let mut node_phases: Vec<PhaseResult> = Vec::new();

        // ==== Pre-install OS version ====
        let version_before = match remote.get_os_version(node) {
            Ok(v) => {
                info!("[Single] '{}' pre-update: {} (build {})", node, v.version, v.build);
                Some(v.version)
            }
            Err(e) => {
                warn!("[Single] Could not get OS version for '{}': {:#}", node, e);
                None
            }
        };

        // ==== Pre-update script hook ====
        if let Some(ref script) = self.cli.pre_update_script {
            info!("[Single] Running pre-update script on '{}'...", node);
            if let Err(e) = run_hook(&remote, node, script, "pre-update", &self.cli.cluster) {
                error!("[Hook] Pre-update script failed on '{}': {:#}", node, e);
            }
        }

        // ==== Install / Upgrade ====
        let install_ts = Utc::now().to_rfc3339();
        let install_timer = Instant::now();
        self.set_stages(&mut stages, &nodes_vec, NodeStage::Installing);
        let last_results: Vec<UpdateInstallResult>;
        let update_ok: bool;
        let reboot_ok: bool;
        let attempts: u32;

        if let Some(ref iso_path) = self.cli.upgrade_iso {
            // ---- Rolling OS Upgrade path ----
            info!(
                "[Single] Rolling OS upgrade on '{}' (ISO: {})...",
                node, iso_path
            );
            let upgrade_timeout = Duration::from_secs(self.cli.upgrade_timeout * 60);
            let (u_ok, r_ok) =
                os_upgrade::upgrade_node(&remote, node, iso_path, upgrade_timeout);
            update_ok = u_ok;
            reboot_ok = r_ok;
            attempts = 1;
            let result_code = if update_ok {
                UpdateResultCode::Succeeded
            } else {
                UpdateResultCode::Failed
            };
            last_results = vec![UpdateInstallResult {
                kb_id: "OS-UPGRADE".into(),
                title: "Rolling OS upgrade via setup.exe".into(),
                result_code,
                hresult: if update_ok { 0 } else { -1 },
                reboot_required: true,
            }];
            node_phases.push(PhaseResult {
                phase: "install".into(),
                started_at: install_ts.clone(),
                duration_secs: install_timer.elapsed().as_secs_f64(),
                succeeded: update_ok,
                detail: None,
            });
        } else {
            // ---- WUA patching path ----
            info!(
                "[Single] Installing updates on '{}' (max {} attempts)...",
                node, max_retries
            );
            let wua = WuaUpdater::new(node, &self.cli.wua_query, self.rpc.clone());
            let mut wua_results: Vec<UpdateInstallResult> = Vec::new();
            let mut wua_attempts = 0u32;

            for attempt in 1..=max_retries {
                wua_attempts = attempt;
                match wua.install_updates() {
                    Ok(results) => {
                        let all_ok = results.is_empty()
                            || results.iter().all(|u| u.result_code.is_success());
                        wua_results = results;
                        if all_ok {
                            break;
                        }
                        if attempt < max_retries {
                            warn!(
                                "[Single] {}: attempt {}/{} had failures, retrying in 30s...",
                                node, attempt, max_retries
                            );
                            thread::sleep(Duration::from_secs(30));
                        }
                    }
                    Err(e) => {
                        error!(
                            "[Single] {}: attempt {}/{} error: {:#}",
                            node, attempt, max_retries, e
                        );
                        wua_results = vec![UpdateInstallResult {
                            kb_id: "ERROR".into(),
                            title: format!("{:#}", e),
                            result_code: UpdateResultCode::Failed,
                            hresult: -1,
                            reboot_required: false,
                        }];
                        if attempt < max_retries {
                            thread::sleep(Duration::from_secs(30));
                        }
                    }
                }
            }

            update_ok = wua_results.is_empty()
                || wua_results.iter().all(|u| u.result_code.is_success());
            attempts = wua_attempts;
            last_results = wua_results;
            node_phases.push(PhaseResult {
                phase: "install".into(),
                started_at: install_ts.clone(),
                duration_secs: install_timer.elapsed().as_secs_f64(),
                succeeded: update_ok,
                detail: None,
            });

            // ==== Post-update script hook ====
            if let Some(ref script) = self.cli.post_update_script {
                info!("[Single] Running post-update script on '{}'...", node);
                if let Err(e) =
                    run_hook(&remote, node, script, "post-update", &self.cli.cluster)
                {
                    error!("[Hook] Post-update script failed on '{}': {:#}", node, e);
                }
            }

            // ==== Reboot if needed ====
            let any_reboot = last_results.iter().any(|u| u.reboot_required);
            let reboot_ts = Utc::now().to_rfc3339();
            let reboot_timer = Instant::now();
            reboot_ok = if any_reboot {
                self.set_stages(&mut stages, &nodes_vec, NodeStage::Rebooting);
                // ==== Pre-reboot script hook ====
                if let Some(ref script) = self.cli.pre_reboot_script {
                    info!("[Single] Running pre-reboot script on '{}'...", node);
                    if let Err(e) =
                        run_hook(&remote, node, script, "pre-reboot", &self.cli.cluster)
                    {
                        error!("[Hook] Pre-reboot script failed on '{}': {:#}", node, e);
                    }
                }

                // Suspend Bitlocker if VHDX boot before rebooting.
                suspend_bitlocker_for_vhdx_nodes(&[node.to_string()], &self.rpc);

                warn!(
                    "[Single] Rebooting '{}' — cluster will lose quorum until node returns",
                    node
                );
                remote
                    .reboot_and_wait(node, reboot_timeout)
                    .unwrap_or(false)
            } else {
                info!("[Single] '{}' — no reboot needed", node);
                true
            };
            if any_reboot {
                node_phases.push(PhaseResult {
                    phase: "reboot".into(),
                    started_at: reboot_ts,
                    duration_secs: reboot_timer.elapsed().as_secs_f64(),
                    succeeded: reboot_ok,
                    detail: None,
                });
            }
        }

        // ==== Post-update OS version validation ====
        self.set_stages(&mut stages, &nodes_vec, NodeStage::Verifying);
        let version_after = match remote.get_os_version(node) {
            Ok(v) => {
                info!("[Single] '{}' post-update: {} (build {})", node, v.version, v.build);
                if let Some(ref expected) = self.cli.target_version {
                    if v.build != *expected {
                        error!(
                            "[Single] '{}' build mismatch: expected '{}', got '{}'",
                            node, expected, v.build
                        );
                    }
                }
                Some(v.version)
            }
            Err(e) => {
                warn!("[Single] Could not get post-update OS version for '{}': {:#}", node, e);
                None
            }
        };

        let duration = node_start.elapsed();
        info!(
            "[Single] '{}' complete in {:.0}s (updates={}, reboot={})",
            node,
            duration.as_secs_f64(),
            if update_ok { "ok" } else { "failed" },
            if reboot_ok { "ok" } else { "failed" },
        );

        // Classify errors if any phase failed
        let (error, error_category, remediation) = if !update_ok {
            let failed_hr = last_results
                .iter()
                .find(|u| matches!(u.result_code, UpdateResultCode::Failed))
                .map(|u| u.hresult);
            let msg = format!("Update installation failed on '{}'", node);
            let ctx = error_classifier::ErrorContext {
                phase: "install",
                node,
                hresult: failed_hr,
            };
            let cat = error_classifier::classify(&msg, &ctx);
            let rem = error_classifier::remediation(&cat).to_string();
            (Some(msg), Some(cat), Some(rem))
        } else if !reboot_ok {
            let msg = format!("Node '{}' did not return after reboot", node);
            let cat = ErrorCategory::RebootHang;
            let rem = error_classifier::remediation(&cat).to_string();
            (Some(msg), Some(cat), Some(rem))
        } else {
            (None, None, None)
        };

        // Record final stage
        let all_ok = update_ok && reboot_ok;
        let final_stage = if all_ok { NodeStage::Complete } else { NodeStage::Failed };
        self.set_stages(&mut stages, &nodes_vec, final_stage);

        Ok(NodeUpdateResult {
            node_name: node.to_string(),
            drain_succeeded: true,   // skipped — no drain needed
            update_succeeded: update_ok,
            reboot_succeeded: reboot_ok,
            resume_succeeded: true,   // skipped — node auto-resumes
            updates: last_results,
            error,
            duration_secs: duration.as_secs_f64(),
            attempts,
            os_version_before: version_before,
            os_version_after: version_after,
            error_category,
            remediation,
            phases: node_phases,
            stage_history: stages.remove(node).unwrap_or_default(),
        })
    }

    /// Generate the final report, print summary, and optionally write JSON.
    fn build_report(
        &self,
        start_time: DateTime<Utc>,
        start_instant: Instant,
        total_nodes: usize,
        all_results: Arc<Mutex<Vec<NodeUpdateResult>>>,
    ) -> Result<CauRunReport> {
        let end_time = Utc::now();
        let duration = start_instant.elapsed();
        let results = all_results.lock().unwrap().clone();

        let succeeded = results
            .iter()
            .filter(|r| r.update_succeeded && r.resume_succeeded)
            .count();
        let failed = results
            .iter()
            .filter(|r| !r.update_succeeded || !r.resume_succeeded)
            .count();
        let skipped = total_nodes - results.len();

        self.events.emit(EventLevel::Info, "run.completed", None,
            &format!("CAU run completed: {} succeeded, {} failed, {} skipped", succeeded, failed, skipped),
            json!({
                "duration_secs": duration.as_secs_f64(),
                "succeeded": succeeded,
                "failed": failed,
                "skipped": skipped,
            }));

        let separator = "=".repeat(65);
        info!("");
        info!("{}", separator);
        info!("  CAU Run Complete — {}", self.cli.cluster);
        info!("  Duration: {:.1} minutes", duration.as_secs_f64() / 60.0);
        info!(
            "  {} succeeded, {} failed, {} skipped (of {} total)",
            succeeded, failed, skipped, total_nodes
        );
        info!("{}", separator);

        for r in &results {
            let status = if r.update_succeeded && r.resume_succeeded {
                "OK"
            } else {
                "FAILED"
            };
            let summary = if r.updates.is_empty() {
                "no updates".to_string()
            } else {
                let ok = r.updates.iter().filter(|u| u.result_code.is_success()).count();
                let bad = r
                    .updates
                    .iter()
                    .filter(|u| matches!(u.result_code, UpdateResultCode::Failed))
                    .count();
                format!("{} installed, {} failed", ok, bad)
            };
            let retry = if r.attempts > 1 {
                format!(" ({}x)", r.attempts)
            } else {
                String::new()
            };
            info!("  {:<20} {:<8} [{}]{}", r.node_name, status, summary, retry);
        }

        // Phase timing summary
        let mut phase_stats: HashMap<String, Vec<f64>> = HashMap::new();
        for r in &results {
            for p in &r.phases {
                phase_stats.entry(p.phase.clone()).or_default().push(p.duration_secs);
            }
        }
        if !phase_stats.is_empty() {
            info!("");
            info!("  Phase timing (across all nodes):");
            for phase_name in &["drain", "install", "reboot", "resume"] {
                if let Some(durations) = phase_stats.get(*phase_name) {
                    let count = durations.len();
                    let avg = durations.iter().sum::<f64>() / count as f64;
                    let min = durations.iter().cloned().fold(f64::INFINITY, f64::min);
                    let max = durations.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                    info!(
                        "    {:<12} avg {:>7.1}s  min {:>7.1}s  max {:>7.1}s  ({} nodes)",
                        phase_name, avg, min, max, count
                    );
                }
            }
        }

        let report = CauRunReport {
            cluster_name: self.cli.cluster.clone(),
            start_time: start_time.to_rfc3339(),
            end_time: end_time.to_rfc3339(),
            duration_secs: duration.as_secs_f64(),
            total_nodes,
            succeeded_nodes: succeeded,
            failed_nodes: failed,
            skipped_nodes: skipped,
            node_results: results,
        };

        if let Some(ref path) = self.cli.report {
            let json = serde_json::to_string_pretty(&report)?;
            std::fs::write(path, &json)
                .with_context(|| format!("Writing report to '{}'", path))?;
            info!("[Report] JSON written to: {}", path);
        }

        Ok(report)
    }
}

/// Execute a script hook on a remote node via the agent.
/// Passes the node name, phase, and cluster as arguments to the script.
/// Returns an error if the script exits non-zero or times out.
fn run_hook(
    remote: &RemoteNodeOps,
    node: &str,
    script_path: &str,
    phase: &str,
    cluster: &str,
) -> Result<()> {
    let args = vec![
        node.to_string(),
        phase.to_string(),
        cluster.to_string(),
    ];
    let result = remote.run_script(node, script_path, &args, 300)?;

    if result.timed_out {
        bail!(
            "Script '{}' timed out on '{}' (phase: {})",
            script_path, node, phase
        );
    }

    if result.exit_code != 0 {
        if !result.stdout.is_empty() {
            info!("[Hook] '{}' stdout: {}", node, result.stdout.trim());
        }
        if !result.stderr.is_empty() {
            warn!("[Hook] '{}' stderr: {}", node, result.stderr.trim());
        }
        bail!(
            "Script '{}' exited with code {} on '{}' (phase: {})",
            script_path, result.exit_code, node, phase
        );
    }

    if !result.stdout.is_empty() {
        info!(
            "[Hook] '{}' {} script output: {}",
            node, phase, result.stdout.trim()
        );
    }
    Ok(())
}

/// Convenience wrapper: classify an error message with phase/node context.
fn classify_error(msg: &str, phase: &str, node: &str) -> ErrorCategory {
    let ctx = error_classifier::ErrorContext {
        phase,
        node,
        hresult: None,
    };
    error_classifier::classify(msg, &ctx)
}

/// Pre-flight reachability check: ping all nodes via the agent.
/// Returns a list of unreachable node names.
fn preflight_reachability_check(nodes: &[String], rpc: &BlockingRpcClient) -> Vec<String> {
    let results: Vec<(String, bool)> = parallel_map(nodes, {
        let rpc = rpc.clone();
        move |node| {
            let remote = RemoteNodeOps::new(rpc.clone());
            let reachable = remote.is_node_reachable(&node);
            if reachable {
                info!("[Pre-flight] '{}' — agent reachable", node);
            } else {
                error!("[Pre-flight] '{}' — agent NOT reachable", node);
            }
            (node, reachable)
        }
    });

    results
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(node, _)| node)
        .collect()
}

/// Check each node for VHDX boot and suspend Bitlocker if detected.
/// Non-blocking: errors are logged but do not abort the run.
fn suspend_bitlocker_for_vhdx_nodes(nodes: &[String], rpc: &BlockingRpcClient) {
    let results: Vec<(String, bool)> = parallel_map(nodes, {
        let rpc = rpc.clone();
        move |node| {
            let remote = RemoteNodeOps::new(rpc.clone());

            // Step 1: Detect VHDX boot.
            let is_vhdx = match remote.detect_vhdx_boot(&node) {
                Ok(result) => {
                    if result.is_vhdx_boot {
                        info!(
                            "[Bitlocker] '{}' boots from VHDX ({})",
                            node, result.boot_disk_info
                        );
                    }
                    result.is_vhdx_boot
                }
                Err(e) => {
                    // Detection failed — skip Bitlocker suspend (assume physical disk).
                    warn!(
                        "[Bitlocker] Could not detect boot type for '{}' (skipping): {:#}",
                        node, e
                    );
                    false
                }
            };

            if !is_vhdx {
                return (node, true);
            }

            // Step 2: Suspend Bitlocker for 1 reboot cycle.
            match remote.suspend_bitlocker(&node, "C:", 1) {
                Ok(result) => {
                    if result.suspended {
                        info!("[Bitlocker] '{}': {}", node, result.message);
                    } else {
                        warn!("[Bitlocker] '{}': {}", node, result.message);
                    }
                    (node, result.suspended)
                }
                Err(e) => {
                    warn!(
                        "[Bitlocker] Failed to suspend Bitlocker on '{}' (proceeding): {:#}",
                        node, e
                    );
                    (node, false)
                }
            }
        }
    });

    for (node, ok) in &results {
        if !ok {
            warn!(
                "[Bitlocker] '{}' Bitlocker suspend may not have succeeded — \
                 reboot may fail if Bitlocker is active on VHDX boot",
                node
            );
        }
    }
}
