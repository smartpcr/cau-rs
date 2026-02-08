# Implementation Gap: PS CAU vs Rust CAU

Feature-by-feature comparison between the production PowerShell CAU (`e:\work\hci\cau`) and the Rust reimplementation (`rs/` + `win-rpc/`).

Legend: **Y** = implemented, **P** = partial, **N** = not implemented

---

## Feature Comparison Matrix

### Core Orchestration

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 1 | Node enumeration (ClusAPI) | Y | Y | Parity. Rust uses direct FFI. |
| 2 | Quorum-safe batch sizing | Y (implicit via Invoke-CauRun) | Y | Rust has explicit `floor(votes/2)+1` + configurable margin. |
| 3 | Node ordering | N | Y | Rust improvement — PS has no ordering control. |
| 4 | Parallel batch updates | Y (via Invoke-CauRun) | Y | Rust uses `parallel_map` OS threads per node. |
| 5 | Canary phase with bake period | N | Y | Rust improvement — PS has no canary concept. |
| 6 | Canary health monitoring (Event Log) | N | Y | Rust checks event IDs 6008/1001 during bake. |
| 7 | Configurable batch size | Y (CAU default = 1) | Y | Rust CLI `--batch-size`. |

### Update Lifecycle

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 8 | MSU hotfix install (HotfixPlugin) | Y | P | Rust uses WUA COM (query-based), not file-based MSU. |
| 9 | Rolling OS upgrade (ISO) | Y (RollingUpgradePlugin) | **N** | **Major gap.** Rust only supports WUA online updates, no ISO-based OS version upgrades. |
| 10 | WUA scan for available updates | Y | Y | Parity. Both use COM under the hood. |
| 11 | WUA download + install | Y | Y | Parity. Rust via agent COM, PS via Invoke-CauRun. |
| 12 | Per-KB result codes (HResult) | P (via Get-CauReport) | Y | Rust has structured `UpdateInstallResult` with per-KB HResult. |
| 13 | Pre/post update scripts | Y (`RunningPreUpdateScript`, `RunningPostUpdateScript`) | **N** | PS supports custom scripts at stage boundaries. |
| 14 | Update applicability check | Y (`EvalCauApplicability`) | **N** | PS checks if updates are needed before starting. |
| 15 | Version validation post-update | Y (`CauPostVersionCheck`, `AssertNodesMatchTargetVersion`) | **N** | PS verifies OS version matches target after install. |

### Drain / Resume

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 16 | Node drain (Suspend-ClusterNode) | Y | Y | Rust uses `PauseClusterNodeEx` with drain flags. |
| 17 | Drain timeout with polling | Y (4hr max) | Y (configurable, default 15m) | PS waits much longer by default. |
| 18 | Drain rollback on failure | P (partial, via ForceRecovery) | Y | Rust explicitly resumes successfully-drained nodes if any drain fails. |
| 19 | Resume with failback control | Y | Y | Both support failback toggle. |
| 20 | Storage maintenance mode validation | Y (`Invoke-CimMethod "Maintenance"`) | **N** | **Gap.** PS validates node can enter S2D maintenance mode before drain. Rust skips this. |
| 21 | Cluster state snapshot (pre/post) | Y (`SaveClusterStateSnapshot`, XML export) | **N** | PS exports ClusterNodes/Groups/CSVs/Networks to XML, compares after resume. |
| 22 | Cluster group state change detection | Y (`HasClusterGroupsStateOrOwnerChanged`) | **N** | PS detects unexpected group moves/state changes. |
| 23 | CSV state change detection | Y (`HasClusterSharedVolumesStateChanged`) | **N** | PS monitors CSV health across drain-resume. |
| 24 | Network state change detection | Y (`HasClusterNetworksStateChanged`) | **N** | PS detects cluster network degradation. |
| 25 | Force drain stages (WaitForSpaces, ForceDrain, PostKillClussvc) | Y (3 separate stages) | **N** | PS has multi-stage drain: wait for storage, force drain, post-kill clussvc. Rust has simple drain-or-timeout. |

### Storage Health

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 26 | Pre-flight storage health check | Y | Y | Both check S2D before starting. |
| 27 | Inter-batch storage gate | Y | Y | Both wait for healthy storage between batches. |
| 28 | Post-drain S2D settle wait | Y (`WaitingForStorageHealthy`, 12hr max) | P (15m max) | **Gap.** PS waits up to 12 hours for S2D rebuild. Rust caps at 15 minutes. |
| 29 | Virtual disk health query (WMI) | Y | Y | Parity via agent handler. |
| 30 | Storage job tracking | Y | P | Rust checks for active jobs but no progress %. |
| 31 | Storage scale unit maintenance validation | Y (`MSFT_StorageScaleUnit.Maintenance`) | **N** | PS validates node can enter storage maintenance mode. Rust doesn't. |

### Error Handling & Recovery

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 32 | Per-node WUA retry | P (full run retry, max 2) | Y (per-node, max 3, configurable) | Rust improvement — retries individual nodes. |
| 33 | CAU run-level retry with ForceRecovery | Y | **N** | PS uses `Invoke-CauRun -ForceRecovery -Force` to recover stuck runs. |
| 34 | Error classification | P (FullyQualifiedErrorId matching) | **N** | PS matches specific error IDs for retry decisions. Rust has no error taxonomy. |
| 35 | Breadcrumb/marker files for recovery | Y (`cauFailureInfo.txt`, cluster params) | **N** | PS tracks failure state via files + cluster parameters for crash recovery. |
| 36 | CauRunInProgress mutex | Y (cluster parameter) | **N** | PS prevents concurrent CAU runs via cluster parameter lock. |
| 37 | Orchestrator role move detection | Y (`CauOrchestratorRoleMoveInProgress`) | **N** | PS handles CAU resource failover during run. |

### Reboot

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 38 | Remote reboot | Y (`Restart-Computer -Protocol WSMan`) | Y (agent `InitiateSystemShutdownExW`) | Rust uses agent RPC, PS uses WinRM. |
| 39 | Reboot confirmation via LastBootUpTime | Y (CIM `Win32_OperatingSystem.LastBootUpTime`) | **N** | **Gap.** PS records pre-boot time, confirms actual reboot via CIM. Rust relies on ping reachability. |
| 40 | Reboot wait with timeout | Y (2hr max) | Y (configurable, default 30m) | Both poll, different defaults. |
| 41 | Post-reboot stabilization | Y (implicit in resume flow) | Y (explicit `--stabilization` flag) | Rust is more explicit. |
| 42 | Single-node cluster special handling | Y (special reboot path) | **N** | PS has distinct logic for single-node clusters. |

### Reporting & Observability

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 43 | JSON report output | N | Y | Rust improvement — `--report` writes structured JSON. |
| 44 | Per-node result summary | P (via Get-CauReport) | Y | Rust has typed `NodeUpdateResult` with all phases. |
| 45 | ETW event tracing | Y (2 events: 1001, 1002) | **N** | Rust has no ETW/structured event emission. |
| 46 | Trace-Execution verbose logging | Y (throughout) | P (env_logger) | PS logs to ECE verbose; Rust logs to stderr via env_logger. |
| 47 | CAU report integration | Y (`Get-CauReport`) | **N** | PS uses built-in CAU reporting. Rust uses own JSON report. |
| 48 | Stage-based progress per node (16 stages) | Y (`WaitForCauNodeStage`) | **N** | **Gap.** PS tracks 16 distinct stages per node. Rust has 4 phases (drain/install/reboot/resume) with no sub-stage tracking. |
| 49 | Dynamic wait/timeout per stage | Y (stageSettings hashtable) | **N** | PS has per-stage timeouts (5s–12hr). Rust has flat timeouts. |

### Deployment & Integration

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 50 | ECE action framework integration | Y (Role.xml, InterfaceType dispatch) | **N** | PS is an ECE role with declarative action chains. Rust is standalone CLI. |
| 51 | AD/CredSSP authentication | Y (domain cred, CredSSP delegation) | **N** | PS handles AD-joined and AD-less scenarios. |
| 52 | Firewall rule setup | Y (`CauPreRequisites`, `EnableFirewallRules`) | **N** | PS auto-configures firewall for CAU. |
| 53 | CAU cluster role management | Y (`Add-CauClusterRole`, `Get-CauClusterRole`) | **N** | PS manages the CAU clustered role resource. |
| 54 | Windows service (agent) | P (win-rpc-agent, stub only) | P | Agent has service.rs skeleton but not production-ready. |
| 55 | mTLS / TLS transport | P (win-rpc-client has TLS config) | P | Plumbed but not wired end-to-end. |
| 56 | Cluster functional level update | Y (`SetClusterFunctionalLevel`) | **N** | PS updates cluster functional level after OS upgrade. |
| 57 | Storage pool update | Y (`UpdateStoragePool`) | **N** | PS updates S2D storage pool version. |
| 58 | Bitlocker suspend/resume | Y (`ASSuspendBitlockerIfBootFromVHDX`) | **N** | PS suspends Bitlocker before reboot if booting from VHDX. |

### Checkpoint / Pause / Resume

| # | Feature | PS CAU | Rust CAU | Gap Notes |
|---|---------|--------|----------|-----------|
| 59 | Pause/resume capability | P (Stop-CauRun, cluster params) | **N** | Neither has clean pause-after-batch. |
| 60 | Crash recovery via cluster params | Y (CurrentCAUAttempt, CurrentCAUStatus) | **N** | Rust has no persistent state across runs. |
| 61 | Concurrent run prevention | Y (CauRunInProgress check) | **N** | No mutex. Running two Rust instances would collide. |

---

## Gap Summary by Severity

### Critical Gaps (must fix for production parity)

| # | Gap | Risk if missing |
|---|-----|-----------------|
| 9 | No rolling OS upgrade (ISO) support | Cannot do major OS version upgrades |
| 20 | No storage maintenance mode validation | Drain may cause data unavailability if S2D can't handle node loss |
| 21-24 | No cluster state snapshot/validation | Silent corruption — groups/CSVs/networks may degrade undetected |
| 36 | No concurrent run prevention | Two operators could start updates simultaneously, causing quorum loss |
| 39 | No reboot confirmation via boot time | Ping reachability doesn't prove reboot happened (service may restart without OS reboot) |
| 61 | No persistent state / crash recovery | If orchestrator crashes mid-run, next run doesn't know what happened |

### Important Gaps (needed for reliability)

| # | Gap | Risk if missing |
|---|-----|-----------------|
| 14 | No update applicability check | Wasted drain-reboot cycles on nodes that already have all updates |
| 15 | No version validation post-update | Silent failure — update may have "succeeded" but OS version didn't change |
| 25 | No multi-stage drain (ForceDrain) | Drain may hang on stubborn resources with no escalation path |
| 28 | S2D wait capped at 15m (vs 12hr) | Large clusters with big rebuilds will abort prematurely |
| 31 | No storage scale unit maintenance check | Drain proceeds even if S2D says it can't safely lose the node |
| 33 | No ForceRecovery for stuck CAU state | If ClusAPI state gets corrupted, no automated recovery |
| 42 | No single-node cluster handling | Single-node cluster update would fail (draining the only node) |

### Nice-to-Have Gaps (improve operations)

| # | Gap | Impact if missing |
|---|-----|-------------------|
| 13 | No pre/post update scripts | Can't run custom prep/cleanup (e.g., stop monitoring, rotate logs) |
| 34 | No error classification | Operators must manually interpret errors |
| 45 | No ETW events | No integration with Windows event infrastructure |
| 48 | No 16-stage progress tracking | Less granular progress visibility |
| 50-53 | No ECE integration | Standalone CLI only, no Azure Stack HCI integration |
| 56-58 | No post-upgrade cluster/storage/bitlocker steps | Manual steps required after OS upgrade |

---

## Rust Advantages Over PS CAU

Features that exist in Rust but not in PS:

| # | Feature | Benefit |
|---|---------|---------|
| A1 | Canary phase with configurable bake | Detect bad updates before fleet rollout |
| A2 | Canary health monitoring (6008/1001 events) | Auto-detect post-update instability |
| A3 | Node ordering | Control which nodes update first (e.g., non-critical first) |
| A4 | Per-node retry (not per-run) | Don't re-drain 39 nodes because node 40 failed |
| A5 | Drain rollback on batch failure | Cleanly resume nodes if any drain in the batch fails |
| A6 | Structured JSON report | Machine-readable output for automation |
| A7 | Per-KB HResult in results | Precise failure diagnosis per update |
| A8 | gRPC transport (vs WinRM) | More reliable, multiplexed, retryable |
| A9 | Configurable quorum margin | Safety tunable beyond minimum quorum |
| A10 | Native Rust binary | No PowerShell/CLR startup overhead; single-binary deployment |
