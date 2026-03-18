# Cluster-Aware Updater (Rust) + Win-RPC Agent

Full reimplementation of Windows CAU (Cluster-Aware Updating) in Rust with a
companion gRPC agent for remote node operations.

## Key Features

- **Parallel batching** — update N nodes simultaneously instead of sequential
- **Canary deployments** — test on canary nodes, bake with health monitoring, then roll out to fleet
- **Quorum-safe** — automatic batch size calculation based on cluster quorum math
- **S2D aware** — gates on storage health and validates maintenance mode before each batch
- **gRPC agent remoting** — dedicated win-rpc agent on each node replaces fragile PS remoting
- **Rolling OS upgrade** — in-place OS upgrade via setup.exe with ISO support
- **Persistent state** — checkpoint after each batch, resume/retry-failed on crash
- **Pause/resume** — pause between batches via signal file, CLI, or maintenance window
- **Error classification** — automatic categorization of failures with remediation hints
- **Structured event logging** — JSON-line events alongside human-readable logs
- **Progress API** — localhost HTTP server with SSE for real-time monitoring
- **Per-phase timing** — drain/install/reboot/resume timing breakdown in reports
- **Script hooks** — pre-update, post-update, and pre-reboot scripts via agent RPC
- **Per-KB error visibility** — HResult codes for every update, not just pass/fail
- **JSON reports** — structured output with error classification and OS version tracking

## Architecture

```
┌───────────────────────────────────────────────────────────┐
│                    Orchestrator (rs/)                     │
│  quorum math · batching · canary · state · reporting      │
├───────────────┬───────────────────────────────────────────┤
│  ClusAPI FFI  │         win-rpc gRPC client               │
│  (windows-rs) │         (tonic + connection pool)         │
└───────┬───────┴────────────────┬──────────────────────────┘
        │                        │ gRPC (port 50051)
        ▼                        ▼
   clusapi.dll          ┌──────────────────────────┐
   (drain/resume/       │   Win-RPC Agent (per     │
    enumerate/lock)     │   node, win-rpc/agent)   │
                        ├──────────────────────────┤
                        │  Handlers:               │
                        │   scan/install (WUA COM) │
                        │   reboot · boot_time     │
                        │   os_version · health    │
                        │   storage · maintenance  │
                        │   script_runner          │
                        │   rolling_upgrade        │
                        │   cluster_admin          │
                        │   firewall · bitlocker   │
                        └──────────────────────────┘
```

### Component Breakdown

| Component | How | Notes |
|---|---|---|
| Cluster API (drain/resume/enumerate/lock) | windows-rs FFI to clusapi.dll | Direct Win32 calls, no middleware |
| WUA (update scan/install) | Agent handler via gRPC | WUA COM runs locally on each node |
| S2D health | Agent handler via gRPC | Storage queries routed through agent |
| Remote reboot | Agent handler via gRPC | Boot time verification post-reboot |
| OS version | Agent handler via gRPC | Pre/post update version capture |
| Maintenance validation | Agent handler via gRPC | S2D maintenance mode safety check |
| Script execution | Agent handler via gRPC | Arbitrary scripts with timeout |
| Rolling OS upgrade | Agent handler via gRPC | setup.exe with ISO mount |

## Repository Structure

```
rs/                          Orchestrator binary
├── src/
│   ├── main.rs              Entry point, runtime setup, event bus wiring
│   ├── cli.rs               CLI flags (clap derive)
│   ├── orchestrator.rs      Core update loop: canary → fleet → report
│   ├── cluster.rs           ClusterOps: drain, resume, enumerate, quorum
│   ├── clusapi.rs           Raw Win32 FFI bindings (cfg(windows) gated)
│   ├── lock.rs              Cluster-wide run lock via registry
│   ├── cluster_state.rs     Pre/post cluster snapshot and diff
│   ├── state.rs             Persistent run state, pause/resume, stage tracking
│   ├── types.rs             Shared types (NodeUpdateResult, PhaseResult, RPC args)
│   ├── error.rs             CauError enum
│   ├── error_classifier.rs  Error taxonomy with remediation hints
│   ├── events.rs            Structured event system (EventBus, sinks)
│   ├── progress_server.rs   HTTP progress API (axum, SSE)
│   ├── remote.rs            RemoteNodeOps: typed RPC call wrappers
│   ├── rpc.rs               BlockingRpcClient: sync→async tonic bridge
│   ├── storage.rs           S2D storage health gating
│   ├── wua.rs               WUA update scan/install via agent
│   ├── os_upgrade.rs        Rolling OS upgrade orchestration
│   └── util.rs              parallel_map (OS thread pool)
└── Cargo.toml

win-rpc/                     gRPC agent workspace
├── proto/                   Protobuf definitions (types, rpc_service, health)
├── shared/                  RpcError↔Status mapping, FunctionRegistry, TypedHandler
├── agent/                   Dispatcher, ACL engine, handler implementations
├── client/                  RpcClient with builder, ConnectionPool, RetryPolicy
└── macros/                  #[rpc_handler] proc macro

cs/                          Legacy C# implementation (reference only)
docs/                        Implementation plan and gap analysis
```

## Build & Run

### Rust Orchestrator

```powershell
# Build (on Windows with Failover Clustering feature)
cd rs
cargo build --release

# Basic run
.\target\release\cluster-aware-updater.exe MYCLUSTER --batch-size 4

# Full-featured run
cluster-aware-updater.exe MYCLUSTER `
    --batch-size 8 `
    --canary 2 `
    --bake-time 120 `
    --report report.json `
    --event-log events.jsonl `
    --progress-port 8080 `
    --state-dir C:\cau-state `
    --target-version 20348
```

### Win-RPC Agent

```powershell
# Build agent
cd win-rpc
cargo build --release -p win-rpc-agent

# Run on each cluster node (listens on port 50051)
.\target\release\win-rpc-agent.exe
```

## Update Flow

```
 1. Acquire cluster-wide run lock (prevents concurrent runs)
 2. Enumerate nodes → get all "Up" nodes
 3. Load/create persistent run state (supports --resume / --retry-failed)
 4. Pre-flight: ping all agents (reachability check)
 5. Pre-flight: S2D storage health gate
 6. Pre-flight: scan for applicable updates (skip if none)

CANARY PHASE (if enabled):
  7.  Update canary batch (drain → install → reboot → resume)
  8.  Bake period: monitor canaries for N minutes
      - Check cluster node state every 5 min
      - Check for unexpected reboots and BSODs via agent
  9.  If canary unhealthy → ABORT fleet

FLEET PHASE:
  For each batch of N nodes:
   10. Checkpoint run state to disk
   11. Validate S2D maintenance mode (safe to drain?)
   12. Capture pre-drain cluster state snapshot
   13. Drain all N nodes (parallel, with escalation if --force-drain)
   14. Wait for S2D stabilization post-drain
   15. Capture pre-install OS versions
   16. Run pre-update script hook (if configured)
   17. Install updates / rolling OS upgrade (parallel, with retry)
   18. Run post-update script hook (if configured)
   19. Suspend Bitlocker for VHDX-boot nodes
   20. Run pre-reboot script hook (if configured)
   21. Reboot nodes (parallel, boot-time verified)
   22. Post-reboot stabilization period
   23. Capture post-update OS versions + validate target version
   24. Resume all N nodes (parallel)
   25. Post-resume cluster state diff (detect unexpected changes)
   26. Check pause signal / maintenance window → pause if needed

27. Mark run complete, archive state file
28. Generate report: per-node results, phase timing summary, error classification
29. Release run lock
```

## CLI Options

### Core

| Flag | Default | Description |
|---|---|---|
| `CLUSTER` | (required) | Cluster name (NetBIOS, FQDN, or IP) |
| `--batch-size N` | 4 | Nodes to update simultaneously |
| `--canary N` | 2 | Canary nodes (updated first) |
| `--bake-time N` | 120 | Canary monitoring period (minutes) |
| `--no-canary` | false | Skip canary phase |
| `--node-order A,B,C` | none | Preferred node update order |
| `--max-retries N` | 3 | Max install retry attempts per node |
| `--rpc-port N` | 50051 | Win-RPC agent port on each node |

### Safety & Storage

| Flag | Default | Description |
|---|---|---|
| `--no-storage-check` | false | Skip S2D health gates |
| `--storage-wait-timeout N` | 3600 | Max seconds to wait for healthy storage |
| `--skip-maintenance-check` | false | Skip S2D maintenance mode validation |
| `--force-drain` | false | Allow drain escalation (stop clussvc) |
| `--skip-applicability-check` | false | Skip pre-flight update scan |
| `--skip-reachability-check` | false | Skip agent reachability ping |
| `--quorum-margin N` | 5 | Extra quorum safety margin |
| `--target-version STR` | none | Expected OS build after update |

### Timing

| Flag | Default | Description |
|---|---|---|
| `--drain-timeout N` | 15 | Max drain wait (minutes) |
| `--reboot-timeout N` | 30 | Max reboot wait (minutes) |
| `--stabilization N` | 300 | Post-reboot wait (seconds) |
| `--no-failback` | false | Don't failback roles after resume |

### State & Pause

| Flag | Default | Description |
|---|---|---|
| `--state-dir DIR` | `.` | Directory for state checkpoint files |
| `--resume` | false | Resume from last checkpoint |
| `--retry-failed` | false | Retry only failed nodes from previous run |
| `--pause` | false | Signal a running orchestrator to pause |
| `--maintenance-window-end HH:MM` | none | Auto-pause after this time |
| `--force-unlock` | false | Force-remove a stale run lock |
| `--force-recovery` | false | Resume paused nodes, clear lock, archive state |

### Script Hooks

| Flag | Default | Description |
|---|---|---|
| `--pre-update-script PATH` | none | Script to run before installing updates |
| `--post-update-script PATH` | none | Script to run after installing updates |
| `--pre-reboot-script PATH` | none | Script to run before rebooting |

### Rolling OS Upgrade

| Flag | Default | Description |
|---|---|---|
| `--upgrade-iso PATH` | none | ISO path for in-place OS upgrade |
| `--upgrade-timeout N` | 120 | Per-node upgrade timeout (minutes) |

### Observability

| Flag | Default | Description |
|---|---|---|
| `--report FILE` | none | Write JSON report to file |
| `--event-log FILE` | none | Write structured JSON-line events |
| `--progress-port N` | 0 (disabled) | Expose progress API on localhost |
| `--no-etw` | false | Disable Windows Event Log emission |
| `--wua-query STR` | `IsInstalled=0 AND Type='Software'` | WUA search filter |

### Cluster Role & Firewall

| Flag | Default | Description |
|---|---|---|
| `--create-cau-role` | false | Create CAU cluster resource for HA coordination |
| `--remove-cau-role` | false | Remove existing CAU cluster resource |
| `--configure-firewall` | false | Auto-configure firewall rules on all nodes |

## Progress API

When `--progress-port` is set to a non-zero value, a localhost HTTP server
exposes real-time run progress:

| Endpoint | Method | Description |
|---|---|---|
| `/api/status` | GET | Current run state as JSON (phase, batch, per-node status) |
| `/api/events` | GET | Server-Sent Events stream of structured events |
| `/api/pause` | POST | Set pause signal (stops after current batch) |
| `/api/resume` | POST | Clear pause signal |

## JSON Report

The `--report` flag writes a JSON file with:

```json
{
  "cluster_name": "MYCLUSTER",
  "start_time": "2025-01-15T10:00:00Z",
  "end_time": "2025-01-15T12:30:00Z",
  "duration_secs": 9000.0,
  "total_nodes": 16,
  "succeeded_nodes": 15,
  "failed_nodes": 1,
  "skipped_nodes": 0,
  "node_results": [
    {
      "node_name": "NODE1",
      "drain_succeeded": true,
      "update_succeeded": true,
      "reboot_succeeded": true,
      "resume_succeeded": true,
      "updates": [{ "kb_id": "KB5034567", "result_code": "Succeeded", "hresult": 0 }],
      "duration_secs": 450.0,
      "attempts": 1,
      "os_version_before": "10.0.20348",
      "os_version_after": "10.0.20349",
      "phases": [
        { "phase": "drain", "duration_secs": 45.3, "succeeded": true },
        { "phase": "install", "duration_secs": 120.7, "succeeded": true },
        { "phase": "reboot", "duration_secs": 90.5, "succeeded": true },
        { "phase": "resume", "duration_secs": 15.2, "succeeded": true }
      ],
      "error_category": null,
      "remediation": null
    }
  ]
}
```

## Event Log

The `--event-log` flag writes one JSON object per line (JSON-lines format):

```json
{"timestamp":"2025-01-15T10:00:00Z","run_id":"cau-abc123","level":"info","category":"run.started","node":null,"message":"CAU run started","data":{"cluster":"MYCLUSTER","total_nodes":16}}
{"timestamp":"2025-01-15T10:00:05Z","run_id":"cau-abc123","level":"info","category":"node.drain_started","node":"NODE1","message":"Draining NODE1","data":{}}
```

Event categories: `run.started`, `run.completed`, `run.paused`, `run.force_recovery`,
`run.role_moved`, `batch.started`, `batch.completed`, `node.drain_started`,
`node.drain_completed`, `node.install_started`, `node.install_completed`,
`node.reboot_started`, `node.reboot_completed`, `node.resume_started`,
`node.resume_completed`, `node.stage_changed`, `storage.check`,
`preflight.reachability`, `canary.bake_started`, `canary.bake_completed`, `error`

Events are also written to the Windows Event Log (Event Source: `ClusterAwareUpdater`,
Event IDs: 1001/1002/1003) unless `--no-etw` is specified.

## Authentication & Security

The win-rpc agent uses **gRPC over HTTP/2** with optional **mTLS** for transport security:

### Recommended Setup (mTLS)

1. Generate a CA certificate (or use your domain CA)
2. Issue server certs for each cluster node
3. Issue a client cert for the orchestrator
4. Configure `agent.toml` on each node:
   ```toml
   [tls]
   cert_path = "C:\\certs\\server.pem"
   key_path = "C:\\certs\\server-key.pem"
   ca_cert_path = "C:\\certs\\ca.pem"
   require_client_cert = true
   ```

### Service Account

The win-rpc agent should run as a domain service account with:
- Local administrator privileges on each cluster node
- Read access to WSUS/Microsoft Update
- Cluster operator permissions (for storage queries)

Install as a service: `win-rpc-agent.exe --install`
(The agent auto-configures a firewall rule for port 50051 on startup.)

### ACL Rules

Function-level access control is configured via `agent.toml`:
```toml
[acl]
enabled = true

[[acl.rules]]
principal = "DOMAIN\\ClusterAdmins"
functions = ["*"]
allow = true
```

## CAU Cluster Role

For high-availability coordination, create a CAU cluster resource:

```powershell
cluster-aware-updater.exe MYCLUSTER --create-cau-role
```

This creates a `ClusterAwareUpdating` group ensuring only one node runs updates.
The orchestrator checks role ownership at startup and between batches.

Remove the role: `cluster-aware-updater.exe MYCLUSTER --remove-cau-role`

## Recovery

If a run crashes or gets stuck:

```powershell
# Resume paused nodes, clear locks, archive state
cluster-aware-updater.exe MYCLUSTER --force-recovery

# Or just clear the lock
cluster-aware-updater.exe MYCLUSTER --force-unlock
```

## Time Savings vs Built-in CAU

| Cluster | Built-in CAU | This tool (batch=8) | Speedup |
|---|---|---|---|
| 16 nodes, non-S2D | ~8 hours | ~1 hour | 8x |
| 32 nodes, non-S2D | ~16 hours | ~2 hours | 8x |
| 64 nodes, non-S2D | ~32 hours | ~4 hours | 8x |
| 16 nodes, S2D 3-way | ~8 hours | ~2 hours | 4x |
| 64 nodes, S2D 3-way | ~32 hours | ~8 hours | 4x |

(Assumes ~30 min per node for download + install + reboot)

## Requirements

- Windows Server 2016+ with Failover Clustering feature installed
- Win-RPC agent running on all cluster nodes (port 50051)
- Domain account with local admin on all cluster nodes
- WSUS or Microsoft Update accessible from nodes
- For S2D health checks: Storage Spaces Direct configured
- Rust toolchain for building (or pre-built binaries)
