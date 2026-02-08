//! WUA (Windows Update Agent) handlers: scan and install via COM automation.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

// ---- Scan handler ----

pub struct WuaScanHandler;

#[async_trait]
impl RpcHandler for WuaScanHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let scan_args: ScanArgs = serde_json::from_str(json)?;

        let result = tokio::task::spawn_blocking(move || scan_updates_impl(&scan_args.query))
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("WUA scan: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "wua.scan_updates".into(),
            description: "Scan for available Windows updates via WUA COM".into(),
            streaming: false,
        }
    }
}

// ---- Install handler ----

pub struct WuaInstallHandler;

#[async_trait]
impl RpcHandler for WuaInstallHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let install_args: InstallArgs = serde_json::from_str(json)?;

        let result = tokio::task::spawn_blocking(move || install_updates_impl(&install_args.query))
            .await
            .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
            .map_err(|e| RpcError::Internal(format!("WUA install: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "wua.install_updates".into(),
            description: "Download and install Windows updates via WUA COM".into(),
            streaming: false,
        }
    }
}

// ---- Windows implementation ----

#[cfg(windows)]
fn scan_updates_impl(query: &str) -> anyhow::Result<Vec<UpdateInfo>> {
    use super::com_helper::*;
    use anyhow::Context;

    com_init()?;

    let session = DispatchObject::create("Microsoft.Update.Session")
        .context("Creating WUA session")?;
    let searcher = DispatchObject::from_variant(&session.call0("CreateUpdateSearcher")?)
        .context("CreateUpdateSearcher")?;
    let search_result = DispatchObject::from_variant(&searcher.call1("Search", var_bstr(query))?)
        .context("Search")?;
    let updates = DispatchObject::from_variant(&search_result.get("Updates")?)
        .context("Updates collection")?;
    let count = updates.count()?;

    let mut found = Vec::new();
    for i in 0..count {
        let update = updates.item(i)?;
        let title = extract_bstr(&update.get("Title")?).unwrap_or_default();
        let size = extract_f64(&update.get("MaxDownloadSize")?).unwrap_or(0.0) / (1024.0 * 1024.0);

        // Extract first KB article ID.
        let kb_id = match DispatchObject::from_variant(&update.get("KBArticleIDs")?) {
            Ok(kb_col) => {
                if kb_col.count().unwrap_or(0) > 0 {
                    let kb_var = kb_col.call1("Item", var_i32(0))?;
                    format!("KB{}", extract_bstr(&kb_var).unwrap_or_default())
                } else {
                    "Unknown".into()
                }
            }
            Err(_) => "Unknown".into(),
        };

        found.push(UpdateInfo {
            kb_id,
            title,
            size_mb: size,
        });
    }

    Ok(found)
}

#[cfg(windows)]
fn install_updates_impl(query: &str) -> anyhow::Result<Vec<UpdateInstallResult>> {
    use super::com_helper::*;
    use anyhow::Context;

    com_init()?;

    // 1. Search for updates.
    let session = DispatchObject::create("Microsoft.Update.Session")
        .context("Creating WUA session")?;
    let searcher = DispatchObject::from_variant(&session.call0("CreateUpdateSearcher")?)?;
    let search_result = DispatchObject::from_variant(&searcher.call1("Search", var_bstr(query))?)?;
    let updates = DispatchObject::from_variant(&search_result.get("Updates")?)?;
    let count = updates.count()?;

    if count == 0 {
        return Ok(Vec::new());
    }

    // Collect KB IDs and titles for the result.
    let mut kb_titles: Vec<(String, String)> = Vec::new();
    for i in 0..count {
        let update = updates.item(i)?;
        let title = extract_bstr(&update.get("Title")?).unwrap_or_default();
        let kb_id = match DispatchObject::from_variant(&update.get("KBArticleIDs")?) {
            Ok(kb_col) => {
                if kb_col.count().unwrap_or(0) > 0 {
                    format!(
                        "KB{}",
                        extract_bstr(&kb_col.call1("Item", var_i32(0))?).unwrap_or_default()
                    )
                } else {
                    "Unknown".into()
                }
            }
            Err(_) => "Unknown".into(),
        };
        kb_titles.push((kb_id, title));
    }

    // 2. Build a collection of updates to download.
    let to_download =
        DispatchObject::create("Microsoft.Update.UpdateColl").context("UpdateColl")?;
    for i in 0..count {
        let update = updates.item(i)?;
        let downloaded = extract_bool(&update.get("IsDownloaded")?).unwrap_or(false);
        if !downloaded {
            to_download.call1("Add", update.as_variant())?;
        }
    }

    // 3. Download.
    if to_download.count()? > 0 {
        let downloader =
            DispatchObject::from_variant(&session.call0("CreateUpdateDownloader")?)?;
        downloader.put("Updates", to_download.as_variant())?;
        let _dl_result = downloader.call0("Download")?;
    }

    // 4. Install.
    let installer = DispatchObject::from_variant(&session.call0("CreateUpdateInstaller")?)?;
    installer.put("Updates", updates.as_variant())?;
    let install_result = DispatchObject::from_variant(&installer.call0("Install")?)?;

    // 5. Collect per-update results.
    let mut results = Vec::new();
    for i in 0..count {
        let per_update =
            DispatchObject::from_variant(&install_result.call1("GetUpdateResult", var_i32(i))?)?;
        let result_code = extract_i32(&per_update.get("ResultCode")?).unwrap_or(4);
        let hresult = extract_i32(&per_update.get("HResult")?).unwrap_or(0);
        let reboot_req = extract_bool(&install_result.get("RebootRequired")?).unwrap_or(false);

        let (kb_id, title) = kb_titles
            .get(i as usize)
            .cloned()
            .unwrap_or(("Unknown".into(), "Unknown".into()));

        results.push(UpdateInstallResult {
            kb_id,
            title,
            result_code: UpdateResultCode::from(result_code),
            hresult,
            reboot_required: reboot_req,
        });
    }

    Ok(results)
}

// ---- Non-Windows stubs ----

#[cfg(not(windows))]
fn scan_updates_impl(_query: &str) -> anyhow::Result<Vec<UpdateInfo>> {
    anyhow::bail!("WUA is only available on Windows")
}

#[cfg(not(windows))]
fn install_updates_impl(_query: &str) -> anyhow::Result<Vec<UpdateInstallResult>> {
    anyhow::bail!("WUA is only available on Windows")
}
