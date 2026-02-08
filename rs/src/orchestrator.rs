use crate::cli::Cli;
use crate::cluster::ClusterOps;
use crate::error::CauError;
use crate::remote::RemoteNodeOps;
use crate::rpc::BlockingRpcClient;
use crate::storage::StorageHealth;
use crate::types::{CauRunReport, NodeUpdateResult, UpdateInstallResult, UpdateResultCode};
use crate::util::parallel_map;
use crate::wua::WuaUpdater;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use log::{error, info, warn};
use std::collections::HashMap;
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

        let all_results: Arc<Mutex<Vec<NodeUpdateResult>>> = Arc::new(Mutex::new(Vec::new()));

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

            let canary_nodes: Vec<String> = all_nodes.drain(..canary_count).collect();
            let canary_results = self.update_batch(&canary_nodes)?;

            let canary_failed = canary_results
                .iter()
                .any(|r| !r.update_succeeded || !r.resume_succeeded);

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
        let batches: Vec<Vec<String>> = all_nodes
            .chunks(safe_batch)
            .map(|c| c.to_vec())
            .collect();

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
            info!(
                "\n--- Batch {}/{}: [{}] ---",
                i + 1,
                batches.len(),
                batch.join(", ")
            );

            // Pre-batch storage gate
            if !self.cli.no_storage_check
                && !storage.wait_for_healthy(Duration::from_secs(1800), Duration::from_secs(30))?
            {
                error!("[ABORT] Storage unhealthy before batch {} — stopping", i + 1);
                break;
            }

            let batch_results = self.update_batch(batch)?;
            let batch_failed = batch_results
                .iter()
                .any(|r| !r.update_succeeded || !r.resume_succeeded);

            all_results.lock().unwrap().extend(batch_results);

            if batch_failed {
                warn!(
                    "[WARN] Batch {}/{} had failures — continuing with next batch",
                    i + 1,
                    batches.len()
                );
            }
        }

        self.build_report(start_time, start_instant, total_nodes, all_results)
    }

    /// Update a single batch of nodes in parallel.
    /// Phases: drain -> S2D settle -> install (with retry) -> reboot -> stabilize -> resume
    fn update_batch(&self, nodes: &[String]) -> Result<Vec<NodeUpdateResult>> {
        let drain_timeout = Duration::from_secs(self.cli.drain_timeout * 60);
        let reboot_timeout = Duration::from_secs(self.cli.reboot_timeout * 60);
        let stabilization = Duration::from_secs(self.cli.stabilization);
        let failback = !self.cli.no_failback;
        let query = self.cli.wua_query.clone();
        let cluster_name = self.cli.cluster.clone();
        let check_storage = !self.cli.no_storage_check;
        let max_retries = self.cli.max_retries;
        let rpc = self.rpc.clone();

        // ==== Phase 1: Parallel drain ====
        info!("[Batch] Phase 1: Draining {} node(s)...", nodes.len());
        let drain_results: Vec<(String, Result<()>)> =
            parallel_map(nodes, {
                let cn = cluster_name.clone();
                move |node| {
                    let ops = ClusterOps::new(&cn);
                    let result = ops.drain_node(&node, drain_timeout);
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
            let _ = storage.wait_for_healthy(Duration::from_secs(900), Duration::from_secs(15));
        }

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
                }
            })
            .collect())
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
