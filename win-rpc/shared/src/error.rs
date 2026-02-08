use thiserror::Error;
use tonic::{Code, Status};
use win_rpc_proto::RpcErrorDetail;

#[derive(Error, Debug, Clone)]
pub enum RpcError {
    #[error("Function not found: {0}")]
    NotFound(String),

    #[error("Invalid arguments: {0}")]
    InvalidArgs(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Call timed out: {0}")]
    Timeout(String),

    #[error("Unauthorized: {0}")]
    Unauthorized(String),

    #[error("Serialization error: {0}")]
    Serialization(String),
}

impl RpcError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::InvalidArgs(_) => "invalid_args",
            Self::Internal(_) => "internal",
            Self::Timeout(_) => "timeout",
            Self::Unauthorized(_) => "unauthorized",
            Self::Serialization(_) => "serialization",
        }
    }

    pub fn code(&self) -> i32 {
        match self {
            Self::NotFound(_) => 1,
            Self::InvalidArgs(_) => 2,
            Self::Internal(_) => 3,
            Self::Timeout(_) => 4,
            Self::Unauthorized(_) => 5,
            Self::Serialization(_) => 6,
        }
    }

    pub fn to_error_detail(&self) -> RpcErrorDetail {
        RpcErrorDetail {
            code: self.code(),
            message: self.to_string(),
            kind: self.kind().to_string(),
            metadata: Default::default(),
        }
    }
}

impl From<RpcError> for Status {
    fn from(e: RpcError) -> Self {
        let code = match &e {
            RpcError::NotFound(_) => Code::NotFound,
            RpcError::InvalidArgs(_) => Code::InvalidArgument,
            RpcError::Internal(_) => Code::Internal,
            RpcError::Timeout(_) => Code::DeadlineExceeded,
            RpcError::Unauthorized(_) => Code::PermissionDenied,
            RpcError::Serialization(_) => Code::InvalidArgument,
        };
        Status::new(code, e.to_string())
    }
}

impl From<Status> for RpcError {
    fn from(s: Status) -> Self {
        match s.code() {
            Code::NotFound => RpcError::NotFound(s.message().to_string()),
            Code::InvalidArgument => RpcError::InvalidArgs(s.message().to_string()),
            Code::DeadlineExceeded => RpcError::Timeout(s.message().to_string()),
            Code::PermissionDenied | Code::Unauthenticated => {
                RpcError::Unauthorized(s.message().to_string())
            }
            _ => RpcError::Internal(s.message().to_string()),
        }
    }
}

impl From<serde_json::Error> for RpcError {
    fn from(e: serde_json::Error) -> Self {
        RpcError::Serialization(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_to_status_roundtrip() {
        let err = RpcError::NotFound("wua.scan".into());
        let status: Status = err.clone().into();
        assert_eq!(status.code(), Code::NotFound);

        let back: RpcError = status.into();
        assert!(matches!(back, RpcError::NotFound(_)));
    }

    #[test]
    fn error_detail_fields() {
        let err = RpcError::InvalidArgs("missing 'query'".into());
        let detail = err.to_error_detail();
        assert_eq!(detail.kind, "invalid_args");
        assert_eq!(detail.code, 2);
        assert!(detail.message.contains("missing 'query'"));
    }
}
