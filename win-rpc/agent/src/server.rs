use crate::acl::AclEngine;
use crate::dispatcher::RpcDispatcher;
use std::sync::Arc;
use win_rpc_proto::node_health_server::NodeHealthServer;
use win_rpc_proto::node_rpc_server::NodeRpcServer;
use win_rpc_shared::config::AgentConfig;
use win_rpc_shared::FunctionRegistry;

/// Start the gRPC server and serve until shutdown.
pub async fn run_server(
    config: AgentConfig,
    registry: FunctionRegistry,
) -> Result<(), Box<dyn std::error::Error>> {
    let addr = config.socket_addr();
    let acl = AclEngine::new(&config.acl);
    let dispatcher = Arc::new(RpcDispatcher::new(registry, acl));

    tracing::info!(%addr, "Starting win-rpc agent");

    tonic::transport::Server::builder()
        .add_service(NodeRpcServer::from_arc(dispatcher.clone()))
        .add_service(NodeHealthServer::from_arc(dispatcher))
        .serve_with_shutdown(addr, async {
            tokio::signal::ctrl_c()
                .await
                .expect("failed to listen for ctrl-c");
            tracing::info!("Received shutdown signal");
        })
        .await?;

    Ok(())
}
