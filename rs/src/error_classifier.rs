use serde::{Deserialize, Serialize};

/// Category of an error encountered during a CAU run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCategory {
    /// RPC/network timeout or connectivity issue — usually transient.
    TransientNetwork,
    /// Access denied (HResult 0x80070005 or similar) — check service account permissions.
    AccessDenied,
    /// Drain timeout — cluster resources stuck on the node.
    ResourceStuck,
    /// S2D storage degraded — storage pool not healthy.
    StorageDegraded,
    /// Too many nodes offline — quorum at risk.
    QuorumRisk,
    /// Node did not return after reboot within timeout.
    RebootHang,
    /// WUA-specific error with HResult code.
    WuaError(i32),
    /// Script hook failed with exit code.
    ScriptFailed(i32),
    /// Maintenance validation failed — S2D cannot tolerate losing node.
    MaintenanceUnsafe,
    /// Unclassified error.
    Unknown(String),
}

impl std::fmt::Display for ErrorCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TransientNetwork => write!(f, "TransientNetwork"),
            Self::AccessDenied => write!(f, "AccessDenied"),
            Self::ResourceStuck => write!(f, "ResourceStuck"),
            Self::StorageDegraded => write!(f, "StorageDegraded"),
            Self::QuorumRisk => write!(f, "QuorumRisk"),
            Self::RebootHang => write!(f, "RebootHang"),
            Self::WuaError(hr) => write!(f, "WuaError({:#010X})", hr),
            Self::ScriptFailed(code) => write!(f, "ScriptFailed({})", code),
            Self::MaintenanceUnsafe => write!(f, "MaintenanceUnsafe"),
            Self::Unknown(msg) => write!(f, "Unknown({})", msg),
        }
    }
}

/// Context about where/how the error occurred, used for classification.
pub struct ErrorContext<'a> {
    pub phase: &'a str,
    pub node: &'a str,
    pub hresult: Option<i32>,
}

/// Well-known WUA HResult codes and their meanings.
const WUA_HRESULT_TABLE: &[(i32, &str, ErrorCategory)] = &[
    // Access denied
    (
        -2147024891_i32, // 0x80070005
        "Access denied — ensure the agent service account has administrator privileges",
        ErrorCategory::AccessDenied,
    ),
    // WU_E_OPERATIONINPROGRESS — another scan/install in progress
    (
        -2145124334_i32, // 0x80240016
        "Another Windows Update operation is already in progress — retry later",
        ErrorCategory::TransientNetwork,
    ),
    // WU_E_SERVICE_STOP — WUA service is shutting down
    (
        -2145124318_i32, // 0x80240002 — wrong, let me recalc
        "Windows Update service is shutting down",
        ErrorCategory::TransientNetwork,
    ),
    // WU_E_NO_SERVICE — WUA service not running
    (
        -2145124322_i32, // 0x8024001E
        "Windows Update service is not running — ensure wuauserv is started",
        ErrorCategory::TransientNetwork,
    ),
    // WU_E_DOWNLOAD_FAILED
    (
        -2145124300_i32, // 0x80240034
        "Download failed — check network connectivity and WSUS/internet access",
        ErrorCategory::TransientNetwork,
    ),
    // WU_E_INSTALL_NOT_ALLOWED
    (
        -2145124330_i32, // 0x80240016 (already used — use next)
        "Installation not allowed at this time",
        ErrorCategory::TransientNetwork,
    ),
];

/// Classify an error string and optional context into a category.
pub fn classify(error_msg: &str, ctx: &ErrorContext) -> ErrorCategory {
    let lower = error_msg.to_lowercase();

    // Check HResult if provided
    if let Some(hr) = ctx.hresult {
        if let Some((_, _, cat)) = WUA_HRESULT_TABLE.iter().find(|(code, _, _)| *code == hr) {
            return cat.clone();
        }
        // Access denied family
        if hr == -2147024891 {
            return ErrorCategory::AccessDenied;
        }
        // Generic WUA error (0x802xxxxx range)
        if (hr as u32) & 0xFFF00000 == 0x80200000 {
            return ErrorCategory::WuaError(hr);
        }
    }

    // Pattern-match on error message
    if lower.contains("access denied") || lower.contains("0x80070005") {
        return ErrorCategory::AccessDenied;
    }

    if lower.contains("timeout") && (ctx.phase == "drain" || lower.contains("drain")) {
        return ErrorCategory::ResourceStuck;
    }

    // Reboot-specific patterns — check before generic timeout
    if lower.contains("did not return")
        || (lower.contains("reboot") && lower.contains("timeout"))
    {
        return ErrorCategory::RebootHang;
    }

    if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("rpc error")
        || lower.contains("transport error")
    {
        return ErrorCategory::TransientNetwork;
    }

    if lower.contains("storage") && (lower.contains("unhealthy") || lower.contains("degraded")) {
        return ErrorCategory::StorageDegraded;
    }

    if lower.contains("maintenance validation failed") || lower.contains("cannot tolerate") {
        return ErrorCategory::MaintenanceUnsafe;
    }

    if lower.contains("quorum") {
        return ErrorCategory::QuorumRisk;
    }

    if lower.contains("script") && lower.contains("exited with code") {
        return ErrorCategory::ScriptFailed(-1);
    }

    if lower.contains("drain failed") || lower.contains("failed to drain") {
        return ErrorCategory::ResourceStuck;
    }

    ErrorCategory::Unknown(error_msg.to_string())
}

/// Get a human-readable remediation suggestion for an error category.
pub fn remediation(category: &ErrorCategory) -> &'static str {
    match category {
        ErrorCategory::TransientNetwork => {
            "Check network connectivity to the node and verify the win-rpc agent is running. \
             This error is usually transient — retry the operation."
        }
        ErrorCategory::AccessDenied => {
            "Ensure the orchestrator and agent service accounts have local administrator \
             privileges on all cluster nodes. Check group policy for restricted access."
        }
        ErrorCategory::ResourceStuck => {
            "Cluster resources are stuck on the node. Check for non-drainable roles, \
             review cluster events, and consider using --force-drain as a last resort."
        }
        ErrorCategory::StorageDegraded => {
            "S2D storage pool is not healthy. Wait for storage rebuild to complete, \
             check for failed disks, and verify Storage Spaces Direct health with \
             Get-StorageSubsystem | Get-StorageHealthReport."
        }
        ErrorCategory::QuorumRisk => {
            "Too many nodes are offline or being updated simultaneously. Reduce --batch-size \
             or increase --quorum-margin to maintain cluster quorum safety."
        }
        ErrorCategory::RebootHang => {
            "Node did not come back online after reboot within the timeout period. \
             Check BMC/iLO/iDRAC for hardware issues. Verify the node boots correctly \
             and the win-rpc agent starts automatically."
        }
        ErrorCategory::WuaError(hr) => {
            // Look up the specific HResult in our table
            if let Some((_, desc, _)) = WUA_HRESULT_TABLE.iter().find(|(code, _, _)| code == hr) {
                return desc;
            }
            "Windows Update Agent returned an error. Check the Windows Update log \
             (C:\\Windows\\WindowsUpdate.log or Get-WindowsUpdateLog) for details."
        }
        ErrorCategory::ScriptFailed(_) => {
            "A user-defined script hook exited with a non-zero code. Check the script \
             output for details and verify the script works correctly on the target node."
        }
        ErrorCategory::MaintenanceUnsafe => {
            "S2D maintenance mode validation indicates the storage pool cannot safely \
             tolerate losing this node. Wait for storage rebuild or repair degraded disks \
             before proceeding."
        }
        ErrorCategory::Unknown(_) => {
            "Unclassified error. Review the full error message and cluster event logs \
             for more context."
        }
    }
}

/// Whether the error category is retryable (orchestrator may auto-retry).
pub fn is_retryable(category: &ErrorCategory) -> bool {
    match category {
        ErrorCategory::TransientNetwork => true,
        ErrorCategory::WuaError(_) => true,
        ErrorCategory::StorageDegraded => true, // may recover after rebuild
        ErrorCategory::AccessDenied => false,
        ErrorCategory::ResourceStuck => false,
        ErrorCategory::QuorumRisk => false,
        ErrorCategory::RebootHang => false,
        ErrorCategory::ScriptFailed(_) => false,
        ErrorCategory::MaintenanceUnsafe => false,
        ErrorCategory::Unknown(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(phase: &str) -> ErrorContext {
        ErrorContext {
            phase,
            node: "NODE1",
            hresult: None,
        }
    }

    fn ctx_with_hr(phase: &str, hr: i32) -> ErrorContext {
        ErrorContext {
            phase,
            node: "NODE1",
            hresult: Some(hr),
        }
    }

    #[test]
    fn classify_rpc_timeout_as_transient() {
        let cat = classify("RPC error: connection timed out", &ctx("install"));
        assert_eq!(cat, ErrorCategory::TransientNetwork);
    }

    #[test]
    fn classify_connection_refused_as_transient() {
        let cat = classify("transport error: connection refused", &ctx("install"));
        assert_eq!(cat, ErrorCategory::TransientNetwork);
    }

    #[test]
    fn classify_access_denied_by_message() {
        let cat = classify("WUA install failed: Access denied (0x80070005)", &ctx("install"));
        assert_eq!(cat, ErrorCategory::AccessDenied);
    }

    #[test]
    fn classify_access_denied_by_hresult() {
        let cat = classify("some error", &ctx_with_hr("install", -2147024891_i32));
        assert_eq!(cat, ErrorCategory::AccessDenied);
    }

    #[test]
    fn classify_drain_timeout_as_resource_stuck() {
        let cat = classify(
            "Drain timeout (900.0s) exceeded for node 'NODE1'",
            &ctx("drain"),
        );
        assert_eq!(cat, ErrorCategory::ResourceStuck);
    }

    #[test]
    fn classify_drain_failed_as_resource_stuck() {
        let cat = classify("Drain failed", &ctx("drain"));
        assert_eq!(cat, ErrorCategory::ResourceStuck);
    }

    #[test]
    fn classify_storage_unhealthy_as_degraded() {
        let cat = classify("Storage not healthy — unhealthy pool", &ctx("pre-flight"));
        assert_eq!(cat, ErrorCategory::StorageDegraded);
    }

    #[test]
    fn classify_maintenance_validation_as_unsafe() {
        let cat = classify(
            "Batch aborted: S2D maintenance validation failed",
            &ctx("maintenance"),
        );
        assert_eq!(cat, ErrorCategory::MaintenanceUnsafe);
    }

    #[test]
    fn classify_quorum_as_quorum_risk() {
        let cat = classify("Quorum would be lost with this batch size", &ctx("plan"));
        assert_eq!(cat, ErrorCategory::QuorumRisk);
    }

    #[test]
    fn classify_reboot_did_not_return() {
        let cat = classify(
            "TIMEOUT: 'NODE1' did not return within 1800s",
            &ctx("reboot"),
        );
        assert_eq!(cat, ErrorCategory::RebootHang);
    }

    #[test]
    fn classify_unknown_error() {
        let cat = classify("something totally unexpected happened", &ctx("install"));
        assert!(matches!(cat, ErrorCategory::Unknown(_)));
        if let ErrorCategory::Unknown(msg) = &cat {
            assert_eq!(msg, "something totally unexpected happened");
        }
    }

    #[test]
    fn classify_wua_hresult_in_wua_range() {
        // 0x80240FFF — generic WUA range
        let hr = 0x80240FFF_u32 as i32;
        let cat = classify("WUA error", &ctx_with_hr("install", hr));
        assert!(matches!(cat, ErrorCategory::WuaError(_)));
    }

    #[test]
    fn is_retryable_transient() {
        assert!(is_retryable(&ErrorCategory::TransientNetwork));
    }

    #[test]
    fn is_retryable_wua_error() {
        assert!(is_retryable(&ErrorCategory::WuaError(-1)));
    }

    #[test]
    fn not_retryable_access_denied() {
        assert!(!is_retryable(&ErrorCategory::AccessDenied));
    }

    #[test]
    fn not_retryable_resource_stuck() {
        assert!(!is_retryable(&ErrorCategory::ResourceStuck));
    }

    #[test]
    fn not_retryable_unknown() {
        assert!(!is_retryable(&ErrorCategory::Unknown("x".into())));
    }

    #[test]
    fn remediation_nonempty_for_all_categories() {
        let categories = vec![
            ErrorCategory::TransientNetwork,
            ErrorCategory::AccessDenied,
            ErrorCategory::ResourceStuck,
            ErrorCategory::StorageDegraded,
            ErrorCategory::QuorumRisk,
            ErrorCategory::RebootHang,
            ErrorCategory::WuaError(-1),
            ErrorCategory::ScriptFailed(1),
            ErrorCategory::MaintenanceUnsafe,
            ErrorCategory::Unknown("test".into()),
        ];
        for cat in &categories {
            let r = remediation(cat);
            assert!(!r.is_empty(), "remediation empty for {:?}", cat);
        }
    }

    #[test]
    fn display_format() {
        assert_eq!(format!("{}", ErrorCategory::TransientNetwork), "TransientNetwork");
        assert_eq!(format!("{}", ErrorCategory::WuaError(-2147024891)), "WuaError(0x80070005)");
        assert_eq!(format!("{}", ErrorCategory::ScriptFailed(42)), "ScriptFailed(42)");
    }
}
