use crate::error::RpcError;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use win_rpc_proto::TypedValue;

/// Raw arguments passed to an RPC handler (a list of TypedValue).
#[derive(Debug, Clone)]
pub struct RawArgs {
    pub values: Vec<TypedValue>,
}

impl RawArgs {
    pub fn new(values: Vec<TypedValue>) -> Self {
        Self { values }
    }

    /// Extract the first argument as a JSON string for deserialization.
    pub fn first_json(&self) -> Result<&str, RpcError> {
        self.values
            .first()
            .and_then(|v| match &v.value {
                Some(win_rpc_proto::typed_value::Value::JsonValue(s)) => Some(s.as_str()),
                _ => None,
            })
            .ok_or_else(|| RpcError::InvalidArgs("expected JSON argument at position 0".into()))
    }
}

/// Raw result returned from an RPC handler.
#[derive(Debug, Clone)]
pub struct RawResult {
    pub value: TypedValue,
}

impl RawResult {
    pub fn from_json(json: String) -> Self {
        Self {
            value: TypedValue {
                value: Some(win_rpc_proto::typed_value::Value::JsonValue(json)),
            },
        }
    }

    pub fn from_string(s: String) -> Self {
        Self {
            value: TypedValue {
                value: Some(win_rpc_proto::typed_value::Value::StringValue(s)),
            },
        }
    }
}

/// Context passed to every RPC handler invocation.
#[derive(Debug, Clone)]
pub struct CallContext {
    pub request_id: String,
    pub function_name: String,
    pub caller_principal: String,
    pub caller_ip: String,
    pub timeout_ms: u32,
}

/// Metadata about a registered function.
#[derive(Debug, Clone)]
pub struct FunctionInfo {
    pub name: String,
    pub description: String,
    pub streaming: bool,
}

/// Trait implemented by all RPC handlers (both manual and macro-generated).
#[async_trait]
pub trait RpcHandler: Send + Sync + 'static {
    /// Execute the handler with the given context and arguments.
    async fn call(&self, ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError>;

    /// Return metadata about this handler.
    fn info(&self) -> FunctionInfo;
}

/// A thread-safe registry of named RPC handlers.
#[derive(Clone)]
pub struct FunctionRegistry {
    handlers: Arc<RwLock<HashMap<String, Arc<dyn RpcHandler>>>>,
}

impl FunctionRegistry {
    pub fn new() -> Self {
        Self {
            handlers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Register a handler under the given function name.
    pub async fn register<H: RpcHandler>(&self, name: impl Into<String>, handler: H) {
        let name = name.into();
        tracing::info!(function = %name, "Registering RPC handler");
        self.handlers
            .write()
            .await
            .insert(name, Arc::new(handler));
    }

    /// Look up a handler by name.
    pub async fn get(&self, name: &str) -> Option<Arc<dyn RpcHandler>> {
        self.handlers.read().await.get(name).cloned()
    }

    /// List all registered functions.
    pub async fn list(&self) -> Vec<FunctionInfo> {
        self.handlers
            .read()
            .await
            .values()
            .map(|h| h.info())
            .collect()
    }

    /// List functions matching an optional glob pattern.
    pub async fn list_matching(&self, pattern: &str) -> Vec<FunctionInfo> {
        if pattern.is_empty() {
            return self.list().await;
        }
        self.handlers
            .read()
            .await
            .values()
            .filter(|h| glob_match::glob_match(pattern, &h.info().name))
            .map(|h| h.info())
            .collect()
    }

    /// Return the number of registered handlers.
    pub async fn len(&self) -> usize {
        self.handlers.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.handlers.read().await.is_empty()
    }
}

impl Default for FunctionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoHandler;

    #[async_trait]
    impl RpcHandler for EchoHandler {
        async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
            let input = args.first_json()?;
            Ok(RawResult::from_json(input.to_string()))
        }

        fn info(&self) -> FunctionInfo {
            FunctionInfo {
                name: "system.echo".into(),
                description: "Echoes the input back".into(),
                streaming: false,
            }
        }
    }

    #[tokio::test]
    async fn register_and_call() {
        let registry = FunctionRegistry::new();
        registry.register("system.echo", EchoHandler).await;

        let handler = registry.get("system.echo").await.unwrap();
        let ctx = CallContext {
            request_id: "test-1".into(),
            function_name: "system.echo".into(),
            caller_principal: "test".into(),
            caller_ip: "127.0.0.1".into(),
            timeout_ms: 0,
        };
        let args = RawArgs::new(vec![TypedValue {
            value: Some(win_rpc_proto::typed_value::Value::JsonValue(
                r#""hello""#.into(),
            )),
        }]);

        let result = handler.call(ctx, args).await.unwrap();
        match &result.value.value {
            Some(win_rpc_proto::typed_value::Value::JsonValue(s)) => {
                assert_eq!(s, r#""hello""#);
            }
            _ => panic!("Expected JSON value"),
        }
    }

    #[tokio::test]
    async fn list_functions() {
        let registry = FunctionRegistry::new();
        registry.register("system.echo", EchoHandler).await;

        let fns = registry.list().await;
        assert_eq!(fns.len(), 1);
        assert_eq!(fns[0].name, "system.echo");
    }

    #[tokio::test]
    async fn not_found_returns_none() {
        let registry = FunctionRegistry::new();
        assert!(registry.get("nonexistent").await.is_none());
    }
}
