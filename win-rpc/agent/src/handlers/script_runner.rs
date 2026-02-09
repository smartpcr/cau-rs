//! Script runner handler: executes a script/executable on the agent node.
//! Used by the orchestrator for pre/post update script hooks.

use super::types::*;
use async_trait::async_trait;
use win_rpc_shared::registry::{CallContext, FunctionInfo, RawArgs, RawResult, RpcHandler};
use win_rpc_shared::RpcError;

pub struct RunScriptHandler;

#[async_trait]
impl RpcHandler for RunScriptHandler {
    async fn call(&self, _ctx: CallContext, args: RawArgs) -> Result<RawResult, RpcError> {
        let json = args.first_json()?;
        let parsed: ScriptArgs = serde_json::from_str(json)?;
        let result = tokio::task::spawn_blocking(move || {
            run_script_impl(&parsed.path, &parsed.args, parsed.timeout_secs)
        })
        .await
        .map_err(|e| RpcError::Internal(format!("spawn_blocking: {e}")))?
        .map_err(|e| RpcError::Internal(format!("run_script: {e}")))?;

        let json_out = serde_json::to_string(&result)?;
        Ok(RawResult::from_json(json_out))
    }

    fn info(&self) -> FunctionInfo {
        FunctionInfo {
            name: "system.run_script".into(),
            description: "Execute a script or executable and return exit code + output".into(),
            streaming: false,
        }
    }
}

fn run_script_impl(
    path: &str,
    args: &[String],
    timeout_secs: u64,
) -> anyhow::Result<ScriptResult> {
    use std::process::Command;

    // Verify the script exists before attempting to run it.
    if !std::path::Path::new(path).exists() {
        return Ok(ScriptResult {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("Script not found: {}", path),
            timed_out: false,
        });
    }

    let mut cmd = Command::new(path);
    cmd.args(args);

    if timeout_secs == 0 {
        // No timeout — wait indefinitely.
        let output = cmd.output()?;
        return Ok(ScriptResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            timed_out: false,
        });
    }

    // Spawn with timeout.
    let mut child = cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let timeout = std::time::Duration::from_secs(timeout_secs);
    let start = std::time::Instant::now();
    let poll_interval = std::time::Duration::from_millis(500);

    loop {
        match child.try_wait()? {
            Some(status) => {
                // Process finished — collect output.
                let stdout = child.stdout.take().map_or_else(String::new, |mut s| {
                    let mut buf = String::new();
                    let _ = std::io::Read::read_to_string(&mut s, &mut buf);
                    buf
                });
                let stderr = child.stderr.take().map_or_else(String::new, |mut s| {
                    let mut buf = String::new();
                    let _ = std::io::Read::read_to_string(&mut s, &mut buf);
                    buf
                });
                return Ok(ScriptResult {
                    exit_code: status.code().unwrap_or(-1),
                    stdout,
                    stderr,
                    timed_out: false,
                });
            }
            None => {
                if start.elapsed() >= timeout {
                    // Kill the process on timeout.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(ScriptResult {
                        exit_code: -1,
                        stdout: String::new(),
                        stderr: format!(
                            "Script timed out after {}s: {}",
                            timeout_secs, path
                        ),
                        timed_out: true,
                    });
                }
                std::thread::sleep(poll_interval);
            }
        }
    }
}
