//! Agent-side RPC handlers for WUA, health, storage, reboot, boot-time, upgrade, and firewall operations.

mod boot_time;
mod cluster_admin;
#[cfg(windows)]
mod com_helper;
mod firewall;
mod health;
mod maintenance;
mod os_version;
mod reboot;
mod rolling_upgrade;
mod script_runner;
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
    registry
        .register("system.run_script", script_runner::RunScriptHandler)
        .await;
    registry
        .register(
            "system.rolling_upgrade",
            rolling_upgrade::RollingUpgradeHandler,
        )
        .await;
    registry
        .register(
            "system.set_cluster_functional_level",
            cluster_admin::SetClusterFunctionalLevelHandler,
        )
        .await;
    registry
        .register(
            "system.update_storage_pool",
            cluster_admin::UpdateStoragePoolHandler,
        )
        .await;
    registry
        .register(
            "system.detect_vhdx_boot",
            cluster_admin::DetectVhdxBootHandler,
        )
        .await;
    registry
        .register(
            "system.suspend_bitlocker",
            cluster_admin::SuspendBitlockerHandler,
        )
        .await;
    registry
        .register(
            "system.configure_firewall",
            firewall::ConfigureFirewallHandler,
        )
        .await;
}
