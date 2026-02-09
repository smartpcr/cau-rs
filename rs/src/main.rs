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
mod cluster;
mod cluster_state;
mod error;
mod error_classifier;
mod events;
mod lock;
mod os_upgrade;
mod orchestrator;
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
use std::sync::Arc;

use cli::Cli;
use events::{EventBus, JsonFileEventSink};
use lock::RunLock;
use orchestrator::CauOrchestrator;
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

    // Set up structured event logging.
    let run_id = format!("cau-{:x}", chrono::Utc::now().timestamp_millis());
    let mut event_bus = EventBus::new(&run_id);
    if let Some(ref path) = cli.event_log {
        let sink = JsonFileEventSink::new(path)
            .map_err(|e| anyhow::anyhow!("Failed to open event log '{}': {}", path, e))?;
        event_bus.add_sink(Box::new(sink));
        info!("[Events] Structured event log: {}", path);
    }
    let events = Arc::new(event_bus);

    let orchestrator = CauOrchestrator::new(cli, rpc, events);
    let report = orchestrator.run()?;

    std::process::exit(if report.failed_nodes > 0 { 1 } else { 0 });
}
