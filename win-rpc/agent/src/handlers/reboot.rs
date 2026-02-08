//! Reboot handler: initiates a system shutdown/restart via Win32 API.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct RebootHandler;

#[async_trait]
impl RpcHandler for RebootHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let reboot_args: RebootArgs = serde_json::from_str(json)?;

        let result =
            tokio::task::spawn_blocking(move || reboot_impl(reboot_args.delay_secs, &reboot_args.reason))
                .await
                .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
                .map_err(|e| RpcError::Internal(format!("reboot: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.reboot".into(),
            description: "Initiate a system restart with configurable delay".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn reboot_impl(delay_secs: u32, reason: &str) -> anyhow::Result<RebootResult> {
    use anyhow::Context;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Shutdown::{
        InitiateSystemShutdownExW, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_OTHER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe {
        // Enable SeShutdownPrivilege on the current process token.
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)
            .context("OpenProcessToken")?;

        let priv_name = to_wide("SeShutdownPrivilege");
        let mut luid = LUID::default();
        LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(priv_name.as_ptr()), &mut luid)
            .context("LookupPrivilegeValueW")?;

        let mut tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [windows::Win32::Security::LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        AdjustTokenPrivileges(token, false, Some(&mut tp), 0, None, None)
            .context("AdjustTokenPrivileges")?;

        // Initiate the shutdown/restart.
        let reason_wide = to_wide(reason);
        InitiateSystemShutdownExW(
            PCWSTR::null(), // local machine
            PCWSTR(reason_wide.as_ptr()),
            delay_secs,
            true,  // force apps to close
            true,  // reboot after shutdown
            SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED,
        )
        .context("InitiateSystemShutdownExW")?;
    }

    Ok(RebootResult { initiated: true })
}

#[cfg(not(windows))]
fn reboot_impl(_delay_secs: u32, _reason: &str) -> anyhow::Result<RebootResult> {
    anyhow::bail!("System reboot is only available on Windows")
}
