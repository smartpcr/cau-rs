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
}
