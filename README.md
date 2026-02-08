# Cluster-Aware Updater — C# and Rust Implementations

Full reimplementation of Windows CAU (Cluster-Aware Updating) with improvements
over the built-in CAU tool:

- **Parallel batching** — update N nodes simultaneously instead of sequential
- **Canary deployments** — test on 2 nodes, bake, then roll out to fleet
- **Per-KB error visibility** — HResult codes for every update, not just pass/fail
- **Quorum-safe** — automatic batch size calculation based on cluster quorum math
- **S2D aware** — gates on storage health before each batch
- **JSON reports** — structured output for automation pipelines

## Architecture

Both implementations follow the same design:

```
┌───────────────────────────────────────────────────────┐
│                   Orchestrator                         │
│  (quorum math, batching, canary logic, reporting)     │
├──────────────┬──────────────┬─────────────────────────┤
│  ClusAPI     │  WUA COM     │  Storage Health (WMI)   │
│  P/Invoke    │  via PS      │  via PS                 │
│  (native)    │  remoting    │  remoting               │
└──────────────┴──────────────┴─────────────────────────┘
     │                │                  │
     ▼                ▼                  ▼
  clusapi.dll    wuapi.dll          CIM/WMI
  (Win32 FFI)    (COM on node)      (Get-VirtualDisk)
```

### What's native vs. bridged

| Component | C# | Rust | Why |
|---|---|---|---|
| Cluster API (drain/resume/enumerate) | P/Invoke to clusapi.dll | windows-rs FFI to clusapi.dll | Direct Win32 — fast, no middleware |
| WUA (update scan/install) | PowerShell remoting | PowerShell remoting | WUA COM over DCOM is unreliable for remote nodes |
| S2D health | System.Management (WMI) | PowerShell bridge | WMI COM works in C#; PS bridge simpler in Rust |
| Remote reboot | shutdown.exe | shutdown.exe | Standard Windows tool |
| Node health check | PowerShell (Get-WinEvent) | PowerShell (Get-WinEvent) | EventLog COM is painful in both |

## Build & Run

### C# (.NET 8)

```powershell
# Build
dotnet build -c Release

# Run
.\bin\Release\net8.0-windows\win-x64\ClusterAwareUpdater.exe MYCLUSTER --batch-size 4

# Options
ClusterAwareUpdater.exe MYCLUSTER `
    --batch-size 8 `
    --canary 2 `
    --bake-time 120 `
    --no-storage-check `
    --drain-timeout 20
```

### Rust

```powershell
# Build (on Windows with Failover Clustering feature)
cargo build --release

# Run
.\target\release\cluster-aware-updater.exe MYCLUSTER --batch-size 4

# Options
cluster-aware-updater.exe MYCLUSTER `
    --batch-size 8 `
    --canary 2 `
    --bake-time 120 `
    --no-storage-check `
    --drain-timeout 20 `
    --report report.json
```

## Update Flow

```
1. Enumerate nodes → get all "Up" nodes
2. Calculate safe batch size (quorum math + S2D constraints)
3. Pre-flight storage health check

CANARY PHASE (if enabled):
  4. Drain 2 canary nodes (parallel)
  5. Install updates on canaries (parallel)
  6. Reboot canaries if needed (parallel)
  7. Resume canaries
  8. BAKE: Monitor for 2 hours
     - Check node state every 5 min
     - Check for unexpected reboots (Event ID 6008)
     - Check for BSODs (Event ID 1001)
  9. If canary fails → ABORT, report failure

FLEET PHASE:
  For each batch of N nodes:
    10. Gate: Wait for S2D storage healthy
    11. Drain all N nodes (parallel threads)
        - If ANY drain fails → resume drained nodes, abort batch
    12. Wait for S2D stabilization post-drain
    13. Install updates on all N nodes (parallel threads)
        - WUA COM via Invoke-Command
        - Per-KB result codes captured
    14. Reboot all N nodes that need it (parallel)
    15. Wait for all nodes to come back online
    16. Post-reboot stabilization period
    17. Resume all N nodes (parallel)
    18. Report batch results

19. Generate final report (console + optional JSON)
```

## CLI Options

| Flag | Default | Description |
|---|---|---|
| `--batch-size N` | 4 | Nodes to update simultaneously |
| `--canary N` | 2 | Canary nodes (updated first) |
| `--bake-time N` | 120 | Canary monitoring period (minutes) |
| `--no-canary` | false | Skip canary phase entirely |
| `--no-storage-check` | false | Skip S2D health gates |
| `--no-failback` | false | Don't failback roles after resume |
| `--drain-timeout N` | 15 | Max drain wait (minutes) |
| `--reboot-timeout N` | 30 | Max reboot wait (minutes) |
| `--stabilization N` | 300 | Post-reboot wait (seconds) |
| `--quorum-margin N` | 5 | Extra safety margin beyond quorum minimum |
| `--wua-query STR` | `IsInstalled=0 AND Type='Software'` | WUA search filter |
| `--report FILE` | none | Write JSON report to file (Rust only) |

## Time Savings vs Built-in CAU

| Cluster | Built-in CAU | This tool (batch=8) | Speedup |
|---|---|---|---|
| 16 nodes, non-S2D | ~8 hours | ~1 hour | 8× |
| 32 nodes, non-S2D | ~16 hours | ~2 hours | 8× |
| 64 nodes, non-S2D | ~32 hours | ~4 hours | 8× |
| 16 nodes, S2D 3-way | ~8 hours | ~2 hours | 4× |
| 64 nodes, S2D 3-way | ~32 hours | ~8 hours | 4× |

(Assumes ~30 min per node for download + install + reboot)

## Requirements

- Windows Server 2016+ with Failover Clustering feature installed
- Domain account with local admin on all cluster nodes
- PowerShell remoting enabled to all nodes
- WinRM firewall rules enabled
- WSUS or Microsoft Update accessible from nodes
- For S2D health checks: Storage Spaces Direct configured
- .NET 8 SDK (C# version) or Rust toolchain (Rust version)

## Differences Between C# and Rust Versions

| Aspect | C# | Rust |
|---|---|---|
| Binary size | ~150KB + .NET runtime | ~3MB standalone .exe |
| Dependencies | .NET 8 runtime required | None (static linked) |
| Parallelism | `Parallel.ForEach` (ThreadPool) | `std::thread::spawn` |
| Error handling | Exceptions + try/catch | `Result<T>` + `?` operator |
| ClusAPI binding | P/Invoke with `DllImport` | windows-rs FFI |
| WMI access | System.Management (native) | PowerShell bridge |
| JSON report | Manual formatting | `serde_json` (built-in) |
| CLI parsing | Manual args parsing | `clap` derive macros |
| Deployment | Needs .NET on target | Single .exe, xcopy deploy |

## Extending

### Adding a Custom CAU Plugin

Both implementations use WUA via PowerShell remoting. To add custom update
sources (DISM, hotfix files, firmware), modify the `install_updates` method:

```rust
// Rust: Add DISM-based update installation
fn install_via_dism(node: &str, msu_path: &str) -> Result<UpdateInstallResult> {
    let script = format!(
        "Invoke-Command -ComputerName {} -ScriptBlock {{ \
            dism /online /add-package /packagepath:'{}' /norestart /loglevel:4 \
        }}", node, msu_path);
    // ...
}
```

```csharp
// C#: Add DISM-based update installation
UpdateInstallResult InstallViaDism(string node, string msuPath) {
    var script = $"Invoke-Command -ComputerName {node} -ScriptBlock {{ " +
        $"dism /online /add-package /packagepath:'{msuPath}' /norestart /loglevel:4 }}";
    // ...
}
```
