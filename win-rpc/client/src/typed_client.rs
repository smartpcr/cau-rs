use serde::{de::DeserializeOwned, Serialize};
use win_rpc_proto::node_health_client::NodeHealthClient;
use win_rpc_proto::node_rpc_client::NodeRpcClient;
use win_rpc_proto::{
    CallerIdentity, FunctionInfo, ListFunctionsRequest, PingRequest, PingResponse, RpcRequest,
    TypedValue,
};
use win_rpc_shared::RpcError;

use crate::connection::ConnectionPool;
use crate::retry::RetryPolicy;

/// Builder for constructing an `RpcClient`.
pub struct RpcClientBuilder {
    retry_policy: RetryPolicy,
    pool: Option<ConnectionPool>,
}

impl RpcClientBuilder {
    pub fn new() -> Self {
        Self {
            retry_policy: RetryPolicy::default(),
            pool: None,
        }
    }

    /// Set the retry policy for the client.
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    /// Provide an existing connection pool (useful for sharing across clients).
    pub fn with_pool(mut self, pool: ConnectionPool) -> Self {
        self.pool = Some(pool);
        self
    }

    /// Build the `RpcClient`.
    pub fn build(self) -> Result<RpcClient, RpcError> {
        Ok(RpcClient {
            pool: self.pool.unwrap_or_default(),
            retry_policy: self.retry_policy,
        })
    }
}

impl Default for RpcClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// A typed RPC client that serializes/deserializes arguments and results as JSON,
/// with automatic retry and connection pooling.
pub struct RpcClient {
    pool: ConnectionPool,
    retry_policy: RetryPolicy,
}

impl RpcClient {
    /// Start building an `RpcClient`.
    pub fn builder() -> RpcClientBuilder {
        RpcClientBuilder::new()
    }

    /// Invoke a remote function by name, serializing `args` as JSON and
    /// deserializing the response.
    pub async fn call<A: Serialize, R: DeserializeOwned>(
        &self,
        target: &str,
        function: &str,
        args: &A,
    ) -> Result<R, RpcError> {
        let json_args = serde_json::to_string(args)?;
        let request = RpcRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            function_name: function.to_string(),
            arguments: vec![TypedValue {
                value: Some(win_rpc_proto::typed_value::Value::JsonValue(json_args)),
            }],
            caller: Some(CallerIdentity {
                principal: String::new(),
                source_ip: String::new(),
            }),
            timeout_ms: 0,
        };

        let mut last_err: Option<RpcError> = None;

        for attempt in 0..self.retry_policy.max_attempts {
            let channel = self.pool.get_channel(target).await.map_err(RpcError::from)?;
            let mut client = NodeRpcClient::new(channel);

            match client.call(request.clone()).await {
                Ok(resp) => {
                    let inner = resp.into_inner();
                    if !inner.success {
                        let detail = inner.error.unwrap_or_default();
                        return Err(rpc_error_from_detail(&detail));
                    }
                    let result_value = inner.result.unwrap_or_default();
                    return deserialize_typed_value::<R>(&result_value);
                }
                Err(status) => {
                    if RetryPolicy::is_retryable(&status)
                        && attempt + 1 < self.retry_policy.max_attempts
                    {
                        let delay = self.retry_policy.delay_for_attempt(attempt);
                        tracing::warn!(
                            attempt = attempt + 1,
                            max = self.retry_policy.max_attempts,
                            delay_ms = delay.as_millis() as u64,
                            code = ?status.code(),
                            "retrying RPC call to {}.{}",
                            target,
                            function,
                        );
                        tokio::time::sleep(delay).await;
                        last_err = Some(RpcError::from(status));
                    } else {
                        return Err(RpcError::from(status));
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| RpcError::Internal("no attempts made".into())))
    }

    /// Lightweight health-check ping.
    pub async fn ping(&self, target: &str) -> Result<PingResponse, RpcError> {
        let channel = self.pool.get_channel(target).await.map_err(RpcError::from)?;
        let mut client = NodeHealthClient::new(channel);
        let resp = client
            .ping(PingRequest {
                nonce: uuid::Uuid::new_v4().to_string(),
            })
            .await
            .map_err(RpcError::from)?;
        Ok(resp.into_inner())
    }

    /// List functions registered on the remote agent, optionally filtered by glob pattern.
    pub async fn list_functions(
        &self,
        target: &str,
        pattern: &str,
    ) -> Result<Vec<FunctionInfo>, RpcError> {
        let channel = self.pool.get_channel(target).await.map_err(RpcError::from)?;
        let mut client = NodeRpcClient::new(channel);
        let resp = client
            .list_functions(ListFunctionsRequest {
                pattern: pattern.to_string(),
            })
            .await
            .map_err(RpcError::from)?;
        Ok(resp.into_inner().functions)
    }
}

fn rpc_error_from_detail(detail: &win_rpc_proto::RpcErrorDetail) -> RpcError {
    match detail.kind.as_str() {
        "not_found" => RpcError::NotFound(detail.message.clone()),
        "invalid_args" => RpcError::InvalidArgs(detail.message.clone()),
        "timeout" => RpcError::Timeout(detail.message.clone()),
        "unauthorized" => RpcError::Unauthorized(detail.message.clone()),
        "serialization" => RpcError::Serialization(detail.message.clone()),
        _ => RpcError::Internal(detail.message.clone()),
    }
}

fn deserialize_typed_value<R: DeserializeOwned>(value: &TypedValue) -> Result<R, RpcError> {
    match &value.value {
        Some(win_rpc_proto::typed_value::Value::JsonValue(s)) => {
            serde_json::from_str(s).map_err(RpcError::from)
        }
        Some(win_rpc_proto::typed_value::Value::StringValue(s)) => {
            serde_json::from_str(&format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
                .map_err(RpcError::from)
        }
        None => Err(RpcError::Internal("empty response value".into())),
        _ => Err(RpcError::Serialization(
            "unsupported TypedValue variant for JSON deserialization".into(),
        )),
    }
}
