//! Service control handler: stops a named Windows service via SCM.
//! Used by the orchestrator for Stage 4 drain escalation (stopping clussvc).

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct StopServiceHandler;

#[async_trait]
impl RpcHandler for StopServiceHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let parsed: StopServiceArgs = serde_json::from_str(json)?;
        let result = tokio::task::spawn_blocking(move || stop_service_impl(&parsed.service_name))
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("stop_service: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.stop_service".into(),
            description: "Stop a Windows service by name via Service Control Manager".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn stop_service_impl(service_name: &str) -> anyhow::Result<StopServiceResult> {
    use anyhow::Context;
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::*;

    unsafe {
        let scm = OpenSCManagerW(
            PCWSTR::null(),
            PCWSTR::null(),
            SC_MANAGER_CONNECT,
        )
        .context("OpenSCManager")?;

        let wide_name: Vec<u16> = service_name.encode_utf16().chain(std::iter::once(0)).collect();
        let svc = OpenServiceW(scm, PCWSTR(wide_name.as_ptr()), SERVICE_STOP | SERVICE_QUERY_STATUS)
            .context(format!("OpenService('{}')", service_name))?;

        let mut status = SERVICE_STATUS::default();
        let ok = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);

        if ok.is_err() {
            let err = windows::Win32::Foundation::GetLastError();
            // ERROR_SERVICE_NOT_ACTIVE (1062) — already stopped
            if err.0 == 1062 {
                let _ = CloseServiceHandle(svc);
                let _ = CloseServiceHandle(scm);
                return Ok(StopServiceResult {
                    stopped: true,
                    message: format!("'{}' was already stopped", service_name),
                });
            }
            let _ = CloseServiceHandle(svc);
            let _ = CloseServiceHandle(scm);
            anyhow::bail!(
                "ControlService STOP '{}' failed: error {:#010X}",
                service_name,
                err.0
            );
        }

        // Poll until stopped (up to 30s)
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let mut qs = SERVICE_STATUS::default();
            let _ = QueryServiceStatus(svc, &mut qs);
            if qs.dwCurrentState == SERVICE_STOPPED {
                let _ = CloseServiceHandle(svc);
                let _ = CloseServiceHandle(scm);
                return Ok(StopServiceResult {
                    stopped: true,
                    message: format!("'{}' stopped successfully", service_name),
                });
            }
        }

        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        Ok(StopServiceResult {
            stopped: false,
            message: format!("'{}' stop requested but did not reach STOPPED state within 30s", service_name),
        })
    }
}

#[cfg(not(windows))]
fn stop_service_impl(_service_name: &str) -> anyhow::Result<StopServiceResult> {
    anyhow::bail!("Service control is only available on Windows")
}
