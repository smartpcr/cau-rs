//! OS version handler: queries Win32_OperatingSystem.Version and BuildNumber via WMI.
//! Used by the orchestrator to verify updates were actually applied.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct OsVersionHandler;

#[async_trait]
impl RpcHandler for OsVersionHandler {
    async fn call(&self, _ctx: CallContext, _args: RawArgs) -> Result<RawResult, RpcError> {
        let result = tokio::task::spawn_blocking(get_os_version_impl)
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("OS version query: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.get_os_version".into(),
            description: "Query Win32_OperatingSystem.Version and BuildNumber via WMI".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn get_os_version_impl() -> anyhow::Result<OsVersionResult> {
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
                &BSTR::from("SELECT Version, BuildNumber FROM Win32_OperatingSystem"),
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

        let version = get_bstr_property(obj, "Version")?;
        let build = get_bstr_property(obj, "BuildNumber")?;

        Ok(OsVersionResult { version, build })
    }
}

#[cfg(windows)]
unsafe fn get_bstr_property(
    obj: &windows::Win32::System::Wmi::IWbemClassObject,
    name: &str,
) -> anyhow::Result<String> {
    use anyhow::Context;
    use windows::core::BSTR;
    use windows::Win32::System::Variant::*;

    let mut var = VARIANT::default();
    obj.Get(
        &BSTR::from(name),
        0,
        &mut var,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
    .with_context(|| format!("Get {name}"))?;

    let inner = &var.Anonymous.Anonymous;
    if inner.vt == VT_BSTR {
        Ok(inner.Anonymous.bstrVal.to_string())
    } else {
        anyhow::bail!("{name} is not VT_BSTR (vt={})", inner.vt.0);
    }
}

#[cfg(not(windows))]
fn get_os_version_impl() -> anyhow::Result<OsVersionResult> {
    anyhow::bail!("WMI OS version query is only available on Windows")
}
