/// Windows service integration for running the agent as a background service.
///
/// On non-Windows platforms the functions are stubs that return errors.

#[cfg(windows)]
mod platform {
    use std::ffi::OsString;
    use std::time::Duration;
    use tracing;

    pub const SERVICE_NAME: &str = "WinRpcAgent";

    #[cfg(feature = "windows-svc")]
    use windows_service::{
        define_windows_service,
        service::{
            ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
            ServiceType,
        },
        service_control_handler::{self, ServiceControlHandlerResult},
        service_dispatcher,
    };

    #[cfg(feature = "windows-svc")]
    define_windows_service!(ffi_service_main, service_main);

    #[cfg(feature = "windows-svc")]
    fn service_main(_args: Vec<OsString>) {
        if let Err(e) = run_service() {
            tracing::error!(error = %e, "Service failed");
        }
    }

    #[cfg(feature = "windows-svc")]
    fn run_service() -> Result<(), Box<dyn std::error::Error>> {
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let shutdown_tx = std::sync::Mutex::new(Some(shutdown_tx));

        let event_handler = move |control| -> ServiceControlHandlerResult {
            match control {
                ServiceControl::Stop => {
                    if let Some(tx) = shutdown_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            }
        };

        let status_handle = service_control_handler::register(SERVICE_NAME, event_handler)?;

        status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        })?;

        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(async {
            let config = crate::load_config("agent.toml", None);

            // Auto-configure firewall rule for the agent port.
            crate::auto_configure_firewall(config.port);

            let registry = win_rpc_shared::FunctionRegistry::new();
            crate::builtin_handlers::register_builtins(&registry).await;

            let addr = config.socket_addr();
            let acl = crate::acl::AclEngine::new(&config.acl);
            let dispatcher =
                std::sync::Arc::new(crate::dispatcher::RpcDispatcher::new(registry, acl));

            let server = tonic::transport::Server::builder()
                .add_service(
                    win_rpc_proto::node_rpc_server::NodeRpcServer::from_arc(dispatcher.clone()),
                )
                .add_service(
                    win_rpc_proto::node_health_server::NodeHealthServer::from_arc(dispatcher),
                )
                .serve_with_shutdown(addr, async {
                    let _ = shutdown_rx.await;
                    tracing::info!("Service stop requested");
                });

            if let Err(e) = server.await {
                tracing::error!(error = %e, "Server error");
            }
        });

        status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Stopped,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        })?;

        Ok(())
    }

    /// Run as a Windows service via the service dispatcher.
    #[cfg(feature = "windows-svc")]
    pub fn run_as_service() -> Result<(), Box<dyn std::error::Error>> {
        service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
        Ok(())
    }

    #[cfg(not(feature = "windows-svc"))]
    pub fn run_as_service() -> Result<(), Box<dyn std::error::Error>> {
        Err("windows-svc feature not enabled; rebuild with --features windows-svc".into())
    }

    /// Install the agent as a Windows service using sc.exe.
    pub fn install_service() -> Result<(), Box<dyn std::error::Error>> {
        let exe = std::env::current_exe()?;
        let output = std::process::Command::new("sc.exe")
            .args([
                "create",
                SERVICE_NAME,
                &format!("binPath={}", exe.display()),
                "start=auto",
                &format!("DisplayName=Win-RPC Agent"),
            ])
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("sc.exe create failed: {}", stderr).into());
        }
        tracing::info!("Service '{}' installed", SERVICE_NAME);
        Ok(())
    }

    /// Uninstall the Windows service using sc.exe.
    pub fn uninstall_service() -> Result<(), Box<dyn std::error::Error>> {
        let output = std::process::Command::new("sc.exe")
            .args(["delete", SERVICE_NAME])
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("sc.exe delete failed: {}", stderr).into());
        }
        tracing::info!("Service '{}' uninstalled", SERVICE_NAME);
        Ok(())
    }
}

#[cfg(not(windows))]
mod platform {
    pub const SERVICE_NAME: &str = "WinRpcAgent";

    pub fn run_as_service() -> Result<(), Box<dyn std::error::Error>> {
        Err("Windows service support is only available on Windows".into())
    }

    pub fn install_service() -> Result<(), Box<dyn std::error::Error>> {
        Err("Windows service support is only available on Windows".into())
    }

    pub fn uninstall_service() -> Result<(), Box<dyn std::error::Error>> {
        Err("Windows service support is only available on Windows".into())
    }
}

pub use platform::*;
