//! Boot time handler: queries Win32_OperatingSystem.LastBootUpTime via WMI.
//! Used by the orchestrator to confirm a node actually rebooted.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct BootTimeHandler;

#[async_trait]
impl RpcHandler for BootTimeHandler {
    async fn call(&self, _ctx: CallContext, _args: RawArgs) -> Result<RawResult, RpcError> {
        let result = tokio::task::spawn_blocking(get_boot_time_impl)
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("boot time query: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.get_boot_time".into(),
            description: "Query Win32_OperatingSystem.LastBootUpTime via WMI".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn get_boot_time_impl() -> anyhow::Result<BootTimeResult> {
    use anyhow::Context;
    use windows::core::{Interface, BSTR};
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::*;
    use windows::Win32::System::Wmi::*;

    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .context("CoInitializeEx")?;

        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
            .context("WbemLocator")?;
        let services = locator
            .ConnectServer(
                &BSTR::from(r"root\cimv2"),
                &BSTR::default(),
                &BSTR::default(),
                &BSTR::default(),
                0,
                &BSTR::default(),
                None,
            )
            .context("ConnectServer root\\cimv2")?;

        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
        .context("CoSetProxyBlanket")?;

        let enumerator = services
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT LastBootUpTime FROM Win32_OperatingSystem"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .context("ExecQuery Win32_OperatingSystem")?;

        let mut objects: [Option<IWbemClassObject>; 1] = [None];
        let mut returned: u32 = 0;
        let hr = enumerator.Next(5000, &mut objects, &mut returned);
        if hr.is_err() || returned == 0 {
            anyhow::bail!("No Win32_OperatingSystem instance returned");
        }

        let obj = objects[0]
            .as_ref()
            .context("Win32_OperatingSystem object is None")?;
        let mut boot_var = VARIANT::default();
        obj.Get(
            &BSTR::from("LastBootUpTime"),
            0,
            &mut boot_var,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
        .context("Get LastBootUpTime")?;

        let inner = &boot_var.Anonymous.Anonymous;
        let last_boot_time = if inner.vt == VT_BSTR {
            inner.Anonymous.bstrVal.to_string()
        } else {
            anyhow::bail!(
                "LastBootUpTime is not VT_BSTR (vt={})",
                inner.vt.0
            );
        };

        Ok(BootTimeResult { last_boot_time })
    }
}

#[cfg(not(windows))]
fn get_boot_time_impl() -> anyhow::Result<BootTimeResult> {
    anyhow::bail!("WMI boot time query is only available on Windows")
}
