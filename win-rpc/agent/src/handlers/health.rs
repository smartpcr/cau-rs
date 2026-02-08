//! Health check handler: queries Windows Event Log for unexpected reboots and BSODs.
//!
//! Uses the Evt* (Vista+) API with XPath queries to count:
//! - Event ID 6008 (unexpected shutdown) → reboots
//! - Event ID 1001 (BugCheck / BSOD)     → bsods

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct HealthCheckHandler;

#[async_trait]
impl RpcHandler for HealthCheckHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let check_args: HealthCheckArgs = serde_json::from_str(json)?;

        let result = tokio::task::spawn_blocking(move || health_check_impl(&check_args.since))
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("health check: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.check_health".into(),
            description: "Count unexpected reboots and BSODs since a given time".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn health_check_impl(since_iso: &str) -> anyhow::Result<HealthCheckResult> {
    let reboots = count_events_since(6008, since_iso)?;
    let bsods = count_events_since(1001, since_iso)?;
    Ok(HealthCheckResult { reboots, bsods })
}

#[cfg(windows)]
fn count_events_since(event_id: u32, since_iso: &str) -> anyhow::Result<u32> {
    use anyhow::Context;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::System::EventLog::*;

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let channel = to_wide("System");
    let query_str = format!(
        "*[System[(EventID={}) and TimeCreated[@SystemTime>='{}']]]",
        event_id, since_iso
    );
    let query = to_wide(&query_str);

    unsafe {
        // EvtQueryChannelPath = 0x1, EvtQueryForwardDirection = 0x100
        let h = EvtQuery(
            EVT_HANDLE::default(),
            PCWSTR(channel.as_ptr()),
            PCWSTR(query.as_ptr()),
            0x1 | 0x100,
        );

        if h.is_invalid() {
            let err = GetLastError();
            // ERROR_EVT_QUERY_RESULT_STALE (15011) or no events is OK
            if err.0 == 15011 || err.0 == 259 {
                // 259 = ERROR_NO_MORE_ITEMS
                return Ok(0);
            }
            anyhow::bail!("EvtQuery for event {} failed: error {}", event_id, err.0);
        }

        let mut count: u32 = 0;
        let mut events = [EVT_HANDLE::default(); 64];
        let mut returned: u32 = 0;

        loop {
            let ok = EvtNext(h, &mut events, 1000, 0, &mut returned);
            if !ok.as_bool() || returned == 0 {
                break;
            }
            // Close individual event handles.
            for i in 0..returned as usize {
                EvtClose(events[i]);
            }
            count += returned;
        }

        EvtClose(h);
        Ok(count)
    }
    .context(format!("counting event ID {event_id}"))
}

#[cfg(not(windows))]
fn health_check_impl(_since_iso: &str) -> anyhow::Result<HealthCheckResult> {
    anyhow::bail!("Event Log is only available on Windows")
}
