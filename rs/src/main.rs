// cluster-aware-updater/src/main.rs
//
// Full CAU (Cluster-Aware Updating) reimplementation in Rust
// Uses windows-rs for ClusAPI direct FFI bindings
// Uses win-rpc gRPC agent for remote operations (WUA, health, reboot)
//
// Supports:
//   - Parallel batch updating (configurable batch size)
//   - Quorum-safe batch calculation
//   - Canary deployments with bake period and health monitoring
//   - S2D storage health gating (via agent RPC)
//   - WUA COM for update scan/download/install (via agent RPC)
//   - Per-KB error visibility (HResult codes)
//   - Remote reboot with online-wait polling (via agent ping)
//   - Configurable retry logic per node
//   - Node ordering support
//   - Structured JSON reporting
//
// Build:  cargo build --release
//         (must target Windows with Failover Clustering feature installed)
//
// Run:    cluster-aware-updater.exe MYCLUSTER --batch-size 4 --canary 2

mod cli;
mod clusapi;
mod cau_role;
mod cluster;
mod cluster_state;
mod error;
mod error_classifier;
mod etw;
mod events;
mod lock;
mod os_upgrade;
mod orchestrator;
mod progress_server;
mod remote;
mod rpc;
mod state;
mod storage;
mod types;
mod util;
mod wua;

use anyhow::Result;
use clap::Parser;
use log::info;
use std::sync::{Arc, Mutex};

use cau_role::CauRole;
use cli::Cli;
use events::{BroadcastEventSink, EventBus, JsonFileEventSink};
use lock::RunLock;
use orchestrator::CauOrchestrator;
use progress_server::SharedRunState;
use rpc::BlockingRpcClient;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_secs()
        .init();

    let cli = Cli::parse();

    // Handle --force-unlock before anything else.
    if cli.force_unlock {
        RunLock::force_unlock(&cli.cluster)?;
        return Ok(());
    }

    // Handle --pause: write a pause signal file and exit.
    if cli.pause {
        let state_dir = std::path::Path::new(&cli.state_dir);
        state::RunState::request_pause(state_dir, &cli.cluster)?;
        return Ok(());
    }

    // Handle --force-recovery: resume paused nodes, clear lock, archive state.
    if cli.force_recovery {
        let runtime = tokio::runtime::Runtime::new()?;
        let rpc = BlockingRpcClient::new(runtime.handle().clone(), cli.rpc_port)?;
        let run_id = format!("cau-recovery-{:x}", chrono::Utc::now().timestamp_millis());
        let events = Arc::new(EventBus::new(&run_id));
        let shared_state: SharedRunState = Arc::new(Mutex::new(None));
        let orchestrator = CauOrchestrator::new(cli, rpc, events, shared_state);
        orchestrator.force_recovery()?;
        return Ok(());
    }

    // Handle --create-cau-role / --remove-cau-role
    if cli.create_cau_role {
        let role = CauRole::new(&cli.cluster);
        role.create()?;
        return Ok(());
    }
    if cli.remove_cau_role {
        let role = CauRole::new(&cli.cluster);
        role.remove()?;
        return Ok(());
    }

    info!("cluster-aware-updater v0.3.0");
    info!(
        "  Cluster: {} | Batch: {} | Canary: {} | Bake: {}m | Retries: {} | RPC port: {}",
        cli.cluster,
        cli.batch_size,
        if cli.no_canary { 0 } else { cli.canary },
        cli.bake_time,
        cli.max_retries,
        cli.rpc_port,
    );
    if let Some(ref order) = cli.node_order {
        info!("  Node order: {}", order.join(", "));
    }
    if let Some(ref iso) = cli.upgrade_iso {
        info!(
            "  Rolling OS upgrade mode — ISO: {} | Timeout: {}m",
            iso, cli.upgrade_timeout
        );
    }

    // Create a tokio runtime for the async RPC client.
    // The orchestrator stays synchronous — parallel_map spawns OS threads that
    // call Handle::block_on() to bridge into the async gRPC channel.
    let runtime = tokio::runtime::Runtime::new()?;
    let rpc = BlockingRpcClient::new(runtime.handle().clone(), cli.rpc_port)?;

    // Check CAU role ownership if the role exists.
    let role = CauRole::new(&cli.cluster);
    if !role.is_local()? {
        let owner = role.get_owner()?.unwrap_or_else(|| "unknown".to_string());
        anyhow::bail!(
            "CAU cluster role is owned by '{}', not this node. \
             Either run from '{}' or move the role with Move-ClusterGroup.",
            owner, owner,
        );
    }

    // Set up structured event logging.
    let run_id = format!("cau-{:x}", chrono::Utc::now().timestamp_millis());
    let mut event_bus = EventBus::new(&run_id);
    if let Some(ref path) = cli.event_log {
        let sink = JsonFileEventSink::new(path)
            .map_err(|e| anyhow::anyhow!("Failed to open event log '{}': {}", path, e))?;
        event_bus.add_sink(Box::new(sink));
        info!("[Events] Structured event log: {}", path);
    }

    // Set up Windows Event Log (ETW) sink.
    if !cli.no_etw {
        if let Some(sink) = etw::EtwEventSink::new() {
            event_bus.add_sink(Box::new(sink));
            info!("[Events] Windows Event Log sink enabled");
        }
    }

    // Set up shared run state and progress server.
    let shared_state: SharedRunState = Arc::new(Mutex::new(None));
    let (event_tx, _) = tokio::sync::broadcast::channel::<events::CauEvent>(256);

    if cli.progress_port > 0 {
        event_bus.add_sink(Box::new(BroadcastEventSink::new(event_tx.clone())));
        progress_server::start(
            runtime.handle(),
            cli.progress_port,
            shared_state.clone(),
            event_tx,
            std::path::PathBuf::from(&cli.state_dir),
            cli.cluster.clone(),
        );
    }

    let events = Arc::new(event_bus);

    let orchestrator = CauOrchestrator::new(cli, rpc, events, shared_state.clone());
    let report = orchestrator.run()?;

    std::process::exit(if report.failed_nodes > 0 { 1 } else { 0 });
}
