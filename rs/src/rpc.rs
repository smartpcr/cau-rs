use anyhow::Result;
use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;
use tokio::runtime::Handle;
use win_rpc_client::RpcClient;

/// Synchronous wrapper around `RpcClient` for use in threaded code.
///
/// The orchestrator uses OS-thread parallelism (`parallel_map`), not async tasks.
/// This wrapper calls `Handle::block_on()` from non-async threads to bridge
/// into the async RPC client.
#[derive(Clone)]
pub struct BlockingRpcClient {
    client: Arc<RpcClient>,
    handle: Handle,
    default_port: u16,
}

impl BlockingRpcClient {
    pub fn new(handle: Handle, port: u16) -> Result<Self> {
        let client = RpcClient::builder()
            .build()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Self {
            client: Arc::new(client),
            handle,
            default_port: port,
        })
    }

    /// Resolve a node name to a `host:port` target string.
    fn target(&self, node: &str) -> String {
        if node.contains(':') {
            node.to_string()
        } else {
            format!("{}:{}", node, self.default_port)
        }
    }

    /// Invoke a remote function, serializing args as JSON and deserializing the result.
    pub fn call<A: Serialize, R: DeserializeOwned>(
        &self,
        node: &str,
        function: &str,
        args: &A,
    ) -> Result<R> {
        let target = self.target(node);
        self.handle
            .block_on(self.client.call(&target, function, args))
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Lightweight liveness check. Returns true if the agent responds.
    pub fn ping(&self, node: &str) -> bool {
        let target = self.target(node);
        self.handle
            .block_on(self.client.ping(&target))
            .is_ok()
    }
}
