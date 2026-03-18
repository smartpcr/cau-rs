use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "cluster-aware-updater",
    version = "0.3.0",
    about = "Rust CAU Orchestrator with parallel batching, canary support, and gRPC agent remoting"
)]
pub struct Cli {
    /// Cluster name (NetBIOS, FQDN, or IP)
    pub cluster: String,

    /// Nodes to update in parallel per batch
    #[arg(long, default_value = "4")]
    pub batch_size: usize,

    /// Number of canary nodes (updated and baked first)
    #[arg(long, default_value = "2")]
    pub canary: usize,

    /// Canary bake (monitoring) time in minutes
    #[arg(long, default_value = "120")]
    pub bake_time: u64,

    /// Skip canary phase entirely
    #[arg(long)]
    pub no_canary: bool,

    /// Skip S2D storage health checks
    #[arg(long)]
    pub no_storage_check: bool,

    /// Max seconds to wait for S2D storage to become healthy (pre-batch and post-drain)
    #[arg(long, default_value = "3600")]
    pub storage_wait_timeout: u64,

    /// Don't failback cluster roles after resume
    #[arg(long)]
    pub no_failback: bool,

    /// Drain timeout per node in minutes
    #[arg(long, default_value = "15")]
    pub drain_timeout: u64,

    /// Reboot timeout per node in minutes
    #[arg(long, default_value = "30")]
    pub reboot_timeout: u64,

    /// Post-reboot stabilization wait in seconds
    #[arg(long, default_value = "300")]
    pub stabilization: u64,

    /// Extra quorum safety margin beyond minimum
    #[arg(long, default_value = "5")]
    pub quorum_margin: usize,

    /// Max retries per node on transient WUA failure
    #[arg(long, default_value = "3")]
    pub max_retries: u32,

    /// WUA search query filter
    #[arg(long, default_value = "IsInstalled=0 AND Type='Software'")]
    pub wua_query: String,

    /// Preferred node update order (comma-separated names)
    #[arg(long, value_delimiter = ',')]
    pub node_order: Option<Vec<String>>,

    /// Write JSON report to this file path
    #[arg(long)]
    pub report: Option<String>,

    /// Port of the win-rpc agent on each node
    #[arg(long, default_value = "50051")]
    pub rpc_port: u16,

    /// Skip S2D maintenance mode validation before drain
    #[arg(long)]
    pub skip_maintenance_check: bool,

    /// Allow Stage 4 drain escalation (stop clussvc) as last resort
    #[arg(long)]
    pub force_drain: bool,

    /// Skip pre-flight update applicability check
    #[arg(long)]
    pub skip_applicability_check: bool,

    /// Expected OS build number after update (e.g. "20348"). Mismatch is logged as error.
    #[arg(long)]
    pub target_version: Option<String>,

    /// Force-remove an existing CAU run lock (use if a previous run crashed)
    #[arg(long)]
    pub force_unlock: bool,

    /// Directory for run state checkpoint files (default: current directory)
    #[arg(long, default_value = ".")]
    pub state_dir: String,

    /// Resume a previous interrupted run from its last checkpoint
    #[arg(long)]
    pub resume: bool,

    /// Re-run only the failed nodes from the previous run
    #[arg(long)]
    pub retry_failed: bool,

    /// Signal a running orchestrator to pause after the current batch completes
    #[arg(long)]
    pub pause: bool,

    /// Auto-pause if current time exceeds this maintenance window end (HH:MM, 24h local time)
    #[arg(long)]
    pub maintenance_window_end: Option<String>,

    /// Script to run on each node before installing updates (via agent RPC)
    #[arg(long)]
    pub pre_update_script: Option<String>,

    /// Script to run on each node after installing updates (via agent RPC)
    #[arg(long)]
    pub post_update_script: Option<String>,

    /// Script to run on each node before rebooting (via agent RPC)
    #[arg(long)]
    pub pre_reboot_script: Option<String>,

    /// Path to ISO for rolling OS upgrade (on CSV or UNC share accessible by all nodes).
    /// When set, uses in-place OS upgrade instead of WUA patching.
    #[arg(long)]
    pub upgrade_iso: Option<String>,

    /// Per-node timeout in minutes for OS upgrade via setup.exe (default: 120 = 2 hours)
    #[arg(long, default_value = "120")]
    pub upgrade_timeout: u64,

    /// Skip pre-flight agent reachability check (ping all nodes before starting)
    #[arg(long)]
    pub skip_reachability_check: bool,

    /// Write structured JSON-line events to this file path
    #[arg(long)]
    pub event_log: Option<String>,

    /// Expose progress API on localhost at this port (0 = disabled)
    #[arg(long, default_value = "0")]
    pub progress_port: u16,

    /// Recover from a stuck/crashed CAU run: resume paused nodes, clear lock, archive state.
    #[arg(long)]
    pub force_recovery: bool,

    /// Disable Windows Event Log (ETW) event emission
    #[arg(long)]
    pub no_etw: bool,

    /// Auto-configure firewall rules on all nodes during pre-flight (opens RPC agent port)
    #[arg(long)]
    pub configure_firewall: bool,

    /// Create a CAU cluster resource for high-availability coordination
    #[arg(long)]
    pub create_cau_role: bool,

    /// Remove an existing CAU cluster resource
    #[arg(long)]
    pub remove_cau_role: bool,
}
