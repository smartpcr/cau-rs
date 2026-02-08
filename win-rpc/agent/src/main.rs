mod acl;
mod builtin_handlers;
mod dispatcher;
mod handlers;
mod server;
mod service;

use clap::Parser;
use win_rpc_shared::config::AgentConfig;
use win_rpc_shared::FunctionRegistry;

#[derive(Parser, Debug)]
#[command(name = "win-rpc-agent", about = "Win-RPC agent daemon")]
struct Cli {
    /// Path to TOML configuration file.
    #[arg(short, long, default_value = "agent.toml")]
    config: String,

    /// Run in console (foreground) mode instead of as a service.
    #[arg(long)]
    console: bool,

    /// Install as a Windows service.
    #[arg(long)]
    install: bool,

    /// Uninstall the Windows service.
    #[arg(long)]
    uninstall: bool,

    /// Override the listening port from the config file.
    #[arg(short, long)]
    port: Option<u16>,
}

/// Load configuration from a TOML file, falling back to defaults.
pub fn load_config(path: &str, port_override: Option<u16>) -> AgentConfig {
    let mut config = match std::fs::read_to_string(path) {
        Ok(content) => AgentConfig::from_toml(&content).unwrap_or_else(|e| {
            tracing::warn!(path, error = %e, "Failed to parse config, using defaults");
            AgentConfig::default()
        }),
        Err(_) => {
            tracing::info!(path, "Config file not found, using defaults");
            AgentConfig::default()
        }
    };

    if let Some(p) = port_override {
        config.port = p;
    }

    config
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Handle install / uninstall before anything else.
    if cli.install {
        return service::install_service();
    }
    if cli.uninstall {
        return service::uninstall_service();
    }

    if cli.console {
        // Console (foreground) mode.
        tracing_subscriber::fmt::init();

        let config = load_config(&cli.config, cli.port);
        let registry = FunctionRegistry::new();
        builtin_handlers::register_builtins(&registry).await;
        handlers::register_all_handlers(&registry).await;

        server::run_server(config, registry).await?;
    } else {
        // Service mode — delegate to the platform-specific service runner.
        service::run_as_service()?;
    }

    Ok(())
}
