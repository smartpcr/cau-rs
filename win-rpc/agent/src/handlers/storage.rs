//! Storage health handler: queries S2D virtual disk status and storage jobs via WMI.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct StorageCheckHandler;

#[async_trait]
impl RpcHandler for StorageCheckHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let check_args: StorageCheckArgs = serde_json::from_str(json)?;

        let result = tokio::task::spawn_blocking(move || storage_check_impl(&check_args.cluster))
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("storage check: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "storage.check_health".into(),
            description: "Check S2D virtual disk health and active storage jobs via WMI".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn storage_check_impl(_cluster: &str) -> anyhow::Result<StorageCheckResult> {
    use anyhow::Context;
    use windows::core::{Interface, BSTR};
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::*;
    use windows::Win32::System::Wmi::*;

    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .context("CoInitializeEx")?;

        // Connect to the Storage WMI namespace.
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
            .context("WbemLocator")?;
        let services = locator
            .ConnectServer(
                &BSTR::from(r"root\Microsoft\Windows\Storage"),
                &BSTR::default(),
                &BSTR::default(),
                &BSTR::default(),
                0,
                &BSTR::default(),
                None,
            )
            .context("ConnectServer")?;

        // Set security blanket for impersonation.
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

        let mut healthy = true;
        let mut details = Vec::new();

        // 1. Check virtual disks.
        {
            let enumerator = services
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from(
                        "SELECT FriendlyName, HealthStatus, OperationalStatus FROM MSFT_VirtualDisk",
                    ),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
                .context("ExecQuery VirtualDisk")?;

            loop {
                let mut objects: [Option<IWbemClassObject>; 1] = [None];
                let mut returned: u32 = 0;
                let hr = enumerator.Next(5000, &mut objects, &mut returned);
                if hr.is_err() || returned == 0 {
                    break;
                }
                if let Some(ref obj) = objects[0] {
                    let mut name_var = VARIANT::default();
                    let mut health_var = VARIANT::default();
                    let _ = obj.Get(
                        &BSTR::from("FriendlyName"),
                        0,
                        &mut name_var,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                    let _ = obj.Get(
                        &BSTR::from("HealthStatus"),
                        0,
                        &mut health_var,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );

                    let name = variant_bstr_or(&name_var, "UnknownDisk");
                    let health_status = variant_i32_or(&health_var, -1);

                    // HealthStatus: 0=Healthy, 1=Warning, 2=Unhealthy
                    if health_status != 0 {
                        healthy = false;
                        details.push(format!(
                            "VirtualDisk '{}' HealthStatus={}",
                            name, health_status
                        ));
                    }
                }
            }
        }

        // 2. Check active (non-background) storage jobs.
        {
            let enumerator = services
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from("SELECT Name, PercentComplete FROM MSFT_StorageJob WHERE IsBackground = FALSE"),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
                .context("ExecQuery StorageJob")?;

            loop {
                let mut objects: [Option<IWbemClassObject>; 1] = [None];
                let mut returned: u32 = 0;
                let hr = enumerator.Next(5000, &mut objects, &mut returned);
                if hr.is_err() || returned == 0 {
                    break;
                }
                if let Some(ref obj) = objects[0] {
                    let mut name_var = VARIANT::default();
                    let mut pct_var = VARIANT::default();
                    let _ = obj.Get(
                        &BSTR::from("Name"),
                        0,
                        &mut name_var,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                    let _ = obj.Get(
                        &BSTR::from("PercentComplete"),
                        0,
                        &mut pct_var,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );

                    let name = variant_bstr_or(&name_var, "UnknownJob");
                    let pct = variant_i32_or(&pct_var, 0);

                    healthy = false;
                    details.push(format!("StorageJob '{}' at {}%", name, pct));
                }
            }
        }

        Ok(StorageCheckResult { healthy, details })
    }
}

/// Extract BSTR from VARIANT, returning default if not VT_BSTR.
#[cfg(windows)]
unsafe fn variant_bstr_or(v: &windows::Win32::System::Variant::VARIANT, default: &str) -> String {
    use windows::Win32::System::Variant::VT_BSTR;
    let inner = &v.Anonymous.Anonymous;
    if inner.vt == VT_BSTR {
        inner.Anonymous.bstrVal.to_string()
    } else {
        default.to_string()
    }
}

/// Extract i32 from VARIANT, returning default if not VT_I4.
#[cfg(windows)]
unsafe fn variant_i32_or(v: &windows::Win32::System::Variant::VARIANT, default: i32) -> i32 {
    use windows::Win32::System::Variant::{VT_I2, VT_I4};
    let inner = &v.Anonymous.Anonymous;
    if inner.vt == VT_I4 {
        inner.Anonymous.lVal
    } else if inner.vt == VT_I2 {
        inner.Anonymous.iVal as i32
    } else {
        default
    }
}

#[cfg(not(windows))]
fn storage_check_impl(_cluster: &str) -> anyhow::Result<StorageCheckResult> {
    anyhow::bail!("WMI storage check is only available on Windows")
}
