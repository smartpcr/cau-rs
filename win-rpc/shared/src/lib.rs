pub mod config;
pub mod error;
pub mod registry;
pub mod serde_bridge;

pub use error::RpcError;
pub use registry::{CallContext, FunctionRegistry, RpcHandler};
