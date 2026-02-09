use crate::cli::Cli;
use crate::cluster::ClusterOps;
use crate::cluster_state::{self, ClusterSnapshot};
use crate::error::CauError;
use crate::lock::RunLock;
use crate::remote::RemoteNodeOps;
use crate::rpc::BlockingRpcClient;
use crate::state::{self, is_past_maintenance_window, NodeStatus, RunPhase, RunState};
use crate::storage::StorageHealth;
use crate::types::{CauRunReport, NodeUpdateResult, UpdateInstallResult, UpdateResultCode};
use crate::util::parallel_map;
use crate::wua::WuaUpdater;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use log::{error, info, warn};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub struct CauOrchestrator {
    cli: Cli,
    cluster: ClusterOps,
    rpc: BlockingRpcClient,
}

impl CauOrchestrator {
    pub fn new(cli: Cli, rpc: BlockingRpcClient) -> Self {
        let cluster = ClusterOps::new(&cli.cluster);
        Self { cli, cluster, rpc }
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

        // ---- Single-node fast path ----
        if total_nodes == 1 {
            info!("[Plan] Single-node cluster detected — using simplified update path");
            info!("[Plan] Drain/resume will be skipped (no other nodes to host workloads)");
            warn!(
                "[Plan] Quorum will be temporarily lost during reboot — \
                 this is expected for a single-node cluster"
            );

            let node = all_nodes[0].clone();

            // Pre-flight applicability check for single-node path too.
            if !self.cli.skip_applicability_check {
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
            if !storage.is_healthy()? {
                return Err(CauError::StorageUnhealthy.into());
            }
        }

        // ---- Step 4.5: Pre-flight update applicability check ----
        if !self.cli.skip_applicability_check {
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
            run_state.current_batch = i + 1;
            info!(
                "\n--- Batch {}/{}: [{}] ---",
                i + 1,
                batches.len(),
                batch.join(", ")
            );

            // Pre-batch storage gate
            if !self.cli.no_storage_check
                && !storage.wait_for_healthy(Duration::from_secs(self.cli.storage_wait_timeout), Duration::from_secs(30))?
            {
                error!("[ABORT] Storage unhealthy before batch {} — stopping", i + 1);
                break;
            }

            let batch_results = self.update_batch(batch)?;
            let batch_failed = batch_results
                .iter()
                .any(|r| !r.update_succeeded || !r.resume_succeeded);

            // Checkpoint: update run state with batch results
            for r in &batch_results {
                run_state.set_node_result(&r.node_name, r);
            }
            if let Err(e) = run_state.save(&state_path) {
                warn!("[State] Failed to save batch {} checkpoint: {:#}", i + 1, e);
            }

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
                    let _ = RunState::clear_pause_signal(&state_dir, &self.cli.cluster);
                    return self.build_report(start_time, start_instant, total_nodes, all_results);
                }
            }
        }

        // ---- Mark run complete and archive state ----
        run_state.phase = RunPhase::Complete;
        if let Err(e) = run_state.save(&state_path) {
            warn!("[State] Failed to save final state: {:#}", e);
        }
        if let Err(e) = RunState::archive(&state_path) {
            warn!("[State] Failed to archive state file: {:#}", e);
        }

        self.build_report(start_time, start_instant, total_nodes, all_results)
    }

    /// Update a single batch of nodes in parallel.
    /// Phases: maintenance check -> drain -> S2D settle -> install (with retry) -> reboot -> stabilize -> resume
    fn update_batch(&self, nodes: &[String]) -> Result<Vec<NodeUpdateResult>> {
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
        let rpc = self.rpc.clone();

        // ==== Phase 0: Storage maintenance mode validation ====
        if !self.cli.skip_maintenance_check && !self.cli.no_storage_check {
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
                    .map(|n| NodeUpdateResult {
                        node_name: n.clone(),
                        drain_succeeded: false,
                        update_succeeded: false,
                        reboot_succeeded: false,
                        resume_succeeded: false,
                        updates: vec![],
                        error: Some(
                            "Batch aborted: S2D maintenance validation failed".into(),
                        ),
                        duration_secs: 0.0,
                        attempts: 0,
                        os_version_before: None,
                        os_version_after: None,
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
        info!("[Batch] Phase 1: Draining {} node(s)...", nodes.len());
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
                    NodeUpdateResult {
                        node_name: n.clone(),
                        drain_succeeded: drained,
                        update_succeeded: false,
                        reboot_succeeded: false,
                        resume_succeeded: false,
                        updates: vec![],
                        error: Some(if drained {
                            "Batch aborted: another node failed to drain".into()
                        } else {
                            "Drain failed".into()
                        }),
                        duration_secs: 0.0,
                        attempts: 1,
                        os_version_before: None,
                        os_version_after: None,
                    }
                })
                .collect());
        }

        // ==== Phase 1.5: Wait for S2D to settle after drain ====
        if check_storage {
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

        // ==== Phase 2: Install updates with retry ====
        info!(
            "[Batch] Phase 2: Installing updates on {} node(s) (max {} attempts)...",
            nodes.len(),
            max_retries
        );
        let update_results: Vec<(String, Vec<UpdateInstallResult>, u32)> =
            parallel_map(nodes, {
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

        // Index update results for quick lookup
        let update_map: HashMap<&str, (&Vec<UpdateInstallResult>, u32)> = update_results
            .iter()
            .map(|(n, r, a)| (n.as_str(), (r, *a)))
            .collect();

        // ==== Phase 3: Parallel reboot ====
        let any_reboot = update_results
            .iter()
            .any(|(_, updates, _)| updates.iter().any(|u| u.reboot_required));

        let reboot_results: HashMap<String, bool> = if any_reboot {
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

        // ==== Phase 3.5: Post-reboot stabilization ====
        info!(
            "[Batch] Phase 3.5: Stabilization ({:.0}s)...",
            stabilization.as_secs_f64()
        );
        thread::sleep(stabilization);

        // ==== Phase 3.8: Post-update OS version validation ====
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
        info!("[Batch] Phase 4: Resuming {} node(s)...", nodes.len());
        let resume_results: Vec<(String, bool)> = parallel_map(nodes, {
            let cn = cluster_name.clone();
            move |node| {
                let ops = ClusterOps::new(&cn);
                let ok = ops.resume_node(&node, failback).is_ok();
                (node, ok)
            }
        });
        let resume_map: HashMap<&str, bool> = resume_results
            .iter()
            .map(|(n, ok)| (n.as_str(), *ok))
            .collect();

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

                NodeUpdateResult {
                    node_name: node.clone(),
                    drain_succeeded: true,
                    update_succeeded: update_ok,
                    reboot_succeeded: *reboot_results.get(node).unwrap_or(&true),
                    resume_succeeded: *resume_map.get(node.as_str()).unwrap_or(&false),
                    updates,
                    error: None,
                    duration_secs: 0.0,
                    attempts,
                    os_version_before: pre_versions.get(node).cloned(),
                    os_version_after: post_versions.get(node).cloned(),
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

        // ==== Install updates ====
        info!("[Single] Installing updates on '{}' (max {} attempts)...", node, max_retries);
        let wua = WuaUpdater::new(node, &self.cli.wua_query, self.rpc.clone());
        let mut last_results: Vec<UpdateInstallResult> = Vec::new();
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

        let update_ok =
            last_results.is_empty() || last_results.iter().all(|u| u.result_code.is_success());

        // ==== Reboot if needed ====
        let any_reboot = last_results.iter().any(|u| u.reboot_required);
        let reboot_ok = if any_reboot {
            warn!(
                "[Single] Rebooting '{}' — cluster will lose quorum until node returns",
                node
            );
            remote.reboot_and_wait(node, reboot_timeout).unwrap_or(false)
        } else {
            info!("[Single] '{}' — no reboot needed", node);
            true
        };

        // ==== Post-update OS version validation ====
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

        Ok(NodeUpdateResult {
            node_name: node.to_string(),
            drain_succeeded: true,   // skipped — no drain needed
            update_succeeded: update_ok,
            reboot_succeeded: reboot_ok,
            resume_succeeded: true,   // skipped — node auto-resumes
            updates: last_results,
            error: None,
            duration_secs: duration.as_secs_f64(),
            attempts,
            os_version_before: version_before,
            os_version_after: version_after,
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
