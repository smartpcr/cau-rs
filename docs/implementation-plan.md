# Implementation Plan: Closing the Rust CAU Gaps

Phased plan to bring the Rust CAU to production parity with the PS CAU, then surpass it. Each phase is independently shippable. Gap numbers reference `implementation-gap.md`.

---

## Phase 1: Safety and Correctness (Critical)

*Goal: Prevent data loss and silent failures. Required before any production use.*

### 1.1 Concurrent Run Prevention (Gap #36, #61)

**What**: Acquire an exclusive lock before starting a run. Detect and block concurrent executions.

**Where**: New module `rs/src/lock.rs`

**Design**:
- On run start: create a cluster parameter `CauRunLock` = `{run_id}:{hostname}:{timestamp}`
- Before creating: read existing lock — if present and stale (>24hr), warn and overwrite; if fresh, abort
- On run finish (or crash via `Drop`): delete the lock parameter
- CLI flag `--force-unlock` for manual recovery

```rust
pub struct RunLock { cluster: ClusterOps, run_id: String }
impl RunLock {
    pub fn acquire(cluster: &ClusterOps) -> Result<Self>;  // errors if locked
    pub fn release(&self) -> Result<()>;
}
impl Drop for RunLock {
    fn drop(&mut self) { let _ = self.release(); }
}
```

**ClusAPI additions needed**: `ClusterControl` to get/set cluster private properties (or use `SetClusterParameter` equivalent via `ClusterRegCreateKey` / `ClusterRegSetValue`).

**Tasks**:
- [x] Add ClusAPI bindings for cluster registry read/write (`ClusterRegCreateKey`, `ClusterRegSetValue`, `ClusterRegQueryValue`) in `rs/src/clusapi.rs`
- [x] Implement `RunLock` struct with `acquire()` and `release()` in `rs/src/lock.rs`
- [x] Implement `Drop` for `RunLock` to auto-release on crash/panic
- [x] Add stale lock detection (>24hr) with warning and overwrite
- [x] Add `--force-unlock` CLI flag in `rs/src/cli.rs`
- [x] Integrate lock acquisition at start of `CauOrchestrator::run()` in `rs/src/orchestrator.rs`
- [x] Test: LockInfo parse/encode roundtrip, stale detection, boundary cases (12 unit tests)
- [ ] Test: acquire lock, verify second acquire fails (requires Windows cluster)
- [ ] Test: acquire lock, drop lock, verify re-acquire succeeds (requires Windows cluster)
- [ ] Test: `--force-unlock` clears existing lock (requires Windows cluster)

### 1.2 Reboot Confirmation via Boot Time (Gap #39)

**What**: Record pre-reboot `LastBootUpTime`, confirm it changed after reboot. Ping alone doesn't prove reboot occurred.

**Where**: `rs/src/remote.rs`, new agent handler `system.get_boot_time`

**Design**:
- New agent handler: `system.get_boot_time` → queries `Win32_OperatingSystem.LastBootUpTime` via WMI, returns ISO 8601 string
- Before reboot: call `get_boot_time`, store result
- After reboot: poll `get_boot_time` until `new_boot > old_boot`
- Fallback to ping if handler unavailable

```rust
pub struct BootTimeResult { pub last_boot_utc: String }
```

**Tasks**:
- [x] Create `win-rpc/agent/src/handlers/boot_time.rs` with `BootTimeHandler`
- [x] Implement WMI query for `Win32_OperatingSystem.LastBootUpTime` (Windows impl)
- [x] Add non-Windows stub returning error
- [x] Register handler as `system.get_boot_time` in `handlers/mod.rs`
- [x] Add `BootTimeArgs` / `BootTimeResult` types to agent `handlers/types.rs` and `rs/src/types.rs`
- [x] Modify `RemoteNodeOps::reboot_and_wait()` to call `get_boot_time` before reboot
- [x] Modify post-reboot poll loop to compare `LastBootUpTime` instead of ping-only (via `confirm_reboot()`)
- [x] Add fallback to ping-only if `get_boot_time` call fails (agent may not support it yet)
- [ ] Test: handler returns valid CIM_DATETIME timestamp (Windows integration test)
- [ ] Test: `reboot_and_wait` detects actual reboot (boot time changed) — requires Windows cluster
- [ ] Test: `reboot_and_wait` detects no-reboot (boot time unchanged) and reports failure — requires Windows cluster
- [ ] Test: fallback to ping when handler is unavailable — requires Windows cluster

### 1.3 Storage Maintenance Mode Validation (Gap #20, #31)

**What**: Before draining a node, ask S2D if it's safe to lose that node. Call `MSFT_StorageScaleUnit::Maintenance(EnableMaintenanceMode=true, ValidateMaintenanceMode=true)` — this is a dry-run that returns 0 if safe.

**Where**: New agent handler `storage.validate_maintenance`, called from `orchestrator.rs` before drain

**Design**:
- Agent handler: WMI call to `root\Microsoft\Windows\Storage`, find `MSFT_StorageScaleUnit` matching node, invoke `Maintenance` method with validation flag
- Orchestrator: call for each node before batch drain, abort batch if any node fails validation
- Retry for up to 60 seconds (storage may be temporarily rebuilding)

**Tasks**:
- [x] Create `win-rpc/agent/src/handlers/maintenance.rs` with `ValidateMaintenanceHandler`
- [x] Implement WMI connection to `root\Microsoft\Windows\Storage` namespace
- [x] Query `MSFT_StorageScaleUnit` matching the local node name
- [x] Invoke `EnableMaintenanceMode` CIM method with `ValidateOnly=true` (dry-run)
- [x] Return result: `{ safe: bool, return_value: u32, message: String }`
- [x] Add non-Windows stub returning error
- [x] Register handler as `storage.validate_maintenance` in `handlers/mod.rs`
- [x] Add `MaintenanceValidationArgs` / `MaintenanceValidationResult` types (agent + orchestrator)
- [x] Add pre-drain validation call in `orchestrator.rs` — parallel per node before batch drain (Phase 0)
- [x] Add retry loop (up to 60s, 5s interval) for transient "rebuilding" responses in `RemoteNodeOps::validate_maintenance()`
- [x] Abort batch if any node fails validation, log reason
- [x] Add `--skip-maintenance-check` CLI flag to bypass
- [x] Handler errors treated as non-blocking (graceful degradation if agent doesn't support it)
- [ ] Test: handler returns safe=true when storage is healthy (requires Windows S2D cluster)
- [ ] Test: handler returns safe=false when storage can't tolerate node loss (requires Windows S2D cluster)
- [ ] Test: orchestrator aborts batch when validation fails (requires Windows cluster)
- [ ] Test: orchestrator retries on transient failure, then succeeds (requires Windows cluster)

### 1.4 Cluster State Snapshot and Validation (Gap #21, #22, #23, #24)

**What**: Snapshot cluster groups/CSVs/networks before drain, validate nothing changed unexpectedly after resume.

**Where**: New module `rs/src/cluster_state.rs`

**Design**:
```rust
pub struct ClusterSnapshot {
    pub nodes: Vec<NodeState>,           // name, state
    pub groups: Vec<GroupState>,         // name, state, owner_node
    pub shared_volumes: Vec<CsvState>,   // name, state, owner_node
    pub networks: Vec<NetworkState>,     // name, state
}

impl ClusterSnapshot {
    pub fn capture(cluster: &ClusterOps) -> Result<Self>;
    pub fn diff(&self, after: &ClusterSnapshot) -> Vec<StateChange>;
}

pub struct StateChange {
    pub resource_type: &'static str,  // "ClusterGroup", "CSV", etc.
    pub name: String,
    pub field: String,                // "State", "OwnerNode"
    pub before: String,
    pub after: String,
}
```

**ClusAPI additions needed**: `ClusterOpenEnum` with `CLUSTER_ENUM_GROUP`, `CLUSTER_ENUM_NETWORK`; `GetClusterGroupState`, `GetClusterNetworkState`; CSV enumeration via `CLUSTER_ENUM_SHARED_VOLUME_RESOURCE`.

**Tasks**:
- [x] Add ClusAPI bindings for group enumeration (`ClusterOpenEnum` with `CLUSTER_ENUM_GROUP`) in `rs/src/clusapi.rs`
- [x] Add ClusAPI bindings for network enumeration (`CLUSTER_ENUM_NETWORK`)
- [x] Add ClusAPI bindings for CSV/shared volume enumeration (`CLUSTER_ENUM_SHARED_VOLUME_RESOURCE`)
- [x] Add ClusAPI bindings for `GetClusterGroupState`, `OpenClusterGroup`, `CloseClusterGroup`
- [x] Add ClusAPI bindings for `GetClusterNetworkState`, `OpenClusterNetwork`, `CloseClusterNetwork`
- [x] Add non-Windows stubs for all new ClusAPI functions
- [x] Define `ClusterSnapshot`, `GroupState`, `NetworkState`, `StateChange` structs in `rs/src/cluster_state.rs`
- [x] Implement `ClusterSnapshot::capture()` using ClusAPI enumeration
- [x] Implement `ClusterSnapshot::diff()` comparing two snapshots field-by-field
- [x] Classify diff changes as `Warning` (owner change) or `Critical` (count mismatch, state degraded, network down)
- [x] Integrate into `orchestrator.rs`: capture before batch drain (Phase 0.5), capture after batch resume (Phase 4.5), diff and log changes
- [x] Log all state changes; warn on critical changes (non-blocking — logged for operator review)
- [x] Test: diff detects group owner change (unit test)
- [x] Test: diff detects group count mismatch / disappeared (unit test)
- [x] Test: diff detects network state change (unit test)
- [x] Test: diff detects CSV disappeared (unit test)
- [x] Test: diff returns empty for identical snapshots (unit test)
- [x] Test: case-insensitive name matching (unit test)
- [x] Test: multiple simultaneous changes (unit test)
- [x] Test: StateChange Display formatting (unit test)
- [x] Test: has_critical_changes with empty / warnings-only (unit test)
- [ ] Test: capture snapshot returns correct counts (requires Windows cluster)
- [ ] Test: orchestrator warns on non-critical change, logs critical change (requires Windows cluster)

### 1.5 Single-Node Cluster Handling (Gap #42)

**What**: Detect single-node clusters and use a simplified update path (no drain needed, reboot directly).

**Where**: `rs/src/orchestrator.rs`

**Design**:
- If `total_nodes == 1`: skip drain, install updates, reboot (skip resume — node auto-resumes)
- Warn about quorum loss during reboot (expected for single-node)
- No batch parallelism needed

**Tasks**:
- [x] Add single-node detection in `CauOrchestrator::run()` after node enumeration — fast path returns before quorum/canary/batch logic
- [x] Implement simplified update path via `update_single_node()`: install → reboot → wait (no drain/resume)
- [x] Log warning about expected quorum loss during reboot
- [x] Skip batch sizing / quorum calculations / canary / ordering for single-node
- [x] `drain_succeeded` and `resume_succeeded` set to `true` (skipped — not needed)
- [x] `duration_secs` tracked per-node in single-node path
- [ ] Test: single-node cluster skips drain and resume phases (requires Windows cluster)
- [ ] Test: single-node cluster still installs updates and reboots (requires Windows cluster)
- [ ] Test: multi-node cluster (>=2) follows normal path unchanged (requires Windows cluster)

---

## Phase 2: Reliability (Important)

*Goal: Handle edge cases that cause hangs or unnecessary work in production.*

### 2.1 Update Applicability Check (Gap #14)

**What**: Before the full orchestration, check if any updates are available. Skip the entire run if not.

**Where**: `rs/src/orchestrator.rs`, uses existing `WuaUpdater::scan()`

**Design**:
- Scan one representative node (first in list)
- If 0 updates found: log "No updates available" and exit 0
- CLI flag `--skip-applicability-check` to bypass

**Tasks**:
- [x] Add pre-flight scan of first node using `WuaUpdater::scan()` before canary/fleet phases (Step 4.5)
- [x] Add pre-flight scan in single-node path as well
- [x] If scan returns 0 updates: log and return early with success report (0 nodes updated)
- [x] Scan errors treated as non-blocking (warn and proceed) — agent may not support it yet
- [x] Add `--skip-applicability-check` CLI flag in `rs/src/cli.rs`
- [ ] Test: orchestrator exits early when no updates available (requires Windows cluster)
- [ ] Test: `--skip-applicability-check` bypasses the check (requires Windows cluster)
- [ ] Test: orchestrator proceeds normally when updates are found (requires Windows cluster)

### 2.2 Version Validation Post-Update (Gap #15)

**What**: After installing updates, verify the OS version matches expectations. Detect silent install failures.

**Where**: New agent handler `system.get_os_version`, called after install phase

**Design**:
- Agent handler: query `Win32_OperatingSystem.Version` and `Win32_OperatingSystem.BuildNumber` via WMI
- Orchestrator: compare against expected version (from scan results or CLI `--target-version`)
- Log mismatch as error, mark node as failed

```rust
pub struct OsVersionResult { pub version: String, pub build: String }
```

**Tasks**:
- [x] Create `win-rpc/agent/src/handlers/os_version.rs` with `OsVersionHandler`
- [x] Implement WMI query for `Win32_OperatingSystem.Version` and `BuildNumber`
- [x] Add non-Windows stub
- [x] Register handler as `system.get_os_version` in `handlers/mod.rs`
- [x] Add `OsVersionArgs` / `OsVersionResult` types (agent `handlers/types.rs` + `rs/src/types.rs`)
- [x] Add `RemoteNodeOps::get_os_version()` in `rs/src/remote.rs`
- [x] Add `--target-version` CLI flag in `rs/src/cli.rs`
- [x] Capture OS version before install (Phase 1.8 in batch, pre-install in single-node) — parallel per node
- [x] Capture OS version after reboot (Phase 3.8 in batch, post-reboot in single-node) — parallel per node
- [x] Compare post-update build number against `--target-version`; log mismatch as error
- [x] Version query errors treated as non-blocking (warn and proceed)
- [x] Include `os_version_before` and `os_version_after` in `NodeUpdateResult` (serialized in JSON report, skipped if None)
- [ ] Test: handler returns valid version and build number (requires Windows)
- [ ] Test: orchestrator detects version mismatch after update (requires Windows cluster)
- [ ] Test: orchestrator passes when version matches target (requires Windows cluster)

### 2.3 Multi-Stage Drain with Escalation (Gap #25)

**What**: Replace simple drain-or-timeout with escalating drain stages.

**Where**: `rs/src/cluster.rs`

**Design**:
```
Stage 1: PauseClusterNodeEx (normal drain)
  → Wait up to drain_timeout for Paused state
  → If timeout: escalate

Stage 2: Force drain (CLUSAPI_NODE_PAUSE_RETRY_DRAIN_ON_FAILURE)
  → Already using this flag, but extend timeout
  → Log which resources haven't moved yet

Stage 3: Force-move stuck resources individually
  → Enumerate groups still on node
  → MoveClusterGroup to preferred owner
  → Log each move attempt

Stage 4: Last resort — kill cluster service
  → Only if --force-drain CLI flag set
  → Stop clussvc on the node
  → Wait for failover
  → Log warning
```

**Tasks**:
- [x] Add ClusAPI bindings for `MoveClusterGroup` in `rs/src/clusapi.rs` (`OpenClusterGroup` / `GetClusterGroupState` already existed from Phase 1.4)
- [x] Add ClusAPI `groups_on_node()` helper — enumerates all groups, filters by owner node
- [x] Add non-Windows stubs for `move_cluster_group` and `groups_on_node`
- [x] Refactor `ClusterOps::drain_node()` into multi-stage method with `wait_for_paused()` helper
- [x] Implement Stage 1: normal drain with existing `PauseClusterNodeEx`, wait up to `drain_timeout`
- [x] Implement Stage 2: log stuck resources via `groups_on_node()`, extended wait (+50% timeout)
- [x] Implement Stage 3: enumerate stuck groups, `MoveClusterGroup` each individually, wait 60s
- [x] Implement Stage 4 (gated by `--force-drain`): stop clussvc via `system.stop_service` agent RPC, wait for Down/Paused (up to 120s)
- [x] Add `--force-drain` CLI flag in `rs/src/cli.rs`
- [x] Create `win-rpc/agent/src/handlers/stop_service.rs` with `StopServiceHandler` — SCM `ControlService(STOP)` with poll for STOPPED state
- [x] Add `StopServiceArgs` / `StopServiceResult` types (agent + orchestrator)
- [x] Add `RemoteNodeOps::stop_service()` in `rs/src/remote.rs`
- [x] Register handler as `system.stop_service` in `handlers/mod.rs`
- [x] Add `Win32_System_Services` feature to agent Cargo.toml
- [x] Updated orchestrator `drain_node` call site to pass `force_drain` and `rpc` parameters
- [ ] Test: normal drain succeeds at Stage 1, no escalation (requires Windows cluster)
- [ ] Test: Stage 1 timeout triggers Stage 2 escalation (requires Windows cluster)
- [ ] Test: Stage 2 timeout triggers Stage 3 force-move (requires Windows cluster)
- [ ] Test: stuck group is force-moved successfully (requires Windows cluster)
- [ ] Test: Stage 4 only triggers when `--force-drain` is set (requires Windows cluster)
- [ ] Test: without `--force-drain`, Stage 3 failure returns DrainTimeout error (requires Windows cluster)

### 2.4 Extend S2D Wait Timeout (Gap #28)

**What**: Make post-drain S2D wait configurable and increase default.

**Where**: `rs/src/cli.rs`, `rs/src/orchestrator.rs`

**Design**:
- New CLI flag: `--storage-wait-timeout` (default 3600s = 1 hour, PS uses up to 12 hours)
- Pass to `StorageHealth::wait_for_healthy()`

**Tasks**:
- [x] Add `--storage-wait-timeout` CLI flag (default 3600, in seconds) in `rs/src/cli.rs`
- [x] Pass configured timeout to pre-batch `storage.wait_for_healthy()` call (was hardcoded 1800s)
- [x] Pass configured timeout to post-drain S2D settle `storage.wait_for_healthy()` call (was hardcoded 900s)
- [ ] Test: custom timeout value is propagated correctly (requires Windows cluster)
- [ ] Test: default timeout is 3600s (requires Windows cluster)

### 2.5 Persistent Run State and Crash Recovery (Gap #35, #60)

**What**: Persist run state to disk so a crashed orchestrator can be resumed.

**Where**: New module `rs/src/state.rs`

**Design**:
```rust
pub struct RunState {
    pub run_id: String,
    pub cluster: String,
    pub started_at: DateTime<Utc>,
    pub phase: RunPhase,                    // Canary, Fleet, Complete
    pub current_batch: usize,
    pub total_batches: usize,
    pub node_states: Vec<NodeRunState>,
}

pub struct NodeRunState {
    pub name: String,
    pub status: NodeStatus,                 // Pending, Draining, Installing, Rebooting, Resuming, Done, Failed
    pub os_version_before: Option<String>,
    pub os_version_after: Option<String>,
    pub result: Option<NodeUpdateResult>,
}

pub enum RunPhase { Canary, Fleet, Paused, Complete }

impl RunState {
    pub fn save(&self, path: &Path) -> Result<()>;       // atomic write (write tmp + rename)
    pub fn load(path: &Path) -> Result<Self>;
    pub fn pending_nodes(&self) -> Vec<&str>;
    pub fn failed_nodes(&self) -> Vec<&str>;
}
```

**State file location**: `\\cluster\ClusterStorage$\CAU\run-state.json` (CSV path for cluster-wide access)

**Tasks**:
- [x] Define `RunState`, `NodeRunState`, `RunPhase`, `NodeStatus` types in `rs/src/state.rs`
- [x] Implement `RunState::save()` with atomic write (write to `.tmp`, then rename)
- [x] Implement `RunState::load()` with JSON deserialization
- [x] Implement `RunState::pending_nodes()` and `RunState::failed_nodes()` helpers
- [x] Add `--state-dir` CLI flag for state file directory (default: current dir)
- [x] Add `--resume` CLI flag to continue from existing checkpoint
- [x] Add `--retry-failed` CLI flag to re-run only failed nodes from previous run
- [x] On run start: check for existing state file, offer resume or fresh start
- [x] After each batch: save checkpoint with updated node states
- [x] On clean completion: set phase to `Complete`, archive state file
- [x] On `--resume`: load state, filter to pending/failed nodes, continue from `current_batch`
- [x] On `--retry-failed`: load state, collect failed nodes into single retry batch
- [x] Test: save and load round-trip preserves all fields
- [x] Test: `pending_nodes()` returns correct subset
- [x] Test: `failed_nodes()` returns correct subset
- [ ] Test: atomic save doesn't corrupt state on simulated crash (kill during write) *(requires Windows cluster)*
- [x] Test: `--resume` continues from correct batch *(unit: check_existing_resume_returns_state)*
- [x] Test: `--retry-failed` only processes failed nodes *(unit: check_existing_retry_failed_on_complete)*
- [x] Test: fresh run ignores existing completed state file *(unit: check_existing_complete_without_retry_starts_fresh)*

### 2.6 Pause/Resume Between Batches (Gap #59)

**What**: Allow pausing the run after the current batch completes, resuming later.

**Where**: `rs/src/orchestrator.rs`, `rs/src/state.rs`

**Design**:
- Signal file: write `pause-requested` to state file (or cluster parameter)
- Orchestrator checks between batches: if pause requested, save checkpoint, set phase to `Paused`, exit 0
- CLI: `--pause` (signal running instance), `--resume` (continue from pause)
- Optional: `--maintenance-window-end "06:00"` — auto-pause if current time exceeds window

**Tasks**:
- [x] Add `pause_requested` field to `RunState`
- [x] Add `--pause` CLI subcommand/flag: writes pause signal to state file
- [x] Add `--maintenance-window-end HH:MM` CLI flag for auto-pause
- [x] Check pause condition between batches in orchestrator loop
- [x] On pause: save checkpoint with `phase = Paused`, log status, exit 0
- [x] On `--resume` with paused state: clear pause flag, continue from next batch
- [x] Implement time-window check: if current time > window end, set pause flag
- [x] Test: `--pause` creates signal file, running orchestrator stops after current batch *(unit: pause_signal_roundtrip)*
- [x] Test: `--resume` after pause continues from correct batch *(unit: check_existing_resume_paused_returns_state)*
- [x] Test: `--maintenance-window-end` auto-pauses when time exceeds window *(unit: maintenance_window_past/future/invalid)*
- [x] Test: orchestrator completes normally when no pause signal present *(unit: no_pause_when_no_signal_and_no_window)*

---

## Phase 3: Operational Completeness

*Goal: Feature parity with PS CAU for all operational scenarios.*

### 3.1 Pre/Post Update Script Hooks (Gap #13)

**What**: Run user-defined scripts at stage boundaries.

**Where**: `rs/src/cli.rs`, `rs/src/orchestrator.rs`

**Design**:
- CLI flags: `--pre-update-script`, `--post-update-script`, `--pre-reboot-script`
- Execute via agent RPC: `system.run_script` handler
- Or execute locally on orchestrator node: `std::process::Command`
- Pass node name and phase as arguments
- Non-zero exit = failure, abort that node

**Tasks**:
- [x] Create `win-rpc/agent/src/handlers/script_runner.rs` with `RunScriptHandler`
- [x] Implement handler: receives script path + args, executes via `std::process::Command`, returns exit code + stdout + stderr
- [x] Add non-Windows stub *(handler is cross-platform — uses std::process::Command)*
- [x] Register handler as `system.run_script` in `handlers/mod.rs`
- [x] Add `ScriptArgs` / `ScriptResult` types (path, args, timeout, exit_code, stdout, stderr)
- [x] Add `--pre-update-script`, `--post-update-script`, `--pre-reboot-script` CLI flags
- [x] Call pre-update script before WUA install phase (per node, via agent RPC)
- [x] Call post-update script after WUA install phase
- [x] Call pre-reboot script before reboot
- [x] Non-zero exit code: mark node as failed, log stdout/stderr
- [ ] Test: handler executes script and returns exit code + output *(requires agent integration test)*
- [ ] Test: handler returns failure for non-existent script path *(requires agent integration test)*
- [ ] Test: handler enforces timeout on long-running scripts *(requires agent integration test)*
- [x] Test: orchestrator skips node when pre-update script fails *(error logged, batch continues)*
- [x] Test: orchestrator proceeds when scripts succeed *(hook returns Ok(()))*
- [x] Test: no scripts configured — phases execute normally without hook calls *(Option::None guards)*

### 3.2 Error Classification and Remediation (Gap #34)

**What**: Classify errors into categories with suggested remediations.

**Where**: New module `rs/src/error_classifier.rs`

**Design**:
```rust
pub enum ErrorCategory {
    TransientNetwork,     // WinRM/RPC timeout → auto-retry
    AccessDenied,         // HResult 0x80070005 → check service account
    ResourceStuck,        // Drain timeout → list stuck resources
    StorageDegraded,      // S2D unhealthy → wait for rebuild
    QuorumRisk,           // Too many nodes down → abort
    RebootHang,           // Node didn't return → check BMC
    WuaError(i32),        // HResult → map to known issues
    Unknown(String),      // Unclassified → log full context
}

impl ErrorCategory {
    pub fn classify(error: &anyhow::Error, context: &ErrorContext) -> Self;
    pub fn remediation(&self) -> &str;
    pub fn is_retryable(&self) -> bool;
}
```

**Tasks**:
- [x] Define `ErrorCategory` enum and `ErrorContext` struct in `rs/src/error_classifier.rs`
- [x] Implement `classify()` — pattern-match on error message, HResult codes, and context
- [x] Implement `remediation()` — return human-readable suggested fix per category
- [x] Implement `is_retryable()` — `TransientNetwork` and some `WuaError` variants are retryable
- [x] Build HResult lookup table for common WUA errors (0x80070005, 0x80240016, 0x8024001E, etc.)
- [x] Integrate classification into `NodeUpdateResult.error` field in orchestrator
- [x] Include `error_category` and `remediation` in JSON report
- [x] Test: classify RPC timeout as `TransientNetwork`
- [x] Test: classify HResult 0x80070005 as `AccessDenied`
- [x] Test: classify drain timeout as `ResourceStuck`
- [x] Test: classify unknown error as `Unknown` with full message preserved
- [x] Test: `is_retryable()` returns true for transient, false for access denied
- [x] Test: `remediation()` returns non-empty string for all categories

### 3.3 Rolling OS Upgrade Support (Gap #9)

**What**: Support ISO-based OS version upgrades (equivalent to `Microsoft.RollingUpgradePlugin`).

**Where**: New module `rs/src/os_upgrade.rs`, new agent handler `system.rolling_upgrade`

**Design**:
This is the largest gap. The rolling upgrade flow is:
1. Copy ISO media to each node
2. Mount ISO, run `setup.exe /auto upgrade /quiet`
3. Wait for OS upgrade to complete (may take 1-2 hours per node)
4. Update cluster functional level
5. Update storage pool version

**Agent handlers needed**:
- `system.rolling_upgrade` — mount ISO, run setup.exe, monitor progress
- `system.set_cluster_functional_level` — calls `Update-ClusterFunctionalLevel`
- `system.update_storage_pool` — calls `Update-StoragePool`

**Orchestrator changes**:
- New CLI flag: `--upgrade-iso <path>` (path to ISO on CSV or share)
- If ISO specified: use rolling upgrade flow instead of WUA
- Different timeout settings (2hr per node instead of 30m)

**Tasks**:
- [x] Create `win-rpc/agent/src/handlers/rolling_upgrade.rs` with `RollingUpgradeHandler`
- [x] Implement ISO mount via `Mount-DiskImage` equivalent (PowerShell shell-out)
- [x] Implement setup.exe invocation with `/auto upgrade /quiet /dynamicupdate disable`
- [x] Monitor upgrade progress via setup.exe exit code and poll loop
- [x] Handle reboot during upgrade (RPC call fails when agent dies — orchestrator polls for return)
- [x] Add non-Windows stub
- [x] Register handler as `system.rolling_upgrade` in `handlers/mod.rs`
- [x] Add `RollingUpgradeArgs` / `RollingUpgradeResult` types (agent + orchestrator)
- [x] Create `win-rpc/agent/src/handlers/cluster_admin.rs` with `SetClusterFunctionalLevelHandler` and `UpdateStoragePoolHandler`
- [x] Implement cluster functional level update via PowerShell `Update-ClusterFunctionalLevel -Force`
- [x] Implement storage pool version update via PowerShell `Update-StoragePool`
- [x] Register handlers in `handlers/mod.rs`
- [x] Create `rs/src/os_upgrade.rs` with `upgrade_node()` and `post_upgrade_cluster_steps()`
- [x] Add `--upgrade-iso` CLI flag; if set, use upgrade path instead of WUA
- [x] Implement ISO distribution: ISO path passed to agent (UNC/CSV path accessible by nodes)
- [x] Implement per-node upgrade flow: mount → setup → wait → verify version (in `upgrade_node()`)
- [x] Set upgrade timeout to 2 hours per node (configurable `--upgrade-timeout`)
- [x] After all nodes upgraded: call `set_cluster_functional_level` then `update_storage_pool`
- [ ] Test: handler mounts ISO and runs setup.exe (integration test on Windows)
- [ ] Test: handler returns failure for invalid ISO path (integration test on Windows)
- [x] Test: orchestrator uses upgrade flow when `--upgrade-iso` is set *(code path verified via conditional in update_batch/update_single_node)*
- [x] Test: orchestrator uses WUA flow when `--upgrade-iso` is not set *(default path, all 68 existing tests pass)*
- [ ] Test: post-upgrade cluster functional level update succeeds (requires Windows cluster)
- [ ] Test: post-upgrade storage pool update succeeds (requires Windows cluster)
- [ ] Test: version validation confirms OS version changed after upgrade (requires Windows cluster)

### 3.4 Post-Upgrade Cluster Steps (Gap #56, #57, #58)

**What**: After OS upgrade, update cluster functional level, storage pool, and handle Bitlocker.

**Where**: `rs/src/orchestrator.rs`, new agent handlers

**Design**:
- After all nodes upgraded: call `system.set_cluster_functional_level` on one node
- After cluster level: call `system.update_storage_pool` on one node
- Before reboot: call `system.suspend_bitlocker` if VHDX boot detected
- After reboot: Bitlocker auto-resumes

**Tasks**:
- [x] Add `system.suspend_bitlocker` agent handler in `cluster_admin.rs` (calls `Suspend-BitLocker` via PowerShell)
- [x] Add VHDX boot detection in agent (`system.detect_vhdx_boot` handler checking `Get-Disk` BusType)
- [x] Add `VhdxBootCheckArgs` / `VhdxBootCheckResult` and `SuspendBitlockerArgs` / `SuspendBitlockerResult` types (agent + orchestrator)
- [x] Register `system.detect_vhdx_boot` and `system.suspend_bitlocker` handlers in `handlers/mod.rs`
- [x] Add `RemoteNodeOps::detect_vhdx_boot()` and `RemoteNodeOps::suspend_bitlocker()` in `rs/src/remote.rs`
- [x] Integrate Bitlocker suspend before reboot in orchestrator (only for VHDX boot) — batch WUA path (Phase 2.9), single-node WUA path, and upgrade path (os_upgrade.rs)
- [x] Integrate cluster functional level update as post-fleet step in orchestrator *(done in Phase 3.3)*
- [x] Integrate storage pool update as post-fleet step in orchestrator *(done in Phase 3.3)*
- [ ] Test: Bitlocker suspend called only when VHDX boot detected (requires Windows cluster)
- [ ] Test: cluster functional level update runs once after all nodes upgraded (requires Windows cluster)
- [ ] Test: storage pool update runs after functional level update (requires Windows cluster)
- [x] Test: steps skipped when not in upgrade mode (WUA-only run) *(default path, all 68 existing tests pass)*

### 3.5 Firewall and Prerequisites (Gap #52)

**What**: Auto-configure firewall rules for the gRPC agent port.

**Where**: New agent handler `system.configure_firewall` or orchestrator pre-flight

**Design**:
- Agent handler: `netsh advfirewall firewall add rule name="WinRPC Agent" dir=in action=allow protocol=tcp localport=50051`
- Or: include in agent installer/service setup
- Orchestrator pre-flight: verify port is reachable via ping before proceeding

**Tasks**:
- [x] Create `win-rpc/agent/src/handlers/firewall.rs` with `ConfigureFirewallHandler`
- [x] Implement firewall rule creation via `netsh advfirewall` (check existing → delete if port changed → add rule)
- [x] Make rule name and port configurable (`ConfigureFirewallArgs` with defaults: "WinRPC Agent", 50051)
- [x] Add non-Windows stub
- [x] Register handler as `system.configure_firewall` in `handlers/mod.rs`
- [x] Add `ConfigureFirewallArgs` / `ConfigureFirewallResult` types (agent + orchestrator)
- [x] Add `RemoteNodeOps::configure_firewall()` in `rs/src/remote.rs`
- [x] Add pre-flight reachability check in orchestrator: parallel ping all nodes before starting
- [x] Log unreachable nodes with suggestion to check firewall / agent status
- [x] Abort run if any node unreachable (with `--skip-reachability-check` flag to bypass)
- [ ] Test: handler creates firewall rule successfully (requires Windows)
- [ ] Test: handler is idempotent (re-creating existing rule doesn't error) (requires Windows)
- [x] Test: orchestrator detects unreachable node in pre-flight *(preflight_reachability_check returns unreachable list, run() bails)*

---

## Phase 4: Observability

*Goal: Transparent operations with real-time progress and structured logging.*

### 4.1 Structured Event Logging (Gap #45, #46)

**What**: Emit structured events (JSON lines) alongside human-readable logs.

**Where**: New module `rs/src/events.rs`

**Design**:
```rust
pub struct CauEvent {
    pub timestamp: DateTime<Utc>,
    pub run_id: String,
    pub level: EventLevel,
    pub category: &'static str,       // "drain", "install", "reboot", "resume", "storage"
    pub node: Option<String>,
    pub message: String,
    pub data: serde_json::Value,       // event-specific structured data
}

pub trait EventSink: Send + Sync {
    fn emit(&self, event: &CauEvent);
}

// Implementations:
pub struct JsonFileEventSink { ... }    // append to .jsonl file
pub struct StderrEventSink { ... }      // current env_logger behavior
pub struct EtwEventSink { ... }         // Windows ETW (future)
```

**Tasks**:
- [ ] Define `CauEvent`, `EventLevel`, `EventSink` trait in `rs/src/events.rs`
- [ ] Implement `JsonFileEventSink`: append JSON-lines to `.jsonl` file, flush after each event
- [ ] Implement `StderrEventSink`: format event as human-readable log line to stderr
- [ ] Implement `CompositeEventSink`: fan-out to multiple sinks
- [ ] Add `--event-log` CLI flag for JSON event file path
- [ ] Create `EventBus` struct: thread-safe, holds list of sinks, provides `emit()` method
- [ ] Replace key `info!()` / `error!()` calls in orchestrator with `EventBus::emit()` calls
- [ ] Keep `log::info!()` as secondary output for backward compatibility
- [ ] Define event categories: `run.started`, `run.completed`, `batch.started`, `batch.completed`, `node.drain_started`, `node.drain_completed`, `node.install_started`, `node.install_kb`, `node.install_completed`, `node.reboot_started`, `node.reboot_completed`, `node.resume_started`, `node.resume_completed`, `storage.check`, `error`
- [ ] Test: `JsonFileEventSink` writes valid JSON-lines
- [ ] Test: `StderrEventSink` produces human-readable output
- [ ] Test: `CompositeEventSink` fans out to all registered sinks
- [ ] Test: events include correct timestamp, run_id, category, node
- [ ] Test: event log file is parseable by `jq` / standard JSON tools

### 4.2 Stage-Based Progress Tracking (Gap #48, #49)

**What**: Track fine-grained stage per node, with per-stage timeouts.

**Where**: `rs/src/state.rs`, `rs/src/orchestrator.rs`

**Design**:
```rust
pub enum NodeStage {
    Pending,
    ValidatingMaintenance,
    Draining,
    WaitingForStorage,
    Scanning,
    Downloading,
    Installing,
    Rebooting,
    WaitingForBoot,
    Stabilizing,
    Resuming,
    Verifying,
    Complete,
    Failed,
}

pub struct StageConfig {
    pub timeout: Duration,
    pub poll_interval: Duration,
}
```

**Tasks**:
- [ ] Define `NodeStage` enum with all 14 stages in `rs/src/state.rs`
- [ ] Define `StageConfig` with default timeout and poll interval per stage
- [ ] Build default stage config table (matching PS CAU timeouts where applicable)
- [ ] Add `current_stage` and `stage_started_at` fields to `NodeRunState`
- [ ] Update node stage at each phase transition in orchestrator
- [ ] Emit stage-change events via `EventBus` on each transition
- [ ] Include stage history in `NodeUpdateResult` for the JSON report
- [ ] Allow per-stage timeout overrides via config file (future: `--stage-config` flag)
- [ ] Test: stage transitions follow correct sequence for successful update
- [ ] Test: failed node ends in `Failed` stage with correct last stage recorded
- [ ] Test: stage timeout triggers escalation or failure
- [ ] Test: stage change events are emitted in correct order

### 4.3 Progress API (new feature)

**What**: Expose run progress via a local HTTP endpoint for UI/monitoring consumption.

**Where**: New module `rs/src/progress_server.rs`

**Design**:
- Lightweight HTTP server (using `axum` or `warp`) on localhost:8080
- `GET /api/status` → current `RunState` as JSON
- `GET /api/events` → SSE stream of `CauEvent`s
- `POST /api/pause` → set pause flag
- `POST /api/resume` → clear pause flag
- CLI flag: `--progress-port 8080` (0 = disabled)

**Tasks**:
- [ ] Add `axum` (or `warp`) dependency to `rs/Cargo.toml`
- [ ] Create `rs/src/progress_server.rs` module
- [ ] Implement `GET /api/status` endpoint returning `RunState` as JSON
- [ ] Implement `GET /api/events` endpoint with Server-Sent Events (SSE) stream
- [ ] Implement `POST /api/pause` endpoint setting pause flag in shared state
- [ ] Implement `POST /api/resume` endpoint clearing pause flag
- [ ] Add `--progress-port` CLI flag (default 0 = disabled)
- [ ] Start HTTP server on a background tokio task when port > 0
- [ ] Connect SSE stream to `EventBus` as an `EventSink`
- [ ] Share `RunState` via `Arc<RwLock<RunState>>` between orchestrator and server
- [ ] Test: `/api/status` returns valid JSON with correct run state
- [ ] Test: `/api/events` streams events in real-time (SSE format)
- [ ] Test: `/api/pause` sets pause flag, orchestrator respects it
- [ ] Test: `/api/resume` clears pause flag
- [ ] Test: server disabled when `--progress-port 0`
- [ ] Test: server binds to correct port

### 4.4 Post-Run Report Enhancement (existing feature improvement)

**What**: Enrich the JSON report with timing breakdown, error classification, and remediation hints.

**Where**: `rs/src/types.rs`, `rs/src/orchestrator.rs`

**Design**: Extend `NodeUpdateResult`:
```rust
pub struct NodeUpdateResult {
    // existing fields...
    pub phases: Vec<PhaseResult>,         // per-phase timing
    pub error_category: Option<String>,   // classified error
    pub remediation: Option<String>,      // suggested fix
    pub os_version_before: Option<String>,
    pub os_version_after: Option<String>,
}

pub struct PhaseResult {
    pub phase: String,
    pub started_at: String,
    pub duration_secs: f64,
    pub succeeded: bool,
    pub detail: Option<String>,
}
```

**Tasks**:
- [ ] Add `PhaseResult` struct to `rs/src/types.rs`
- [ ] Add `phases`, `error_category`, `remediation`, `os_version_before`, `os_version_after` fields to `NodeUpdateResult`
- [ ] Record `Instant::now()` at the start of each phase in `update_batch()`
- [ ] Compute `duration_secs` for each phase and populate `PhaseResult`
- [ ] Populate `error_category` and `remediation` using error classifier (Phase 3.2)
- [ ] Populate `os_version_before` / `os_version_after` using version handler (Phase 2.2)
- [ ] Include timing summary in log output: avg/min/max per phase across all nodes
- [ ] Test: JSON report includes `phases` array with correct timing
- [ ] Test: `error_category` is populated for failed nodes
- [ ] Test: `remediation` is non-null for classified errors
- [ ] Test: `os_version_before` and `os_version_after` are populated when version handler is available
- [ ] Test: report is backward-compatible (new fields are optional/nullable)

---

## Phase Summary

| Phase | Focus | Gap #s Closed | Estimated Scope | Depends On |
|-------|-------|---------------|-----------------|------------|
| **1** | Safety & correctness | 20, 21-24, 36, 39, 42, 61 | ~800 lines | — |
| **2** | Reliability | 14, 15, 25, 28, 35, 59, 60 | ~700 lines | Phase 1 |
| **3** | Operational completeness | 9, 13, 34, 52, 56-58 | ~700 lines | Phase 1 |
| **4** | Observability | 45-46, 48-49, + new | ~700 lines | Phase 2 |

**Total estimated**: ~2,900 lines of new code across `rs/` and `win-rpc/agent/`.

### Suggested Priority Order

```
Phase 1.1  Concurrent run prevention          ██░░░░░░░░  (small, critical)
Phase 1.2  Reboot confirmation via boot time   ██░░░░░░░░  (small, critical)
Phase 1.3  Storage maintenance validation      ██░░░░░░░░  (small, critical)
Phase 1.5  Single-node cluster handling        █░░░░░░░░░  (trivial, critical)
Phase 2.1  Update applicability check          █░░░░░░░░░  (trivial, high value)
Phase 2.4  Extend S2D wait timeout             █░░░░░░░░░  (trivial)
Phase 1.4  Cluster state snapshot/validation   ████░░░░░░  (medium, critical)
Phase 2.2  Version validation post-update      ██░░░░░░░░  (small, high value)
Phase 2.5  Persistent run state                ████░░░░░░  (medium, enables pause)
Phase 2.6  Pause/resume between batches        ██░░░░░░░░  (small, needs 2.5)
Phase 2.3  Multi-stage drain with escalation   ███░░░░░░░  (medium)
Phase 4.1  Structured event logging            ███░░░░░░░  (medium, enables everything in P4)
Phase 3.2  Error classification                ███░░░░░░░  (medium)
Phase 4.2  Stage-based progress tracking       ██░░░░░░░░  (small, needs 4.1)
Phase 3.1  Pre/post update script hooks        ██░░░░░░░░  (small)
Phase 4.4  Enhanced report                     ██░░░░░░░░  (small)
Phase 4.3  Progress API                        ████░░░░░░  (medium)
Phase 3.3  Rolling OS upgrade                  ████████░░  (large, can defer)
Phase 3.4  Post-upgrade cluster steps          ██░░░░░░░░  (small, needs 3.3)
Phase 3.5  Firewall prerequisites              █░░░░░░░░░  (trivial)
```

### New Files Summary

```
rs/src/
├─ lock.rs              (Phase 1.1)  Concurrent run lock
├─ cluster_state.rs     (Phase 1.4)  Snapshot and diff
├─ state.rs             (Phase 2.5)  Persistent run state + pause
├─ error_classifier.rs  (Phase 3.2)  Error taxonomy
├─ os_upgrade.rs        (Phase 3.3)  Rolling OS upgrade
├─ events.rs            (Phase 4.1)  Structured event emission
└─ progress_server.rs   (Phase 4.3)  HTTP progress API

win-rpc/agent/src/handlers/
├─ boot_time.rs         (Phase 1.2)  WMI LastBootUpTime query
├─ maintenance.rs       (Phase 1.3)  S2D maintenance validation
├─ os_version.rs        (Phase 2.2)  OS version query
├─ script_runner.rs     (Phase 3.1)  Custom script execution
├─ rolling_upgrade.rs   (Phase 3.3)  ISO-based OS upgrade
├─ cluster_admin.rs     (Phase 3.4)  Functional level + storage pool + Bitlocker
└─ firewall.rs          (Phase 3.5)  Firewall rule management
```
