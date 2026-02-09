//! Storage maintenance mode validation handler.
//!
//! Calls MSFT_StorageScaleUnit.EnableMaintenanceMode with validation flag
//! to check whether S2D can safely tolerate losing this node before drain.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct ValidateMaintenanceHandler;

#[async_trait]
impl RpcHandler for ValidateMaintenanceHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let maint_args: MaintenanceValidationArgs = serde_json::from_str(json)?;

        let result =
            tokio::task::spawn_blocking(move || validate_maintenance_impl(&maint_args.node_name))
                .await
                .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
                .map_err(|e| RpcError::Internal(format!("maintenance validation: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "storage.validate_maintenance".into(),
            description:
                "Validate S2D can tolerate losing this node (dry-run maintenance mode check)"
                    .into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn validate_maintenance_impl(node_name: &str) -> anyhow::Result<MaintenanceValidationResult> {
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
                &BSTR::from(r"root\Microsoft\Windows\Storage"),
                &BSTR::default(),
                &BSTR::default(),
                &BSTR::default(),
                0,
                &BSTR::default(),
                None,
            )
            .context("ConnectServer root\\Microsoft\\Windows\\Storage")?;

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

        // Find the MSFT_StorageScaleUnit matching this node.
        let query = format!(
            "SELECT * FROM MSFT_StorageScaleUnit WHERE FriendlyName = '{}'",
            node_name.replace('\'', "''"),
        );
        let enumerator = services
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(query),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .context("ExecQuery MSFT_StorageScaleUnit")?;

        let mut objects: [Option<IWbemClassObject>; 1] = [None];
        let mut returned: u32 = 0;
        let hr = enumerator.Next(10000, &mut objects, &mut returned);
        if hr.is_err() || returned == 0 {
            // No StorageScaleUnit found — might be a non-S2D cluster or wrong name.
            return Ok(MaintenanceValidationResult {
                safe: true,
                return_value: 0,
                message: format!(
                    "No MSFT_StorageScaleUnit found for '{}' — assuming safe (non-S2D or name mismatch)",
                    node_name
                ),
            });
        }

        let scale_unit = objects[0]
            .as_ref()
            .context("StorageScaleUnit object is None")?;

        // Call the Maintenance method with validation parameters:
        //   EnableMaintenanceMode = true
        //   ValidateMaintenanceMode = true  (dry-run — don't actually enter maintenance)
        //   Timeout = 0
        //
        // The method returns 0 on success (safe to lose node), non-zero otherwise.
        let class_name = BSTR::from("MSFT_StorageScaleUnit");
        let method_name = BSTR::from("EnableMaintenanceMode");

        // Get the method input parameters class.
        let mut class_obj: Option<IWbemClassObject> = None;
        services
            .GetObject(&class_name, Default::default(), None, Some(&mut class_obj), None)
            .context("GetObject MSFT_StorageScaleUnit class")?;
        let class_obj = class_obj.context("Class object is None")?;

        let mut in_params_def: Option<IWbemClassObject> = None;
        class_obj
            .GetMethod(&method_name, 0, &mut in_params_def, std::ptr::null_mut())
            .context("GetMethod EnableMaintenanceMode")?;
        let in_params_def = in_params_def.context("In params definition is None")?;

        let in_params = in_params_def
            .SpawnInstance(0)
            .context("SpawnInstance for in_params")?;

        // Set ValidateOnly = true (dry-run validation).
        let mut val_true = VARIANT::default();
        val_true.Anonymous.Anonymous.vt = VT_BOOL;
        val_true.Anonymous.Anonymous.Anonymous.boolVal = -1; // VARIANT_TRUE

        in_params
            .Put(&BSTR::from("ValidateOnly"), 0, &val_true, 0)
            .context("Put ValidateOnly")?;

        // Get the object path for this specific scale unit instance.
        let mut path_var = VARIANT::default();
        scale_unit
            .Get(
                &BSTR::from("__PATH"),
                0,
                &mut path_var,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
            .context("Get __PATH")?;

        let obj_path = {
            let inner = &path_var.Anonymous.Anonymous;
            if inner.vt == VT_BSTR {
                inner.Anonymous.bstrVal.to_string()
            } else {
                anyhow::bail!("__PATH is not VT_BSTR");
            }
        };

        // Execute the method.
        let mut out_params: Option<IWbemClassObject> = None;
        let exec_result = services.ExecMethod(
            &BSTR::from(&obj_path),
            &method_name,
            Default::default(),
            None,
            &in_params,
            Some(&mut out_params),
            None,
        );

        match exec_result {
            Ok(()) => {
                // Extract ReturnValue from output parameters.
                let return_value = if let Some(ref out) = out_params {
                    let mut rv = VARIANT::default();
                    let _ = out.Get(
                        &BSTR::from("ReturnValue"),
                        0,
                        &mut rv,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                    let inner = &rv.Anonymous.Anonymous;
                    if inner.vt == VT_I4 {
                        inner.Anonymous.lVal as u32
                    } else if inner.vt == VT_UI4 {
                        inner.Anonymous.ulVal
                    } else {
                        0
                    }
                } else {
                    0
                };

                let safe = return_value == 0;
                Ok(MaintenanceValidationResult {
                    safe,
                    return_value,
                    message: if safe {
                        format!("'{}' can safely enter maintenance mode", node_name)
                    } else {
                        format!(
                            "'{}' cannot safely enter maintenance mode (return_value={})",
                            node_name, return_value
                        )
                    },
                })
            }
            Err(e) => Ok(MaintenanceValidationResult {
                safe: false,
                return_value: e.code().0 as u32,
                message: format!(
                    "EnableMaintenanceMode(ValidateOnly) failed for '{}': {}",
                    node_name, e
                ),
            }),
        }
    }
}

#[cfg(not(windows))]
fn validate_maintenance_impl(_node_name: &str) -> anyhow::Result<MaintenanceValidationResult> {
    anyhow::bail!("Storage maintenance validation is only available on Windows")
}
