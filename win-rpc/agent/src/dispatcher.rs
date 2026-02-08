use crate::acl::AclEngine;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tonic::{Request, Response, Status};
use win_rpc_proto::node_health_server::NodeHealth;
use win_rpc_proto::node_rpc_server::NodeRpc;
use win_rpc_proto::{
    FunctionInfo as ProtoFunctionInfo, ListFunctionsRequest, ListFunctionsResponse, NodeStatus,
    PingRequest, PingResponse, RpcRequest, RpcResponse, RpcStreamChunk, StatusRequest,
};
use win_rpc_shared::{FunctionRegistry, RpcError};
use win_rpc_shared::registry::{CallContext, RawArgs};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Core RPC dispatcher implementing both `NodeRpc` and `NodeHealth` gRPC services.
pub struct RpcDispatcher {
    registry: FunctionRegistry,
    acl: AclEngine,
    start_time: Instant,
    calls_served: AtomicU64,
}

impl RpcDispatcher {
    pub fn new(registry: FunctionRegistry, acl: AclEngine) -> Self {
        Self {
            registry,
            acl,
            start_time: Instant::now(),
            calls_served: AtomicU64::new(0),
        }
    }

    fn uptime_secs(&self) -> u64 {
        self.start_time.elapsed().as_secs()
    }

    /// Extract the caller principal from request metadata or the RpcRequest.caller field.
    fn extract_caller(req: &Request<RpcRequest>) -> (String, String) {
        // Try metadata header first.
        let meta_principal = req
            .metadata()
            .get("x-caller-principal")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let meta_ip = req
            .metadata()
            .get("x-caller-ip")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let inner = req.get_ref();
        let principal = meta_principal
            .or_else(|| inner.caller.as_ref().map(|c| c.principal.clone()))
            .unwrap_or_else(|| "anonymous".to_string());
        let ip = meta_ip
            .or_else(|| inner.caller.as_ref().map(|c| c.source_ip.clone()))
            .unwrap_or_else(|| "unknown".to_string());

        (principal, ip)
    }
}

#[tonic::async_trait]
impl NodeRpc for RpcDispatcher {
    async fn call(&self, request: Request<RpcRequest>) -> Result<Response<RpcResponse>, Status> {
        let (principal, ip) = Self::extract_caller(&request);
        let inner = request.into_inner();

        let request_id = if inner.request_id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            inner.request_id.clone()
        };

        // ACL check.
        if !self.acl.is_allowed(&principal, &inner.function_name) {
            let err = RpcError::Unauthorized(format!(
                "principal '{}' is not allowed to call '{}'",
                principal, inner.function_name
            ));
            return Ok(Response::new(RpcResponse {
                request_id,
                success: false,
                result: None,
                error: Some(err.to_error_detail()),
                duration_us: 0,
            }));
        }

        // Look up handler.
        let handler = match self.registry.get(&inner.function_name).await {
            Some(h) => h,
            None => {
                let err = RpcError::NotFound(inner.function_name.clone());
                return Ok(Response::new(RpcResponse {
                    request_id,
                    success: false,
                    result: None,
                    error: Some(err.to_error_detail()),
                    duration_us: 0,
                }));
            }
        };

        let ctx = CallContext {
            request_id: request_id.clone(),
            function_name: inner.function_name.clone(),
            caller_principal: principal,
            caller_ip: ip,
            timeout_ms: inner.timeout_ms,
        };
        let args = RawArgs::new(inner.arguments);

        let start = Instant::now();
        let result = handler.call(ctx, args).await;
        let duration_us = start.elapsed().as_micros() as u64;

        self.calls_served.fetch_add(1, Ordering::Relaxed);

        match result {
            Ok(raw) => Ok(Response::new(RpcResponse {
                request_id,
                success: true,
                result: Some(raw.value),
                error: None,
                duration_us,
            })),
            Err(e) => Ok(Response::new(RpcResponse {
                request_id,
                success: false,
                result: None,
                error: Some(e.to_error_detail()),
                duration_us,
            })),
        }
    }

    type CallStreamStream =
        tokio_stream::wrappers::ReceiverStream<Result<RpcStreamChunk, Status>>;

    async fn call_stream(
        &self,
        _request: Request<RpcRequest>,
    ) -> Result<Response<Self::CallStreamStream>, Status> {
        Err(Status::unimplemented("streaming calls not yet supported"))
    }

    async fn list_functions(
        &self,
        request: Request<ListFunctionsRequest>,
    ) -> Result<Response<ListFunctionsResponse>, Status> {
        let pattern = &request.get_ref().pattern;
        let infos = self.registry.list_matching(pattern).await;
        let functions = infos
            .into_iter()
            .map(|fi| ProtoFunctionInfo {
                name: fi.name,
                description: fi.description,
                streaming: fi.streaming,
            })
            .collect();
        Ok(Response::new(ListFunctionsResponse { functions }))
    }
}

#[tonic::async_trait]
impl NodeHealth for RpcDispatcher {
    async fn ping(
        &self,
        request: Request<PingRequest>,
    ) -> Result<Response<PingResponse>, Status> {
        let nonce = request.into_inner().nonce;
        Ok(Response::new(PingResponse {
            nonce,
            agent_version: VERSION.to_string(),
            uptime_secs: self.uptime_secs(),
        }))
    }

    async fn get_status(
        &self,
        _request: Request<StatusRequest>,
    ) -> Result<Response<NodeStatus>, Status> {
        let hostname = hostname();
        let function_count = self.registry.len().await as u32;
        let functions = self.registry.list().await;
        let registered_functions = functions.into_iter().map(|f| f.name).collect();

        Ok(Response::new(NodeStatus {
            hostname,
            agent_version: VERSION.to_string(),
            uptime_secs: self.uptime_secs(),
            function_count,
            calls_served: self.calls_served.load(Ordering::Relaxed),
            memory_bytes: 0, // TODO: platform-specific memory query
            registered_functions,
        }))
    }
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}
