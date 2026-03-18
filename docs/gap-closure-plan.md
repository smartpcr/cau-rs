# Gap Closure Plan: Full Production Parity

Remaining gaps after Phases 1–4 of `implementation-plan.md` (which closed 25 of 30 gaps).
Cross-referenced with live code audit on 2026-03-17.

---

## Current Status

| Gap # | Feature | Status | Notes |
|-------|---------|--------|-------|
| 9 | Rolling OS upgrade (ISO) | ✅ CLOSED | os_upgrade.rs, rolling_upgrade handler |
| 13 | Pre/post update scripts | ✅ CLOSED | script_runner handler, orchestrator hooks |
| 14 | Applicability check | ✅ CLOSED | Pre-flight scan in orchestrator |
| 15 | Version validation | ✅ CLOSED | os_version handler, target-version CLI |
| 20 | Storage maintenance validation | ✅ CLOSED | maintenance handler, Phase 0 |
| 21-24 | Cluster state snapshot/diff | ✅ CLOSED | cluster_state.rs |
| 25 | Multi-stage drain | ✅ CLOSED | 4-stage escalation in cluster.rs |
| 28 | S2D wait timeout | ✅ CLOSED | --storage-wait-timeout CLI |
| 31 | Storage scale unit validation | ✅ CLOSED | Agent maintenance.rs uses MSFT_StorageScaleUnit |
| 34 | Error classification | ✅ CLOSED | error_classifier.rs |
| 36 | Concurrent run prevention | ✅ CLOSED | lock.rs with cluster registry |
| 39 | Reboot confirmation | ✅ CLOSED | Boot time pre/post comparison |
| 42 | Single-node cluster | ✅ CLOSED | update_single_node() fast path |
| 48 | Stage progress tracking | ✅ CLOSED | 14 stages in state.rs |
| 56 | Cluster functional level | ✅ CLOSED | Post-upgrade step |
| 57 | Storage pool update | ✅ CLOSED | Post-upgrade step |
| 58 | Bitlocker suspend | ✅ CLOSED | VHDX boot detection + suspend |
| 59 | Pause/resume | ✅ CLOSED | Signal file + maintenance window |
| 60/61 | Persistent state | ✅ CLOSED | RunState checkpoint + resume |
| **33** | **ForceRecovery** | **✅ CLOSED** | rs/src/orchestrator.rs force_recovery() |
| **37** | **Role move detection** | **✅ CLOSED** | Batch loop role ownership check |
| **45** | **ETW events** | **✅ CLOSED** | rs/src/etw.rs EtwEventSink |
| **50** | **ECE integration** | **N/A** | Rust tool is standalone CLI |
| **51** | **AD/CredSSP** | **✅ CLOSED** | mTLS is the auth story; documented |
| **52** | **Firewall auto-setup** | **✅ CLOSED** | Agent auto-configures on startup + --configure-firewall |
| **53** | **CAU cluster role** | **✅ CLOSED** | rs/src/cau_role.rs --create/remove-cau-role |

---

## Remaining Work

### 5.1 ForceRecovery Mode (Gap #33)

**What**: Recover from a crashed or stuck CAU run. Resume paused nodes, clear stale locks, reset corrupted state.

**Where**: `rs/src/orchestrator.rs`, `rs/src/cluster.rs`

**Design**:
- `--force-recovery` CLI flag triggers recovery mode instead of normal update
- Enumerates all nodes, resumes any that are stuck in Paused/Drain state
- Clears stale run lock
- Archives corrupted state file
- Exits after recovery (does not start a new update run)

**Tasks**:
- [x] Add `--force-recovery` CLI flag in `rs/src/cli.rs`
- [x] Implement `CauOrchestrator::force_recovery()` method in orchestrator.rs
- [x] Enumerate all cluster nodes via ClusAPI
- [x] For each node in Paused state: call `resume_node()` to bring it back online
- [x] Log each resumed node with reason
- [x] Clear stale run lock via `RunLock::force_unlock()`
- [x] Archive any existing state file (rename with `.recovered` suffix)
- [x] Emit `run.force_recovery` event via EventBus
- [x] Wire `--force-recovery` flag in main.rs to call recovery instead of run()
- [x] Handle resume failures gracefully (log error, continue with other nodes)

### 5.2 ETW Event Tracing (Gap #45)

**What**: Emit events to Windows Event Log alongside existing JSON-line events.

**Where**: New `rs/src/etw.rs`, modify `rs/src/events.rs`

**Design**:
- Register a Windows Event Log source "ClusterAwareUpdater"
- Write Info/Warning/Error events using `ReportEventW`
- Two ETW event IDs: 1001 (CAU run started/completed), 1002 (node update result)
- Implement as a new `EventSink` plugged into existing `EventBus`

**Tasks**:
- [x] Create `rs/src/etw.rs` with `EtwEventSink` struct
- [x] Implement Windows Event Log source registration via `RegisterEventSourceW`
- [x] Implement `EventSink` trait for `EtwEventSink` — maps `CauEvent` to `ReportEventW` calls
- [x] Map `EventLevel` to Windows event types (EVENTLOG_INFORMATION_TYPE, WARNING, ERROR)
- [x] Define event IDs: 1001 = run lifecycle, 1002 = node result, 1003 = error
- [x] Add `#[cfg(windows)]` gate; non-Windows returns no-op sink
- [x] Register `EtwEventSink` in EventBus during startup (always-on when on Windows)
- [x] Add `--no-etw` CLI flag to disable ETW emission
- [x] Deregister event source on clean shutdown via `DeregisterEventSource`

### 5.3 Firewall Auto-Setup in Pre-Flight (Gap #52)

**What**: Optionally configure firewall rules on all nodes during pre-flight, before reachability check.

**Where**: `rs/src/orchestrator.rs`

**Design**:
- New `--configure-firewall` CLI flag (opt-in, not default)
- Before reachability ping: call `system.configure_firewall` on each node
- Requires at least one node to be reachable to bootstrap (chicken-and-egg)
- Alternative: auto-configure firewall when agent is installed (agent startup)

**Tasks**:
- [x] Add `--configure-firewall` CLI flag in `rs/src/cli.rs`
- [x] Add auto-firewall setup step in agent startup (`main.rs` / `service.rs`)
- [x] Agent self-configures firewall rule on startup (port from config)
- [x] Log firewall rule creation/verification at agent startup

### 5.4 CAU Cluster Role Management (Gap #53)

**What**: Manage CAU as a cluster resource for high availability and coordination.

**Where**: `rs/src/clusapi.rs`, new `rs/src/cau_role.rs`

**Design**:
- Create a "CAU" cluster resource type and resource
- Resource provides: single-writer coordination, failover, discoverability
- Alternative approach: use existing RunLock (cluster registry) which already provides exclusion
- This gap is **lower priority** since the standalone CLI + RunLock already prevents conflicts

**Tasks**:
- [x] Add ClusAPI bindings for `CreateClusterResourceType`, `CreateClusterResource`
- [x] Add ClusAPI bindings for `OnlineClusterResource`, `OfflineClusterResource`
- [x] Implement `CauRole::ensure_exists()` — creates CAU resource type + resource if not present
- [x] Implement `CauRole::get_owner()` — returns current owner node of CAU resource
- [x] Implement `CauRole::is_local()` — checks if CAU resource is owned by this node
- [x] Integrate role check at orchestrator startup: if role exists but not local, error with message
- [x] Add `--create-cau-role` CLI flag (one-time setup)
- [x] Add `--remove-cau-role` CLI flag (cleanup)

### 5.5 Orchestrator Role Move Detection (Gap #37)

**What**: Detect if the CAU role fails over to another node during a run.

**Where**: `rs/src/orchestrator.rs`

**Design**:
- Only applicable if CAU cluster role exists (Gap #53)
- Periodic heartbeat: check CAU role ownership every 30s during batch operations
- If role moved away: graceful abort (save state, don't resume nodes — new owner will handle)
- Without CAU role: skip this check (standalone CLI mode)

**Tasks**:
- [x] Add periodic role ownership check in orchestrator batch loop (depends on 5.4)
- [x] On role move detected: set abort flag, save checkpoint, log warning
- [x] Remaining nodes left in current state (new orchestrator instance will resume)
- [x] Add `role_move_detected` field to RunState for crash recovery context

### 5.6 AD/CredSSP Authentication (Gap #51)

**What**: Support Windows domain authentication for gRPC connections.

**Where**: `win-rpc/client/`, `win-rpc/agent/`

**Design**:
- Current auth: mTLS (certificate-based) — already plumbed in client/agent
- Additional: Windows Negotiate (Kerberos/NTLM) via SSPI
- Alternative: rely on Windows service account + network auth (agent runs as domain service account)
- **Decision**: mTLS is sufficient for production. AD integration is for convenience only.

**Tasks**:
- [x] Document recommended auth setup in README (mTLS with domain CA)
- [x] Add agent service account configuration guide
- [x] Consider SSPI/Negotiate integration as future work (complex, low priority)

---

## Implementation Priority

```
5.1  ForceRecovery mode         ████░░░░░░  (medium, high value for ops)
5.2  ETW event tracing          ███░░░░░░░  (medium, Windows integration)
5.3  Firewall auto-setup        █░░░░░░░░░  (small, agent-side change)
5.4  CAU cluster role mgmt      █████░░░░░  (large, lower priority)
5.5  Role move detection        ██░░░░░░░░  (small, depends on 5.4)
5.6  AD/CredSSP                 █░░░░░░░░░  (docs only, mTLS is sufficient)
```

**Excluded from scope**:
- Gap #50 (ECE integration) — fundamentally different architecture; Rust tool is standalone CLI
- Integration tests requiring Windows cluster — tracked in existing plan, run manually

---

## Files to Create/Modify

```
NEW:
  rs/src/etw.rs               ETW event sink (5.2)
  rs/src/cau_role.rs           CAU cluster role management (5.4)

MODIFY:
  rs/src/cli.rs                --force-recovery, --no-etw, --configure-firewall, --create/remove-cau-role
  rs/src/main.rs               Wire force-recovery mode, ETW sink registration
  rs/src/orchestrator.rs       force_recovery() method, role move heartbeat
  rs/src/events.rs             Register EtwEventSink
  win-rpc/agent/src/main.rs    Auto-configure firewall on startup
  win-rpc/agent/src/service.rs Auto-configure firewall on service start
  docs/implementation-gap.md   Update status column
```
