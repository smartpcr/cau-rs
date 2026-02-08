use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tonic::transport::Channel;

/// A pool of lazily-created gRPC channels keyed by target address.
#[derive(Clone)]
pub struct ConnectionPool {
    channels: Arc<RwLock<HashMap<String, Channel>>>,
}

impl ConnectionPool {
    pub fn new() -> Self {
        Self {
            channels: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Get or create a channel for the given `target` address (e.g. "127.0.0.1:50051").
    pub async fn get_channel(&self, target: &str) -> Result<Channel, tonic::Status> {
        // Fast path: read lock.
        {
            let map = self.channels.read().await;
            if let Some(ch) = map.get(target) {
                return Ok(ch.clone());
            }
        }

        // Slow path: write lock and create.
        let mut map = self.channels.write().await;
        // Double-check after acquiring write lock.
        if let Some(ch) = map.get(target) {
            return Ok(ch.clone());
        }

        let endpoint = tonic::transport::Endpoint::from_shared(format!("http://{}", target))
            .map_err(|e| tonic::Status::internal(format!("invalid endpoint: {e}")))?
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(30))
            .keep_alive_timeout(std::time::Duration::from_secs(20))
            .keep_alive_while_idle(true);

        let channel = endpoint
            .connect()
            .await
            .map_err(|e| tonic::Status::unavailable(format!("connect failed: {e}")))?;

        map.insert(target.to_string(), channel.clone());
        Ok(channel)
    }
}

impl Default for ConnectionPool {
    fn default() -> Self {
        Self::new()
    }
}
