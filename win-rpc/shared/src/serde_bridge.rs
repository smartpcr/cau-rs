use crate::error::RpcError;
use crate::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use async_trait::async_trait;
use serde::{de::DeserializeOwned, Serialize};
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

/// A convenience wrapper that bridges typed `async fn(CallContext, A) -> Result<R, RpcError>`
/// functions to the dynamic `RpcHandler` trait.
///
/// `A` is deserialized from the first JSON argument, and `R` is serialized back to JSON.
pub struct TypedHandler<A, R, F>
where
    A: DeserializeOwned + Send + Sync + 'static,
    R: Serialize + Send + Sync + 'static,
    F: Fn(CallContext, A) -> Pin<Box<dyn Future<Output = Result<R, RpcError>> + Send>>
        + Send
        + Sync
        + 'static,
{
    func: F,
    name: String,
    description: String,
    _phantom: PhantomData<(A, R)>,
}

impl<A, R, F> TypedHandler<A, R, F>
where
    A: DeserializeOwned + Send + Sync + 'static,
    R: Serialize + Send + Sync + 'static,
    F: Fn(CallContext, A) -> Pin<Box<dyn Future<Output = Result<R, RpcError>> + Send>>
        + Send
        + Sync
        + 'static,
{
    pub fn new(name: impl Into<String>, description: impl Into<String>, func: F) -> Self {
        Self {
            func,
            name: name.into(),
            description: description.into(),
            _phantom: PhantomData,
        }
    }
}

#[async_trait]
impl<A, R, F> RpcHandler for TypedHandler<A, R, F>
where
    A: DeserializeOwned + Send + Sync + 'static,
    R: Serialize + Send + Sync + 'static,
    F: Fn(CallContext, A) -> Pin<Box<dyn Future<Output = Result<R, RpcError>> + Send>>
        + Send
        + Sync
        + 'static,
{
    async fn call(&self, ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json_str = args.first_json()?;
        let typed_args: A = serde_json::from_str(json_str)?;
        let result = (self.func)(ctx, typed_args).await?;
        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: self.name.clone(),
            description: self.description.clone(),
            streaming: false,
        }
    }
}

/// Helper to create a TypedHandler from an async function.
///
/// # Example
/// ```ignore
/// use win_rpc_shared::serde_bridge::typed_handler;
///
/// async fn my_handler(ctx: CallContext, args: MyArgs) -> Result<MyResult, RpcError> {
///     // ...
/// }
///
/// let handler = typed_handler("my.func", "Does something", |ctx, args: MyArgs| {
///     Box::pin(my_handler(ctx, args))
/// });
/// ```
pub fn typed_handler<A, R, F>(
    name: impl Into<String>,
    description: impl Into<String>,
    func: F,
) -> TypedHandler<A, R, F>
where
    A: DeserializeOwned + Send + Sync + 'static,
    R: Serialize + Send + Sync + 'static,
    F: Fn(CallContext, A) -> Pin<Box<dyn Future<Output = Result<R, RpcError>> + Send>>
        + Send
        + Sync
        + 'static,
{
    TypedHandler::new(name, description, func)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use win_rpc_proto::TypedValue;

    #[derive(Deserialize)]
    struct AddArgs {
        a: i32,
        b: i32,
    }

    #[derive(Serialize, Deserialize)]
    struct AddResult {
        sum: i32,
    }

    #[tokio::test]
    async fn typed_handler_roundtrip() {
        let handler = typed_handler("math.add", "Adds two numbers", |_ctx, args: AddArgs| {
            Box::pin(async move { Ok(AddResult { sum: args.a + args.b }) })
        });

        let ctx = CallContext {
            request_id: "t1".into(),
            function_name: "math.add".into(),
            caller_principal: "test".into(),
            caller_ip: "127.0.0.1".into(),
            timeout_ms: 0,
        };

        let args = RawArgs::new(vec![TypedValue {
            value: Some(win_rpc_proto::typed_value::Value::JsonValue(
                r#"{"a": 3, "b": 4}"#.into(),
            )),
        }]);

        let result = handler.call(ctx, args).await.unwrap();
        match &result.value.value {
            Some(win_rpc_proto::typed_value::Value::JsonValue(s)) => {
                let parsed: AddResult = serde_json::from_str(s).unwrap();
                assert_eq!(parsed.sum, 7);
            }
            _ => panic!("Expected JSON value"),
        }
    }

    #[tokio::test]
    async fn typed_handler_bad_args() {
        let handler = typed_handler("math.add", "Adds two numbers", |_ctx, args: AddArgs| {
            Box::pin(async move { Ok(AddResult { sum: args.a + args.b }) })
        });

        let ctx = CallContext {
            request_id: "t2".into(),
            function_name: "math.add".into(),
            caller_principal: "test".into(),
            caller_ip: "127.0.0.1".into(),
            timeout_ms: 0,
        };

        let args = RawArgs::new(vec![TypedValue {
            value: Some(win_rpc_proto::typed_value::Value::JsonValue(
                r#"{"x": 1}"#.into(),
            )),
        }]);

        let err = handler.call(ctx, args).await.unwrap_err();
        assert!(matches!(err, RpcError::Serialization(_)));
    }
}
