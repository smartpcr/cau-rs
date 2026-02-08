use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::{FunctionRegistry, RpcError};

/// Built-in handler that responds with `{"pong": true}`.
pub struct PingHandler;

#[async_trait]
impl RpcHandler for PingHandler {
    async fn call(&self, _ctx: CallContext, _args: RawArgs) -> Result<RawResult, RpcError> {
        Ok(RawResult::from_json(r#"{"pong":true}"#.to_string()))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.ping".into(),
            description: "Returns {\"pong\": true} for liveness checks".into(),
            streaming: false,
        }
    }
}

/// Built-in handler that echoes back whatever JSON it receives.
pub struct EchoHandler;

#[async_trait]
impl RpcHandler for EchoHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        Ok(RawResult::from_json(json.to_string()))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.echo".into(),
            description: "Echoes back the JSON input".into(),
            streaming: false,
        }
    }
}

/// Register built-in system handlers in the given registry.
pub async fn register_builtins(registry: &FunctionRegistry) {
    registry.register("system.ping", PingHandler).await;
    registry.register("system.echo", EchoHandler).await;
}
