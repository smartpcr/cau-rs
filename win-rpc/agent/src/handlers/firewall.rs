//! Firewall configuration handler: ensures an inbound TCP rule exists for the agent port.
//! Idempotent — checks if the rule already exists before creating it.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct ConfigureFirewallHandler;

#[async_trait]
impl RpcHandler for ConfigureFirewallHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let parsed: ConfigureFirewallArgs = serde_json::from_str(json)?;
        let result = tokio::task::spawn_blocking(move || {
            configure_firewall_impl(&parsed.rule_name, parsed.port)
        })
        .await
        .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
        .map_err(|e| RpcError::Internal(format!("configure_firewall: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.configure_firewall".into(),
            description: "Ensure an inbound TCP firewall rule exists for the agent port".into(),
            streaming: false,
        }
    }
}

#[cfg(windows)]
fn configure_firewall_impl(
    rule_name: &str,
    port: u16,
) -> anyhow::Result<ConfigureFirewallResult> {
    use std::process::Command;

    // Step 1: Check if the rule already exists.
    let check_output = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={}", rule_name),
        ])
        .output()?;

    let check_stdout = String::from_utf8_lossy(&check_output.stdout);

    // If the rule exists and has the correct port, no action needed.
    if check_output.status.success() && check_stdout.contains(&port.to_string()) {
        return Ok(ConfigureFirewallResult {
            success: true,
            already_existed: true,
            message: format!(
                "Firewall rule '{}' already exists for port {}",
                rule_name, port
            ),
        });
    }

    // Step 2: Delete existing rule with the same name (if port changed).
    if check_output.status.success() {
        let _ = Command::new("netsh")
            .args([
                "advfirewall",
                "firewall",
                "delete",
                "rule",
                &format!("name={}", rule_name),
            ])
            .output();
    }

    // Step 3: Create the rule.
    let output = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={}", rule_name),
            "dir=in",
            "action=allow",
            "protocol=tcp",
            &format!("localport={}", port),
            "enable=yes",
            &format!("description=Inbound rule for win-rpc agent on port {}", port),
        ])
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if output.status.success() {
        Ok(ConfigureFirewallResult {
            success: true,
            already_existed: false,
            message: format!(
                "Firewall rule '{}' created for port {}{}",
                rule_name,
                port,
                if stdout.is_empty() {
                    String::new()
                } else {
                    format!(": {}", stdout)
                }
            ),
        })
    } else {
        Ok(ConfigureFirewallResult {
            success: false,
            already_existed: false,
            message: format!(
                "Failed to create firewall rule '{}': {}",
                rule_name, stderr
            ),
        })
    }
}

#[cfg(not(windows))]
fn configure_firewall_impl(
    _rule_name: &str,
    _port: u16,
) -> anyhow::Result<ConfigureFirewallResult> {
    anyhow::bail!("Firewall configuration is only available on Windows")
}
