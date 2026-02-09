//! Agent-side RPC handlers for WUA, health, storage, reboot, and boot-time operations.

mod boot_time;
#[cfg(windows)]
mod com_helper;
mod health;
mod maintenance;
mod os_version;
mod reboot;
mod stop_service;
mod storage;
pub mod types;
mod wua;

use win_rpc_shared::FunctionRegistry;

/// Register all domain-specific handlers in the given registry.
pub async fn register_all_handlers(registry: &FunctionRegistry) {
    registry
        .register("wua.scan_updates", wua::WuaScanHandler)
        .await;
    registry
        .register("wua.install_updates", wua::WuaInstallHandler)
        .await;
    registry
        .register("system.check_health", health::HealthCheckHandler)
        .await;
    registry
        .register("storage.check_health", storage::StorageCheckHandler)
        .await;
    registry
        .register("system.reboot", reboot::RebootHandler)
        .await;
    registry
        .register("system.get_boot_time", boot_time::BootTimeHandler)
        .await;
    registry
        .register(
            "storage.validate_maintenance",
            maintenance::ValidateMaintenanceHandler,
        )
        .await;
    registry
        .register("system.get_os_version", os_version::OsVersionHandler)
        .await;
    registry
        .register("system.stop_service", stop_service::StopServiceHandler)
        .await;
}
