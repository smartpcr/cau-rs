// ClusterAwareUpdater.cs
// Full CAU (Cluster-Aware Updating) reimplementation in C#/.NET
// Supports: parallel batching, canary deployments, WUA COM, ClusAPI P/Invoke
//
// Build: dotnet new console -n ClusterAwareUpdater
//        copy this file to Program.cs
//        dotnet build -c Release
//
// Requires: Windows Server with Failover Clustering feature installed
// Run as: Administrator with domain credentials that have local admin on all nodes

using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Management;         // System.Management NuGet or reference
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace ClusterAwareUpdater
{
    // ========================================================================
    // SECTION 1: ClusAPI P/Invoke Bindings
    // ========================================================================
    
    internal static class ClusApi
    {
        private const string CLUSAPI_DLL = "clusapi.dll";

        // Cluster handle types (opaque pointers)
        // We use IntPtr for HCLUSTER, HNODE, HCLUSENUM, etc.

        [DllImport(CLUSAPI_DLL, CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern IntPtr OpenCluster(string? lpszClusterName);

        [DllImport(CLUSAPI_DLL, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool CloseCluster(IntPtr hCluster);

        [DllImport(CLUSAPI_DLL, CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern IntPtr OpenClusterNode(IntPtr hCluster, string lpszNodeName);

        [DllImport(CLUSAPI_DLL, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool CloseClusterNode(IntPtr hNode);

        [DllImport(CLUSAPI_DLL, SetLastError = true)]
        public static extern ClusterNodeState GetClusterNodeState(IntPtr hNode);

        // ClusterOpenEnum / ClusterEnum / ClusterCloseEnum for node enumeration
        [DllImport(CLUSAPI_DLL, SetLastError = true)]
        public static extern IntPtr ClusterOpenEnum(IntPtr hCluster, uint dwType);

        [DllImport(CLUSAPI_DLL, CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern uint ClusterEnum(
            IntPtr hEnum,
            uint dwIndex,
            out uint lpdwType,
            StringBuilder lpszName,
            ref uint lpcchName);

        [DllImport(CLUSAPI_DLL, SetLastError = true)]
        public static extern uint ClusterCloseEnum(IntPtr hEnum);

        // PauseClusterNodeEx — the drain API (Server 2012+)
        [DllImport(CLUSAPI_DLL, SetLastError = true)]
        public static extern uint PauseClusterNodeEx(
            IntPtr hNode,
            [MarshalAs(UnmanagedType.Bool)] bool bDrainNode,
            uint dwPauseFlags,
            IntPtr hNodeDrainTarget);  // NULL = let cluster decide

        // Newer: PauseClusterNodeEx2 (Server 2016+, adds callback)
        // We'll use PauseClusterNodeEx for broader compat

        // ResumeClusterNodeEx
        [DllImport(CLUSAPI_DLL, SetLastError = true)]
        public static extern uint ResumeClusterNodeEx(
            IntPtr hNode,
            uint eResumeFailbackType,
            uint dwResumeFlagsReserved);

        // GetClusterInformation
        [DllImport(CLUSAPI_DLL, CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern uint GetClusterInformation(
            IntPtr hCluster,
            StringBuilder lpszClusterName,
            ref uint lpcchClusterName,
            IntPtr lpClusterInfo);  // CLUSTERVERSIONINFO*, can be NULL

        // Constants
        public const uint CLUSTER_ENUM_NODE = 0x00000001;
        public const uint ERROR_SUCCESS = 0;
        public const uint ERROR_NO_MORE_ITEMS = 259;

        // Pause flags
        public const uint CLUSAPI_NODE_PAUSE_REMAIN_ON_PAUSED_NODE_ON_MOVE_ERROR = 0x1;
        public const uint CLUSAPI_NODE_AVOID_PLACEMENT = 0x2;
        public const uint CLUSAPI_NODE_PAUSE_RETRY_DRAIN_ON_FAILURE = 0x4;

        // Resume failback types
        public const uint CLUSTER_NODE_RESUME_FAILBACK_TYPE_DoNotFailbackGroups = 0;
        public const uint CLUSTER_NODE_RESUME_FAILBACK_TYPE_Immediate = 1;
    }

    public enum ClusterNodeState : int
    {
        ClusterNodeStateUnknown = -1,
        ClusterNodeUp = 0,
        ClusterNodeDown = 1,
        ClusterNodePaused = 2,
        ClusterNodeJoining = 3,
    }

    // ========================================================================
    // SECTION 2: Data Models
    // ========================================================================

    public enum UpdateResultCode
    {
        NotStarted = 0,
        InProgress = 1,
        Succeeded = 2,
        SucceededWithErrors = 3,
        Failed = 4,
        Aborted = 5,
    }

    public record UpdateInfo(string KbId, string Title, long SizeMB);

    public record UpdateInstallResult(
        string KbId,
        string Title,
        UpdateResultCode ResultCode,
        int HResult,
        bool RebootRequired);

    public record NodeUpdateResult(
        string NodeName,
        bool DrainSucceeded,
        bool UpdateSucceeded,
        bool RebootSucceeded,
        bool ResumeSucceeded,
        List<UpdateInstallResult> Updates,
        string? Error,
        TimeSpan Duration);

    public record CauRunResult(
        string ClusterName,
        DateTime StartTime,
        DateTime EndTime,
        int TotalNodes,
        int SucceededNodes,
        int FailedNodes,
        List<NodeUpdateResult> NodeResults);

    public class CauOptions
    {
        public string ClusterName { get; set; } = "";
        public int BatchSize { get; set; } = 4;
        public int QuorumSafetyMargin { get; set; } = 5;
        public int CanaryCount { get; set; } = 2;
        public TimeSpan CanaryBakeTime { get; set; } = TimeSpan.FromHours(2);
        public TimeSpan DrainTimeout { get; set; } = TimeSpan.FromMinutes(15);
        public TimeSpan RebootTimeout { get; set; } = TimeSpan.FromMinutes(30);
        public TimeSpan PostRebootStabilization { get; set; } = TimeSpan.FromMinutes(5);
        public int MaxRetriesPerNode { get; set; } = 3;
        public bool ResumeFailback { get; set; } = true;
        public bool CheckStorageHealth { get; set; } = true;
        public string WuaQueryString { get; set; } = "IsInstalled=0 AND Type='Software'";
        public string? WsusServer { get; set; }
        public string[]? NodeOrder { get; set; }
        public Action<string>? Logger { get; set; }
    }

    // ========================================================================
    // SECTION 3: Cluster Operations (ClusAPI Wrapper)
    // ========================================================================

    public class ClusterOperations : IDisposable
    {
        private IntPtr _hCluster;
        private readonly string _clusterName;
        private readonly Action<string> _log;

        public ClusterOperations(string clusterName, Action<string>? logger = null)
        {
            _clusterName = clusterName;
            _log = logger ?? Console.WriteLine;

            _hCluster = ClusApi.OpenCluster(clusterName);
            if (_hCluster == IntPtr.Zero)
                throw new InvalidOperationException(
                    $"Failed to open cluster '{clusterName}'. Error: {Marshal.GetLastWin32Error()}");

            _log($"[Cluster] Connected to '{clusterName}'");
        }

        public List<string> EnumerateNodes()
        {
            var nodes = new List<string>();
            var hEnum = ClusApi.ClusterOpenEnum(_hCluster, ClusApi.CLUSTER_ENUM_NODE);
            if (hEnum == IntPtr.Zero)
                throw new InvalidOperationException(
                    $"ClusterOpenEnum failed. Error: {Marshal.GetLastWin32Error()}");

            try
            {
                uint index = 0;
                while (true)
                {
                    uint objType;
                    var nameBuf = new StringBuilder(256);
                    uint nameLen = 256;

                    uint result = ClusApi.ClusterEnum(hEnum, index, out objType, nameBuf, ref nameLen);
                    if (result == ClusApi.ERROR_NO_MORE_ITEMS) break;
                    if (result != ClusApi.ERROR_SUCCESS)
                        throw new InvalidOperationException($"ClusterEnum failed at index {index}. Error: {result}");

                    nodes.Add(nameBuf.ToString(0, (int)nameLen));
                    index++;
                }
            }
            finally
            {
                ClusApi.ClusterCloseEnum(hEnum);
            }

            _log($"[Cluster] Enumerated {nodes.Count} nodes: {string.Join(", ", nodes)}");
            return nodes;
        }

        public ClusterNodeState GetNodeState(string nodeName)
        {
            var hNode = ClusApi.OpenClusterNode(_hCluster, nodeName);
            if (hNode == IntPtr.Zero)
                throw new InvalidOperationException(
                    $"OpenClusterNode failed for '{nodeName}'. Error: {Marshal.GetLastWin32Error()}");

            try
            {
                return ClusApi.GetClusterNodeState(hNode);
            }
            finally
            {
                ClusApi.CloseClusterNode(hNode);
            }
        }

        public List<string> GetUpNodes()
        {
            return EnumerateNodes()
                .Where(n => GetNodeState(n) == ClusterNodeState.ClusterNodeUp)
                .ToList();
        }

        public void DrainNode(string nodeName, TimeSpan timeout)
        {
            _log($"[Drain] Starting drain on '{nodeName}'...");
            var hNode = ClusApi.OpenClusterNode(_hCluster, nodeName);
            if (hNode == IntPtr.Zero)
                throw new InvalidOperationException(
                    $"OpenClusterNode failed for '{nodeName}'. Error: {Marshal.GetLastWin32Error()}");

            try
            {
                uint flags = ClusApi.CLUSAPI_NODE_AVOID_PLACEMENT |
                             ClusApi.CLUSAPI_NODE_PAUSE_RETRY_DRAIN_ON_FAILURE;

                uint result = ClusApi.PauseClusterNodeEx(hNode, true, flags, IntPtr.Zero);
                if (result != ClusApi.ERROR_SUCCESS && result != 997 /* ERROR_IO_PENDING */)
                    throw new InvalidOperationException(
                        $"PauseClusterNodeEx failed for '{nodeName}'. Error: 0x{result:X8}");

                // Poll until paused or timeout
                var sw = Stopwatch.StartNew();
                while (sw.Elapsed < timeout)
                {
                    var state = ClusApi.GetClusterNodeState(hNode);
                    if (state == ClusterNodeState.ClusterNodePaused)
                    {
                        _log($"[Drain] '{nodeName}' fully drained and paused ({sw.Elapsed.TotalSeconds:F0}s)");
                        return;
                    }
                    Thread.Sleep(5000);
                    _log($"[Drain] '{nodeName}' draining... ({sw.Elapsed.TotalSeconds:F0}s)");
                }

                throw new TimeoutException(
                    $"Drain timeout ({timeout.TotalMinutes}m) exceeded for '{nodeName}'");
            }
            finally
            {
                ClusApi.CloseClusterNode(hNode);
            }
        }

        public void ResumeNode(string nodeName, bool failback)
        {
            _log($"[Resume] Resuming '{nodeName}' (failback={failback})...");
            var hNode = ClusApi.OpenClusterNode(_hCluster, nodeName);
            if (hNode == IntPtr.Zero)
                throw new InvalidOperationException(
                    $"OpenClusterNode failed for '{nodeName}'. Error: {Marshal.GetLastWin32Error()}");

            try
            {
                uint failbackType = failback
                    ? ClusApi.CLUSTER_NODE_RESUME_FAILBACK_TYPE_Immediate
                    : ClusApi.CLUSTER_NODE_RESUME_FAILBACK_TYPE_DoNotFailbackGroups;

                uint result = ClusApi.ResumeClusterNodeEx(hNode, failbackType, 0);
                if (result != ClusApi.ERROR_SUCCESS)
                    throw new InvalidOperationException(
                        $"ResumeClusterNodeEx failed for '{nodeName}'. Error: 0x{result:X8}");

                _log($"[Resume] '{nodeName}' resumed successfully");
            }
            finally
            {
                ClusApi.CloseClusterNode(hNode);
            }
        }

        public int GetQuorumNeeded(int totalNodes, bool hasWitness = true)
        {
            int totalVotes = totalNodes + (hasWitness ? 1 : 0);
            return (totalVotes / 2) + 1;
        }

        public void Dispose()
        {
            if (_hCluster != IntPtr.Zero)
            {
                ClusApi.CloseCluster(_hCluster);
                _hCluster = IntPtr.Zero;
            }
        }
    }

    // ========================================================================
    // SECTION 4: Storage Health (WMI / S2D)
    // ========================================================================

    public class StorageHealthChecker
    {
        private readonly string _clusterName;
        private readonly Action<string> _log;

        public StorageHealthChecker(string clusterName, Action<string>? logger = null)
        {
            _clusterName = clusterName;
            _log = logger ?? Console.WriteLine;
        }

        /// <summary>
        /// Check Storage Spaces Direct health via WMI.
        /// Returns true if all virtual disks are healthy and no active storage jobs.
        /// </summary>
        public bool IsStorageHealthy()
        {
            try
            {
                // Check virtual disk health status
                var scope = new ManagementScope(
                    $@"\\{_clusterName}\root\Microsoft\Windows\Storage");
                scope.Connect();

                // Query virtual disks for degraded/unhealthy status
                var vdiskQuery = new ObjectQuery(
                    "SELECT FriendlyName, HealthStatus, OperationalStatus " +
                    "FROM MSFT_VirtualDisk");
                using var vdiskSearcher = new ManagementObjectSearcher(scope, vdiskQuery);

                foreach (ManagementObject vdisk in vdiskSearcher.Get())
                {
                    var name = vdisk["FriendlyName"]?.ToString() ?? "Unknown";
                    var health = Convert.ToUInt16(vdisk["HealthStatus"]);
                    var opStatus = Convert.ToUInt16(vdisk["OperationalStatus"]);

                    // HealthStatus: 0=Healthy, 1=Warning, 2=Unhealthy
                    if (health != 0)
                    {
                        _log($"[S2D] Virtual disk '{name}' is NOT healthy (HealthStatus={health})");
                        return false;
                    }
                    // OperationalStatus: 2=OK, 0x8000+=degraded states
                    if (opStatus != 2 && opStatus != 0x8012 /* InService—rebuilding is OK if healthy */)
                    {
                        _log($"[S2D] Virtual disk '{name}' operational status {opStatus} is not OK");
                        return false;
                    }
                }

                // Check for active storage jobs (repair/rebuild)
                var jobQuery = new ObjectQuery(
                    "SELECT Name, JobState FROM MSFT_StorageJob");
                using var jobSearcher = new ManagementObjectSearcher(scope, jobQuery);

                int activeJobs = 0;
                foreach (ManagementObject job in jobSearcher.Get())
                {
                    var jobState = Convert.ToUInt16(job["JobState"]);
                    // JobState: 4=Running, 7=Completed, 2=New, 3=Starting
                    if (jobState == 4 || jobState == 2 || jobState == 3)
                    {
                        _log($"[S2D] Active storage job: {job["Name"]} (state={jobState})");
                        activeJobs++;
                    }
                }

                if (activeJobs > 0)
                {
                    _log($"[S2D] {activeJobs} active storage job(s) — waiting for completion");
                    return false;
                }

                _log("[S2D] Storage health: OK (all vdisks healthy, no active jobs)");
                return true;
            }
            catch (Exception ex)
            {
                _log($"[S2D] Storage health check failed: {ex.Message}");
                // If we can't check S2D, it might not be an S2D cluster
                // Return true but warn
                _log("[S2D] WARNING: Could not query S2D — assuming non-S2D cluster");
                return true;
            }
        }

        /// <summary>
        /// Wait for S2D storage to become healthy, with timeout.
        /// </summary>
        public bool WaitForHealthy(TimeSpan timeout, TimeSpan pollInterval)
        {
            var sw = Stopwatch.StartNew();
            while (sw.Elapsed < timeout)
            {
                if (IsStorageHealthy()) return true;
                _log($"[S2D] Waiting for storage health... ({sw.Elapsed.TotalSeconds:F0}s)");
                Thread.Sleep(pollInterval);
            }
            _log($"[S2D] Storage health timeout ({timeout.TotalMinutes}m) exceeded");
            return false;
        }
    }

    // ========================================================================
    // SECTION 5: Windows Update Agent (WUA COM Interop)
    // ========================================================================

    public class WuaUpdater
    {
        private readonly string _nodeName;
        private readonly Action<string> _log;
        private readonly string _queryString;

        public WuaUpdater(string nodeName, string queryString, Action<string>? logger = null)
        {
            _nodeName = nodeName;
            _queryString = queryString;
            _log = logger ?? Console.WriteLine;
        }

        /// <summary>
        /// Run full update cycle on a remote node using WUA COM over WMI/DCOM.
        /// For remote nodes, we invoke via PowerShell remoting since direct DCOM
        /// for WUA has known issues. For local node, we can use COM directly.
        /// </summary>
        public List<UpdateInstallResult> InstallUpdates()
        {
            _log($"[WUA] Starting update scan on '{_nodeName}'...");

            // Use PowerShell remoting for WUA — more reliable than DCOM for remote nodes
            var script = BuildWuaScript();
            var result = RunRemotePowerShell(_nodeName, script);

            if (result.ExitCode != 0)
            {
                _log($"[WUA] Remote PowerShell failed on '{_nodeName}': {result.StdErr}");
                return new List<UpdateInstallResult>
                {
                    new("REMOTE_EXEC", "Remote execution failed", UpdateResultCode.Failed,
                        result.ExitCode, false)
                };
            }

            return ParseWuaOutput(result.StdOut);
        }

        /// <summary>
        /// Scan only — return available updates without installing.
        /// </summary>
        public List<UpdateInfo> ScanUpdates()
        {
            var script = $@"
$session = New-Object -ComObject Microsoft.Update.Session
$searcher = $session.CreateUpdateSearcher()
try {{
    $result = $searcher.Search('{_queryString}')
    foreach ($u in $result.Updates) {{
        $kb = ($u.KBArticleIDs | Select-Object -First 1)
        Write-Output ""KB=$kb|TITLE=$($u.Title)|SIZE=$([math]::Round($u.MaxDownloadSize/1MB,1))""
    }}
}} catch {{
    Write-Output ""ERROR=$($_.Exception.HResult)|MSG=$($_.Exception.Message)""
}}";

            var result = RunRemotePowerShell(_nodeName, script);
            var updates = new List<UpdateInfo>();

            foreach (var line in result.StdOut.Split('\n', StringSplitOptions.RemoveEmptyEntries))
            {
                if (line.StartsWith("KB="))
                {
                    var parts = line.Split('|');
                    var kb = parts[0].Replace("KB=", "");
                    var title = parts.Length > 1 ? parts[1].Replace("TITLE=", "") : "";
                    var size = parts.Length > 2 ? long.Parse(parts[2].Replace("SIZE=", "").Trim()) : 0;
                    updates.Add(new UpdateInfo(kb, title, size));
                }
            }

            _log($"[WUA] Found {updates.Count} updates on '{_nodeName}'");
            return updates;
        }

        private string BuildWuaScript()
        {
            // This script runs locally on the remote node via Invoke-Command.
            // It uses the WUA COM API directly for maximum error visibility.
            return $@"
$ErrorActionPreference = 'Stop'
$results = @()

try {{
    $session = New-Object -ComObject Microsoft.Update.Session
    $searcher = $session.CreateUpdateSearcher()

    # Search
    Write-Host '[WUA] Searching for updates...'
    $searchResult = $searcher.Search('{_queryString}')
    $updateCount = $searchResult.Updates.Count
    Write-Host ""[WUA] Found $updateCount updates""

    if ($updateCount -eq 0) {{
        Write-Output 'NO_UPDATES'
        exit 0
    }}

    # Download
    $updatesToDownload = New-Object -ComObject Microsoft.Update.UpdateColl
    foreach ($update in $searchResult.Updates) {{
        if (-not $update.IsDownloaded) {{
            $updatesToDownload.Add($update) | Out-Null
        }}
    }}

    if ($updatesToDownload.Count -gt 0) {{
        Write-Host ""[WUA] Downloading $($updatesToDownload.Count) updates...""
        $downloader = $session.CreateUpdateDownloader()
        $downloader.Updates = $updatesToDownload
        $dlResult = $downloader.Download()
        Write-Host ""[WUA] Download result: $($dlResult.ResultCode)""
    }}

    # Install
    $updatesToInstall = New-Object -ComObject Microsoft.Update.UpdateColl
    foreach ($update in $searchResult.Updates) {{
        if ($update.IsDownloaded) {{
            $updatesToInstall.Add($update) | Out-Null
        }}
    }}

    if ($updatesToInstall.Count -eq 0) {{
        Write-Output 'DOWNLOAD_FAILED'
        exit 1
    }}

    Write-Host ""[WUA] Installing $($updatesToInstall.Count) updates...""
    $installer = $session.CreateUpdateInstaller()
    $installer.Updates = $updatesToInstall
    $installResult = $installer.Install()

    $reboot = $installResult.RebootRequired

    # Per-update results
    for ($i = 0; $i -lt $updatesToInstall.Count; $i++) {{
        $update = $updatesToInstall.Item($i)
        $perResult = $installResult.GetUpdateResult($i)
        $kb = ($update.KBArticleIDs | Select-Object -First 1)
        $rc = $perResult.ResultCode
        $hr = $perResult.HResult

        Write-Output ""RESULT|KB=$kb|TITLE=$($update.Title)|RC=$rc|HR=$hr|REBOOT=$reboot""
    }}

    Write-Output ""SUMMARY|TOTAL=$($updatesToInstall.Count)|OVERALL=$($installResult.ResultCode)|REBOOT=$reboot""

}} catch {{
    Write-Output ""EXCEPTION|HR=$($_.Exception.HResult)|MSG=$($_.Exception.Message)""
    exit 1
}}";
        }

        private List<UpdateInstallResult> ParseWuaOutput(string output)
        {
            var results = new List<UpdateInstallResult>();
            bool anyReboot = false;

            foreach (var line in output.Split('\n', StringSplitOptions.RemoveEmptyEntries))
            {
                var trimmed = line.Trim();
                if (trimmed.StartsWith("RESULT|"))
                {
                    var parts = ParsePipeSeparated(trimmed);
                    var kb = parts.GetValueOrDefault("KB", "Unknown");
                    var title = parts.GetValueOrDefault("TITLE", "");
                    var rc = Enum.Parse<UpdateResultCode>(parts.GetValueOrDefault("RC", "4"));
                    var hr = int.Parse(parts.GetValueOrDefault("HR", "0"));
                    var reboot = parts.GetValueOrDefault("REBOOT", "False") == "True";
                    anyReboot |= reboot;

                    results.Add(new UpdateInstallResult(kb, title, rc, hr, reboot));
                    _log($"[WUA] {_nodeName}: KB{kb} → {rc} (HR=0x{hr:X8})");
                }
                else if (trimmed == "NO_UPDATES")
                {
                    _log($"[WUA] {_nodeName}: No updates available");
                }
                else if (trimmed.StartsWith("EXCEPTION|"))
                {
                    var parts = ParsePipeSeparated(trimmed);
                    var msg = parts.GetValueOrDefault("MSG", "Unknown error");
                    results.Add(new UpdateInstallResult(
                        "EXCEPTION", msg, UpdateResultCode.Failed,
                        int.Parse(parts.GetValueOrDefault("HR", "-1")), false));
                }
            }

            return results;
        }

        private static Dictionary<string, string> ParsePipeSeparated(string line)
        {
            var dict = new Dictionary<string, string>();
            foreach (var part in line.Split('|'))
            {
                var eqIndex = part.IndexOf('=');
                if (eqIndex > 0)
                    dict[part[..eqIndex]] = part[(eqIndex + 1)..];
            }
            return dict;
        }

        private (int ExitCode, string StdOut, string StdErr) RunRemotePowerShell(
            string node, string script)
        {
            // Encode script as Base64 for safe transport
            var bytes = Encoding.Unicode.GetBytes(script);
            var encoded = Convert.ToBase64String(bytes);

            var psi = new ProcessStartInfo
            {
                FileName = "powershell.exe",
                Arguments = $"-NoProfile -NonInteractive -Command " +
                    $"\"Invoke-Command -ComputerName {node} -ScriptBlock " +
                    $"{{ {script.Replace("\"", "\\\"").Replace("\n", "; ")} }}\"",
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                UseShellExecute = false,
                CreateNoWindow = true,
            };

            var proc = Process.Start(psi)!;
            var stdout = proc.StandardOutput.ReadToEnd();
            var stderr = proc.StandardError.ReadToEnd();
            proc.WaitForExit(TimeSpan.FromMinutes(60));

            return (proc.ExitCode, stdout, stderr);
        }
    }

    // ========================================================================
    // SECTION 6: Remote Node Operations
    // ========================================================================

    public class RemoteNodeOps
    {
        private readonly Action<string> _log;

        public RemoteNodeOps(Action<string>? logger = null)
        {
            _log = logger ?? Console.WriteLine;
        }

        /// <summary>
        /// Initiate remote reboot and wait for node to come back online.
        /// </summary>
        public bool RebootAndWait(string nodeName, TimeSpan timeout)
        {
            _log($"[Reboot] Initiating reboot on '{nodeName}'...");

            // Initiate remote reboot
            var psi = new ProcessStartInfo
            {
                FileName = "shutdown.exe",
                Arguments = $"/r /t 30 /m \\\\{nodeName} /d p:2:4 /c \"CAU: Post-update reboot\"",
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                UseShellExecute = false,
                CreateNoWindow = true,
            };

            var proc = Process.Start(psi)!;
            proc.WaitForExit(30000);
            if (proc.ExitCode != 0)
            {
                _log($"[Reboot] shutdown.exe failed for '{nodeName}': exit code {proc.ExitCode}");
                return false;
            }

            // Wait for node to go down
            _log($"[Reboot] Waiting for '{nodeName}' to go offline...");
            Thread.Sleep(TimeSpan.FromSeconds(45));

            // Wait for node to come back
            var sw = Stopwatch.StartNew();
            while (sw.Elapsed < timeout)
            {
                if (IsNodeReachable(nodeName))
                {
                    _log($"[Reboot] '{nodeName}' is back online ({sw.Elapsed.TotalSeconds:F0}s)");
                    return true;
                }
                Thread.Sleep(10000);
                _log($"[Reboot] Waiting for '{nodeName}' to come back... ({sw.Elapsed.TotalSeconds:F0}s)");
            }

            _log($"[Reboot] TIMEOUT: '{nodeName}' did not come back within {timeout.TotalMinutes}m");
            return false;
        }

        public bool IsNodeReachable(string nodeName)
        {
            try
            {
                var psi = new ProcessStartInfo
                {
                    FileName = "powershell.exe",
                    Arguments = $"-NoProfile -Command \"Test-WSMan -ComputerName {nodeName} -ErrorAction Stop\"",
                    RedirectStandardOutput = true,
                    RedirectStandardError = true,
                    UseShellExecute = false,
                    CreateNoWindow = true,
                };

                var proc = Process.Start(psi)!;
                proc.WaitForExit(15000);
                return proc.ExitCode == 0;
            }
            catch
            {
                return false;
            }
        }

        /// <summary>
        /// Check for unexpected reboots (Event ID 6008) and BSODs (Event ID 1001).
        /// Used during canary bake period.
        /// </summary>
        public (int UnexpectedReboots, int Bsods) CheckNodeHealth(string nodeName, DateTime since)
        {
            var script = $@"
$after = [datetime]'{since:o}'
$reboots = (Get-WinEvent -ComputerName {nodeName} -FilterHashtable @{{
    LogName='System'; Id=6008; StartTime=$after
}} -ErrorAction SilentlyContinue).Count
$bsods = (Get-WinEvent -ComputerName {nodeName} -FilterHashtable @{{
    LogName='Application'; ProviderName='Windows Error Reporting'; Id=1001; StartTime=$after
}} -ErrorAction SilentlyContinue | Where-Object {{ $_.Message -match 'BugCheck' }}).Count
Write-Output ""REBOOTS=$reboots|BSODS=$bsods""
";
            var psi = new ProcessStartInfo
            {
                FileName = "powershell.exe",
                Arguments = $"-NoProfile -Command \"{script.Replace("\n", "; ")}\"",
                RedirectStandardOutput = true,
                UseShellExecute = false,
                CreateNoWindow = true,
            };

            var proc = Process.Start(psi)!;
            var output = proc.StandardOutput.ReadToEnd();
            proc.WaitForExit(30000);

            int reboots = 0, bsods = 0;
            foreach (var part in output.Split('|'))
            {
                if (part.StartsWith("REBOOTS="))
                    int.TryParse(part.Replace("REBOOTS=", "").Trim(), out reboots);
                if (part.StartsWith("BSODS="))
                    int.TryParse(part.Replace("BSODS=", "").Trim(), out bsods);
            }

            return (reboots, bsods);
        }
    }

    // ========================================================================
    // SECTION 7: CAU Orchestrator — Main Entry Point
    // ========================================================================

    public class CauOrchestrator
    {
        private readonly CauOptions _opts;
        private readonly Action<string> _log;

        public CauOrchestrator(CauOptions options)
        {
            _opts = options;
            _log = options.Logger ?? Console.WriteLine;
        }

        public CauRunResult Run()
        {
            var startTime = DateTime.UtcNow;
            var nodeResults = new ConcurrentBag<NodeUpdateResult>();

            _log("═══════════════════════════════════════════════════════════════");
            _log($"  CAU Orchestrator — Cluster: {_opts.ClusterName}");
            _log($"  Started: {startTime:yyyy-MM-dd HH:mm:ss UTC}");
            _log("═══════════════════════════════════════════════════════════════");

            using var cluster = new ClusterOperations(_opts.ClusterName, _log);
            var storage = new StorageHealthChecker(_opts.ClusterName, _log);
            var remoteOps = new RemoteNodeOps(_log);

            // 1. Enumerate nodes
            var allNodes = cluster.GetUpNodes();
            int totalNodes = allNodes.Count;

            if (_opts.NodeOrder != null && _opts.NodeOrder.Length > 0)
            {
                var ordered = _opts.NodeOrder.Where(n => allNodes.Contains(n, StringComparer.OrdinalIgnoreCase)).ToList();
                var remaining = allNodes.Except(ordered, StringComparer.OrdinalIgnoreCase).ToList();
                allNodes = ordered.Concat(remaining).ToList();
            }

            // 2. Quorum safety check
            int quorumNeeded = cluster.GetQuorumNeeded(totalNodes);
            int maxOffline = totalNodes + 1 - quorumNeeded; // +1 for witness
            int safeBatch = Math.Min(_opts.BatchSize, maxOffline - _opts.QuorumSafetyMargin);
            safeBatch = Math.Max(safeBatch, 1);

            _log($"\n[Plan] Nodes: {totalNodes}, Quorum needs: {quorumNeeded}, " +
                 $"Max offline: {maxOffline}, Safe batch size: {safeBatch}");

            // 3. Pre-flight storage health
            if (_opts.CheckStorageHealth)
            {
                _log("\n[Pre-flight] Checking storage health...");
                if (!storage.IsStorageHealthy())
                {
                    _log("[ABORT] Storage is not healthy — refusing to start updates");
                    return BuildResult(startTime, totalNodes, nodeResults);
                }
            }

            // 4. Canary phase
            if (_opts.CanaryCount > 0 && allNodes.Count > _opts.CanaryCount)
            {
                _log($"\n{'=',-60}");
                _log($"  CANARY PHASE — Updating {_opts.CanaryCount} node(s) first");
                _log($"{'=',-60}");

                var canaryNodes = allNodes.Take(_opts.CanaryCount).ToList();
                var canaryResults = UpdateBatch(cluster, storage, remoteOps, canaryNodes);

                foreach (var r in canaryResults)
                    nodeResults.Add(r);

                // Check canary health
                bool canaryFailed = canaryResults.Any(r => !r.UpdateSucceeded || !r.ResumeSucceeded);
                if (canaryFailed)
                {
                    _log("[ABORT] Canary node(s) failed — aborting fleet update");
                    return BuildResult(startTime, totalNodes, nodeResults);
                }

                // Bake period
                _log($"\n[Canary] Bake period: {_opts.CanaryBakeTime.TotalMinutes}m — monitoring for issues...");
                var bakeStart = DateTime.UtcNow;
                var bakeEnd = bakeStart + _opts.CanaryBakeTime;

                while (DateTime.UtcNow < bakeEnd)
                {
                    Thread.Sleep(TimeSpan.FromMinutes(5));
                    bool bakeOk = true;

                    foreach (var cn in canaryNodes)
                    {
                        var state = cluster.GetNodeState(cn);
                        if (state != ClusterNodeState.ClusterNodeUp)
                        {
                            _log($"[Canary] ALERT: '{cn}' is {state} during bake period!");
                            bakeOk = false;
                        }

                        var (reboots, bsods) = remoteOps.CheckNodeHealth(cn, bakeStart);
                        if (reboots > 0 || bsods > 0)
                        {
                            _log($"[Canary] ALERT: '{cn}' — {reboots} unexpected reboot(s), {bsods} BSOD(s)");
                            bakeOk = false;
                        }
                    }

                    if (!bakeOk)
                    {
                        _log("[ABORT] Canary bake period detected issues — aborting fleet update");
                        return BuildResult(startTime, totalNodes, nodeResults);
                    }

                    var remaining = bakeEnd - DateTime.UtcNow;
                    _log($"[Canary] Bake: {remaining.TotalMinutes:F0}m remaining — all canaries healthy");
                }

                _log("[Canary] Bake period completed — all canary nodes healthy. Proceeding with fleet.");
                allNodes = allNodes.Skip(_opts.CanaryCount).ToList();
            }

            // 5. Fleet update — parallel batches
            var batches = allNodes
                .Select((node, idx) => new { node, idx })
                .GroupBy(x => x.idx / safeBatch)
                .Select(g => g.Select(x => x.node).ToList())
                .ToList();

            _log($"\n{'=',-60}");
            _log($"  FLEET UPDATE — {allNodes.Count} nodes in {batches.Count} batch(es) of ≤{safeBatch}");
            _log($"{'=',-60}");

            for (int batchIdx = 0; batchIdx < batches.Count; batchIdx++)
            {
                var batch = batches[batchIdx];
                _log($"\n--- Batch {batchIdx + 1}/{batches.Count}: [{string.Join(", ", batch)}] ---");

                // Pre-batch storage health gate
                if (_opts.CheckStorageHealth)
                {
                    if (!storage.WaitForHealthy(TimeSpan.FromMinutes(30), TimeSpan.FromSeconds(30)))
                    {
                        _log($"[ABORT] Storage unhealthy before batch {batchIdx + 1} — stopping");
                        break;
                    }
                }

                var batchResults = UpdateBatch(cluster, storage, remoteOps, batch);
                foreach (var r in batchResults)
                    nodeResults.Add(r);

                bool batchFailed = batchResults.Any(r => !r.UpdateSucceeded || !r.ResumeSucceeded);
                if (batchFailed)
                {
                    _log($"[WARN] Batch {batchIdx + 1} had failures — continuing with next batch");
                    // Could choose to abort here instead:
                    // break;
                }
            }

            return BuildResult(startTime, totalNodes, nodeResults);
        }

        /// <summary>
        /// Update a single batch of nodes in parallel.
        /// </summary>
        private List<NodeUpdateResult> UpdateBatch(
            ClusterOperations cluster,
            StorageHealthChecker storage,
            RemoteNodeOps remoteOps,
            List<string> nodes)
        {
            var results = new ConcurrentBag<NodeUpdateResult>();

            // Phase 1: Drain all nodes in batch (parallel)
            _log($"[Batch] Phase 1: Draining {nodes.Count} nodes...");
            var drainResults = new ConcurrentDictionary<string, bool>();

            Parallel.ForEach(nodes, new ParallelOptions { MaxDegreeOfParallelism = nodes.Count }, node =>
            {
                try
                {
                    cluster.DrainNode(node, _opts.DrainTimeout);
                    drainResults[node] = true;
                }
                catch (Exception ex)
                {
                    _log($"[Drain] FAILED on '{node}': {ex.Message}");
                    drainResults[node] = false;
                }
            });

            // If any drain failed, resume the drained ones and abort batch
            var failedDrains = drainResults.Where(kv => !kv.Value).Select(kv => kv.Key).ToList();
            if (failedDrains.Any())
            {
                _log($"[Batch] Drain failed on: {string.Join(", ", failedDrains)}. Rolling back batch.");
                foreach (var node in drainResults.Where(kv => kv.Value).Select(kv => kv.Key))
                {
                    try { cluster.ResumeNode(node, _opts.ResumeFailback); }
                    catch (Exception ex) { _log($"[Resume] Rollback resume failed for '{node}': {ex.Message}"); }
                }

                foreach (var node in nodes)
                {
                    results.Add(new NodeUpdateResult(node, drainResults.GetValueOrDefault(node),
                        false, false, false, new(), "Batch aborted due to drain failure", TimeSpan.Zero));
                }
                return results.ToList();
            }

            // Phase 2: Wait for S2D stabilization after drain
            if (_opts.CheckStorageHealth)
            {
                _log("[Batch] Phase 1.5: Waiting for S2D stabilization after drain...");
                storage.WaitForHealthy(TimeSpan.FromMinutes(15), TimeSpan.FromSeconds(15));
            }

            // Phase 3: Install updates on all batch nodes (parallel)
            _log($"[Batch] Phase 2: Installing updates on {nodes.Count} nodes...");
            var updateResults = new ConcurrentDictionary<string, List<UpdateInstallResult>>();

            Parallel.ForEach(nodes, new ParallelOptions { MaxDegreeOfParallelism = nodes.Count }, node =>
            {
                var wua = new WuaUpdater(node, _opts.WuaQueryString, _log);
                updateResults[node] = wua.InstallUpdates();
            });

            // Phase 4: Reboot all batch nodes (parallel)
            _log($"[Batch] Phase 3: Rebooting {nodes.Count} nodes...");
            var rebootResults = new ConcurrentDictionary<string, bool>();

            bool anyNeedsReboot = updateResults.Values
                .Any(ul => ul.Any(u => u.RebootRequired));

            if (anyNeedsReboot)
            {
                Parallel.ForEach(nodes, new ParallelOptions { MaxDegreeOfParallelism = nodes.Count }, node =>
                {
                    bool needsReboot = updateResults.GetValueOrDefault(node)?
                        .Any(u => u.RebootRequired) ?? false;

                    if (needsReboot)
                    {
                        rebootResults[node] = remoteOps.RebootAndWait(node, _opts.RebootTimeout);
                    }
                    else
                    {
                        _log($"[Reboot] '{node}' — no reboot needed");
                        rebootResults[node] = true;
                    }
                });
            }
            else
            {
                _log("[Batch] No reboots needed for this batch");
                foreach (var node in nodes) rebootResults[node] = true;
            }

            // Phase 5: Post-reboot stabilization
            _log($"[Batch] Phase 3.5: Post-reboot stabilization ({_opts.PostRebootStabilization.TotalSeconds}s)...");
            Thread.Sleep(_opts.PostRebootStabilization);

            // Phase 6: Resume all batch nodes (parallel)
            _log($"[Batch] Phase 4: Resuming {nodes.Count} nodes...");
            var resumeResults = new ConcurrentDictionary<string, bool>();

            Parallel.ForEach(nodes, new ParallelOptions { MaxDegreeOfParallelism = nodes.Count }, node =>
            {
                try
                {
                    cluster.ResumeNode(node, _opts.ResumeFailback);
                    resumeResults[node] = true;
                }
                catch (Exception ex)
                {
                    _log($"[Resume] FAILED on '{node}': {ex.Message}");
                    resumeResults[node] = false;
                }
            });

            // Build results
            foreach (var node in nodes)
            {
                var updates = updateResults.GetValueOrDefault(node, new());
                bool updateOk = updates.All(u => u.ResultCode is UpdateResultCode.Succeeded
                    or UpdateResultCode.SucceededWithErrors);
                
                results.Add(new NodeUpdateResult(
                    node,
                    DrainSucceeded: drainResults.GetValueOrDefault(node),
                    UpdateSucceeded: updateOk,
                    RebootSucceeded: rebootResults.GetValueOrDefault(node, true),
                    ResumeSucceeded: resumeResults.GetValueOrDefault(node),
                    Updates: updates,
                    Error: null,
                    Duration: TimeSpan.Zero  // Could track per-node timing
                ));
            }

            return results.ToList();
        }

        private CauRunResult BuildResult(DateTime startTime, int totalNodes,
            ConcurrentBag<NodeUpdateResult> nodeResults)
        {
            var endTime = DateTime.UtcNow;
            var resultList = nodeResults.ToList();
            var succeeded = resultList.Count(r => r.UpdateSucceeded && r.ResumeSucceeded);
            var failed = resultList.Count - succeeded;

            _log("\n═══════════════════════════════════════════════════════════════");
            _log($"  CAU Run Complete — {_opts.ClusterName}");
            _log($"  Duration: {(endTime - startTime).TotalMinutes:F1} minutes");
            _log($"  Nodes: {succeeded}/{resultList.Count} succeeded, {failed} failed");
            _log("═══════════════════════════════════════════════════════════════");

            foreach (var r in resultList.OrderBy(r => r.NodeName))
            {
                var status = (r.UpdateSucceeded && r.ResumeSucceeded) ? "OK" : "FAILED";
                var updateSummary = r.Updates.Count > 0
                    ? $"{r.Updates.Count(u => u.ResultCode == UpdateResultCode.Succeeded)} installed, " +
                      $"{r.Updates.Count(u => u.ResultCode == UpdateResultCode.Failed)} failed"
                    : "no updates";
                _log($"  {r.NodeName,-20} {status,-8} [{updateSummary}]");
            }

            return new CauRunResult(_opts.ClusterName, startTime, endTime,
                totalNodes, succeeded, failed, resultList);
        }
    }

    // ========================================================================
    // SECTION 8: Program Entry Point
    // ========================================================================

    class Program
    {
        static int Main(string[] args)
        {
            var options = new CauOptions
            {
                ClusterName = args.Length > 0 ? args[0] : "YOURCLUSTER",
                BatchSize = 4,
                CanaryCount = 2,
                CanaryBakeTime = TimeSpan.FromHours(2),
                DrainTimeout = TimeSpan.FromMinutes(15),
                RebootTimeout = TimeSpan.FromMinutes(30),
                PostRebootStabilization = TimeSpan.FromMinutes(5),
                MaxRetriesPerNode = 3,
                ResumeFailback = true,
                CheckStorageHealth = true,
                WuaQueryString = "IsInstalled=0 AND Type='Software'",
                Logger = msg => Console.WriteLine($"[{DateTime.UtcNow:HH:mm:ss}] {msg}"),
            };

            // Parse simple CLI args
            for (int i = 1; i < args.Length; i++)
            {
                switch (args[i].ToLower())
                {
                    case "--batch-size" when i + 1 < args.Length:
                        options.BatchSize = int.Parse(args[++i]); break;
                    case "--canary" when i + 1 < args.Length:
                        options.CanaryCount = int.Parse(args[++i]); break;
                    case "--bake-time" when i + 1 < args.Length:
                        options.CanaryBakeTime = TimeSpan.FromMinutes(double.Parse(args[++i])); break;
                    case "--no-canary":
                        options.CanaryCount = 0; break;
                    case "--no-storage-check":
                        options.CheckStorageHealth = false; break;
                    case "--no-failback":
                        options.ResumeFailback = false; break;
                    case "--drain-timeout" when i + 1 < args.Length:
                        options.DrainTimeout = TimeSpan.FromMinutes(double.Parse(args[++i])); break;
                }
            }

            Console.WriteLine("ClusterAwareUpdater v1.0");
            Console.WriteLine($"Usage: ClusterAwareUpdater <ClusterName> [options]");
            Console.WriteLine($"  --batch-size N       Parallel batch size (default: 4)");
            Console.WriteLine($"  --canary N           Canary node count (default: 2)");
            Console.WriteLine($"  --bake-time N        Canary bake time in minutes (default: 120)");
            Console.WriteLine($"  --no-canary          Skip canary phase");
            Console.WriteLine($"  --no-storage-check   Skip S2D health checks");
            Console.WriteLine($"  --no-failback        Don't failback roles after resume");
            Console.WriteLine($"  --drain-timeout N    Drain timeout in minutes (default: 15)");
            Console.WriteLine();

            try
            {
                var orchestrator = new CauOrchestrator(options);
                var result = orchestrator.Run();
                return result.FailedNodes > 0 ? 1 : 0;
            }
            catch (Exception ex)
            {
                Console.Error.WriteLine($"FATAL: {ex.Message}");
                Console.Error.WriteLine(ex.StackTrace);
                return 2;
            }
        }
    }
}
