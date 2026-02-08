# Windows Update Installation Approaches

Comparison of strategies for programmatically scanning, downloading, and installing Windows updates on remote cluster nodes from the CAU (Cluster-Aware Updating) orchestrator.

---

## 1. PowerShell Remoting (Original Approach)

The original `rs/` orchestrator shelled out to PowerShell via `Invoke-Command -ComputerName` for all remote operations: WUA scan/install, event-log health checks, and reachability tests.

```powershell
Invoke-Command -ComputerName $Node -ScriptBlock {
    $session  = New-Object -ComObject Microsoft.Update.Session
    $searcher = $session.CreateUpdateSearcher()
    $results  = $searcher.Search($Query)
    # ... download + install ...
}
```

### How it works

1. Orchestrator spawns `powershell.exe` with an `Invoke-Command` script.
2. PowerShell uses WinRM/DCOM to connect to the remote node.
3. On the remote node, PowerShell creates WUA COM objects and drives the update cycle.
4. Results are serialized back as text, parsed by the Rust orchestrator.

### Pros

- Familiar scripting model; easy to prototype and modify.
- No agent binary to deploy — uses built-in WinRM infrastructure.
- Full access to all PowerShell cmdlets for diagnostics.

### Cons

- **Reliability**: WinRM/DCOM connections are fragile — timeouts, authentication failures, double-hop Kerberos issues.
- **Performance**: Spawning `powershell.exe` per call adds ~1–2s overhead. Serialization through text pipes is lossy.
- **Error handling**: Parsing stdout/stderr for structured results is brittle. PowerShell errors don't map cleanly to Rust error types.
- **Security surface**: WinRM must be enabled and configured on every node. DCOM ports must be open.
- **Dependency**: Requires PowerShell 5.1+ and WinRM service running on all nodes.

---

## 2. gRPC Agent + COM IDispatch (Current Approach)

A lightweight gRPC agent (`win-rpc-agent`) runs on each node as a Windows service. The orchestrator calls typed RPC functions over HTTP/2. The agent executes WUA operations locally using COM IDispatch late-binding.

```
Orchestrator                          Agent (per node)
    │                                      │
    │─── gRPC: Call("wua.install_updates") ──→│
    │                                      │── COM: CreateUpdateSession
    │                                      │── COM: Search(query)
    │                                      │── COM: Download()
    │                                      │── COM: Install()
    │←── gRPC: Vec<UpdateInstallResult> ───│
```

### How it works

1. Orchestrator calls `BlockingRpcClient::call("wua.install_updates", &InstallArgs{...})`.
2. The `win-rpc-client` crate serializes args to JSON inside a protobuf `TypedValue`, sends a gRPC `Call` request.
3. The agent's `RpcDispatcher` routes to `WuaInstallHandler` via the `FunctionRegistry`.
4. Handler runs in `spawn_blocking` thread: initializes COM (MTA), creates `Microsoft.Update.Session` via `CLSIDFromProgID` + `CoCreateInstance`, drives the full scan→download→install cycle through `IDispatch::Invoke`.
5. Per-KB results are serialized as JSON and returned via gRPC response.

### Pros

- **Reliability**: gRPC over HTTP/2 is connection-oriented with built-in keepalive, retry, and multiplexing. No WinRM/DCOM fragility.
- **Structured results**: Typed Rust structs (`UpdateInstallResult`) with serde — no text parsing.
- **Per-KB visibility**: HResult codes, result codes, and reboot flags per update.
- **Security**: mTLS support, ACL engine for function-level access control. Single port (default 50051).
- **Performance**: Persistent HTTP/2 connection pool, no process spawn overhead.
- **Extensibility**: Register new handlers without modifying the transport layer.

### Cons

- **Agent deployment**: Requires installing `win-rpc-agent.exe` as a Windows service on every node.
- **COM complexity**: IDispatch late-binding is verbose — property/method calls go through `GetIDsOfNames` + `Invoke` with VARIANT marshaling.
- **No type safety for COM calls**: Method names are strings (`"CreateUpdateSearcher"`). Typos are runtime errors, not compile errors.
- **Windows-only agent logic**: All handler code is behind `#[cfg(windows)]`; can't unit-test COM paths on Linux.
- **IDispatch overhead**: Each property access or method call involves two COM round-trips (name lookup + invoke). Negligible for WUA operations but measurable in tight loops.

---

## 3. Alternatives

### 3a. UsoClient.exe (Update Session Orchestrator)

Shell out to `UsoClient.exe`, the modern replacement for `wuauclt.exe` on Windows 10/Server 2016+.

```
UsoClient StartScan
UsoClient StartDownload
UsoClient StartInstall
```

#### Pros

- No COM, no agent — just shell out to a built-in executable.
- Simple to invoke from Rust via `std::process::Command`.
- Uses the same underlying update infrastructure.

#### Cons

- **No granularity**: Cannot specify which KBs to install. It installs whatever Windows Update decides.
- **No results**: Fire-and-forget. No per-KB success/failure, no HResult codes, no reboot-required flag.
- **No remote support**: Runs locally only. Would still need a remoting mechanism (agent or WinRM).
- **Undocumented**: Microsoft has not officially documented UsoClient commands. Behavior may change between Windows versions.

### 3b. DISM (Deployment Image Servicing and Management)

Install pre-downloaded `.cab` or `.msu` packages via `dism.exe`.

```
dism.exe /Online /Add-Package /PackagePath:C:\updates\KB1234567.cab /NoRestart
```

#### Pros

- No COM required — pure command-line.
- Deterministic: you specify exactly which package file to install.
- Works offline (can service mounted images).
- Well-documented, stable API.

#### Cons

- **Requires pre-downloaded packages**: Does not search Windows Update servers. You must separately download `.cab`/`.msu` files and distribute them to nodes.
- **No search capability**: Cannot query "what updates are available?" — only install what you already have.
- **No integrated download**: Separate tooling needed to fetch packages from WSUS or Microsoft Update Catalog.
- **Limited result reporting**: Exit codes only, no per-KB structured output.

### 3c. wusa.exe (Windows Update Standalone Installer)

Install `.msu` standalone packages.

```
wusa.exe C:\updates\KB1234567.msu /quiet /norestart
```

#### Pros

- Simple invocation for standalone packages.
- Built into Windows.

#### Cons

- **Deprecated**: Microsoft deprecated `wusa.exe` on newer Windows versions; DISM is preferred.
- **Same as DISM**: Requires pre-downloaded `.msu` files; no search, no catalog integration.
- **No .cab support**: Only handles `.msu` format.
- **Poor error reporting**: Exit codes only.

### 3d. Direct COM Vtable Calls (No IDispatch)

Define the WUA COM interface vtables manually in Rust and call through raw function pointers, bypassing IDispatch late-binding.

```rust
#[repr(C)]
struct IUpdateSessionVtbl {
    // IUnknown
    query_interface: unsafe extern "system" fn(...) -> HRESULT,
    add_ref: unsafe extern "system" fn(...) -> u32,
    release: unsafe extern "system" fn(...) -> u32,
    // IDispatch (4 methods)
    ...
    // IUpdateSession
    create_update_searcher: unsafe extern "system" fn(
        this: *mut IUpdateSession,
        ret: *mut *mut IUpdateSearcher,
    ) -> HRESULT,
    ...
}
```

#### Pros

- **Type-safe at the Rust level**: Method calls are struct field function pointers — typos are compile errors.
- **Faster**: Skips `GetIDsOfNames` lookup on every call (one less COM round-trip).
- **No VARIANT marshaling**: Arguments and returns use native types.

#### Cons

- **Massive boilerplate**: Must hand-define every interface vtable (IUpdateSession, IUpdateSearcher, IUpdateSearchResult, IUpdateCollection, IUpdate, IUpdateDownloader, IUpdateInstaller, IInstallationResult, etc.). Each has 10–30 methods.
- **Fragile**: One wrong offset in the vtable definition causes memory corruption or crashes. No compiler help — these are raw pointers.
- **Not in `windows` crate**: Microsoft's `windows-rs` does not generate bindings for WUA interfaces because they are automation (IDispatch) interfaces. You're on your own.
- **COM binary compatibility**: While COM guarantees vtable stability, the interfaces span multiple inheritance levels (IUnknown → IDispatch → IUpdateSession). Getting the layout exactly right is error-prone.
- **Diminishing returns**: WUA operations take seconds to minutes (downloading/installing updates). Saving microseconds on dispatch overhead is irrelevant.

### 3e. WMI (Windows Management Instrumentation)

Query update status via WMI classes.

```wql
SELECT * FROM Win32_QuickFixEngineering
```

#### Pros

- Can query installed updates without COM IDispatch.
- WMI is accessible from Rust via the `windows` crate's `IWbemLocator`/`IWbemServices`.

#### Cons

- **Read-only**: WMI can *query* installed hotfixes but cannot *install* updates. There is no WMI method to trigger update installation.
- **Still COM**: WMI itself is a COM API (IWbemLocator, IWbemServices).
- **Not a replacement**: Can supplement the current approach for inventory/auditing but cannot replace the install path.

---

## Strategy Comparison Matrix

| Criteria | PS Remoting | gRPC + COM (current) | UsoClient | DISM | Direct Vtable |
|---|---|---|---|---|---|
| **Search capability** | Yes | Yes | Yes (no control) | No | Yes |
| **Per-KB install control** | Yes | Yes | No | Yes (with files) | Yes |
| **Per-KB result detail** | Partial (text) | Full (typed) | None | Exit code only | Full (typed) |
| **Agent required** | No (WinRM) | Yes | Yes (for remote) | Yes (for remote) | Yes |
| **Transport reliability** | Low (WinRM) | High (gRPC/HTTP2) | N/A (local only) | N/A (local only) | High (gRPC/HTTP2) |
| **Deployment complexity** | Low | Medium | Low | Medium | Medium |
| **Code complexity** | Low | Medium | Very low | Low | Very high |
| **Error handling** | Poor (text) | Strong (typed) | None | Weak (exit codes) | Strong (typed) |
| **Maintenance burden** | Low | Low–Medium | Low | Medium (package mgmt) | High (vtable defs) |
| **Pre-downloaded packages** | No | No | No | **Required** | No |
| **Windows version support** | All | All | 10/2016+ | All | All |

---

## Recommendation

The **gRPC agent + COM IDispatch** approach (current) provides the best balance:

- Full programmatic control over the update lifecycle (search → download → install).
- Structured, typed results with per-KB granularity.
- Reliable transport that eliminates WinRM/DCOM issues.
- Extensible handler model for future operations.

The IDispatch verbosity is a one-time cost confined to `com_helper.rs` and `wua.rs`. The alternative of hand-defining vtables adds significant maintenance risk for negligible performance gain in a workload where the bottleneck is downloading and installing OS patches, not COM dispatch overhead.

If agent deployment is not feasible, falling back to **PowerShell remoting** is the pragmatic second choice, accepting its reliability limitations.
