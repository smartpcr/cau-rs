#[cfg(windows)]
mod imp {
    use crate::error::CauError;
    use anyhow::Result;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::*;
    use windows::Win32::Networking::Clustering::*;

    // ---- Handle wrappers with RAII Drop ----

    /// RAII wrapper for HCLUSTER. Calls CloseCluster on Drop.
    pub struct ClusterHandle(HCLUSTER);

    // SAFETY: ClusAPI handles are safe to send across threads — each thread
    // should open its own handle for mutation, but reading state is safe.
    unsafe impl Send for ClusterHandle {}
    unsafe impl Sync for ClusterHandle {}

    impl Drop for ClusterHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseCluster(self.0);
                }
            }
        }
    }

    /// RAII wrapper for HNODE. Calls CloseClusterNode on Drop.
    pub struct NodeHandle(HNODE);
    unsafe impl Send for NodeHandle {}

    impl Drop for NodeHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseClusterNode(self.0);
                }
            }
        }
    }

    /// RAII wrapper for HCLUSENUM. Calls ClusterCloseEnum on Drop.
    struct EnumHandle(HCLUSENUM);

    impl Drop for EnumHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = ClusterCloseEnum(self.0);
                }
            }
        }
    }

    // ---- Public API ----

    /// Open a connection to a cluster by name, or local cluster if None.
    pub fn open_cluster(name: Option<&str>) -> Result<ClusterHandle> {
        unsafe {
            let h = match name {
                Some(n) => {
                    let wide = to_wide(n);
                    OpenCluster(PCWSTR(wide.as_ptr()))
                }
                None => OpenCluster(PCWSTR::null()),
            };
            if h.is_invalid() {
                let err = GetLastError().0;
                return Err(CauError::ClusterOpenFailed(
                    name.unwrap_or("<local>").to_string(),
                    err,
                )
                .into());
            }
            Ok(ClusterHandle(h))
        }
    }

    /// Open a named node within a cluster.
    pub fn open_node(cluster: &ClusterHandle, node_name: &str) -> Result<NodeHandle> {
        unsafe {
            let wide = to_wide(node_name);
            let h = OpenClusterNode(cluster.0, PCWSTR(wide.as_ptr()));
            if h.is_invalid() {
                let err = GetLastError().0;
                return Err(CauError::NodeOpenFailed(node_name.to_string(), err).into());
            }
            Ok(NodeHandle(h))
        }
    }

    /// Get the current state of a cluster node.
    pub fn get_node_state(node: &NodeHandle) -> CLUSTER_NODE_STATE {
        unsafe { GetClusterNodeState(node.0) }
    }

    /// Enumerate all node names in the cluster.
    pub fn enumerate_nodes(cluster: &ClusterHandle) -> Result<Vec<String>> {
        unsafe {
            // ClusterOpenEnum takes a u32 bitfield of object types to enumerate.
            // CLUSTER_ENUM_NODE is a CLUSTER_ENUM newtype — extract .0 for the raw u32.
            let h_enum = ClusterOpenEnum(cluster.0, CLUSTER_ENUM_NODE.0 as u32);
            if h_enum.is_invalid() {
                let err = GetLastError().0;
                return Err(CauError::EnumerationFailed(0, err).into());
            }
            let h_enum = EnumHandle(h_enum); // RAII: auto-close on scope exit

            let mut nodes = Vec::new();
            let mut index: u32 = 0;

            loop {
                let mut obj_type: u32 = 0;
                // Allocate 260 wide chars (MAX_PATH) for the node name buffer
                let mut name_buf = vec![0u16; 260];
                let mut name_len: u32 = name_buf.len() as u32;

                let result = ClusterEnum(
                    h_enum.0,
                    index,
                    &mut obj_type,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                );

                if result == ERROR_NO_MORE_ITEMS.0 {
                    break;
                }
                if result != ERROR_SUCCESS.0 {
                    return Err(CauError::EnumerationFailed(index, result).into());
                }

                // Convert the returned wide string (name_len chars, no null) to String
                let name = OsString::from_wide(&name_buf[..name_len as usize])
                    .to_string_lossy()
                    .into_owned();
                nodes.push(name);
                index += 1;
            }

            Ok(nodes)
        }
    }

    /// Drain and pause a node (equivalent to Suspend-ClusterNode -Drain).
    /// Initiates the drain asynchronously; caller should poll state for completion.
    pub fn pause_node_drain(node: &NodeHandle, node_name: &str) -> Result<()> {
        unsafe {
            // CLUSAPI_NODE_AVOID_PLACEMENT (0x2) — prevent new workloads landing
            // CLUSAPI_NODE_PAUSE_RETRY_DRAIN_ON_FAILURE (0x4) — auto-retry stuck drains
            let flags: u32 = 0x2 | 0x4;

            let result = PauseClusterNodeEx(
                node.0,
                BOOL(1),          // bDrainNode = TRUE
                flags,
                HNODE::default(), // NULL target = cluster picks where to drain to
            );

            // Both ERROR_SUCCESS (0) and ERROR_IO_PENDING (997) indicate success.
            // IO_PENDING means the drain is happening asynchronously.
            if result != ERROR_SUCCESS.0 && result != 997 {
                return Err(CauError::DrainFailed(node_name.to_string(), result).into());
            }
            Ok(())
        }
    }

    /// Resume a paused node (equivalent to Resume-ClusterNode).
    pub fn resume_node(node: &NodeHandle, failback: bool, node_name: &str) -> Result<()> {
        unsafe {
            let failback_type = if failback {
                CLUSTER_NODE_RESUME_FAILBACK_TYPE_Immediate
            } else {
                CLUSTER_NODE_RESUME_FAILBACK_TYPE_DoNotFailbackGroups
            };

            let result = ResumeClusterNodeEx(node.0, failback_type, 0);
            if result != ERROR_SUCCESS.0 {
                return Err(CauError::ResumeFailed(node_name.to_string(), result).into());
            }
            Ok(())
        }
    }

    /// Is the node currently in the Up state?
    pub fn is_node_up(node: &NodeHandle) -> bool {
        get_node_state(node) == ClusterNodeUp
    }

    /// Is the node currently Paused (drain complete)?
    pub fn is_node_paused(node: &NodeHandle) -> bool {
        get_node_state(node) == ClusterNodePaused
    }

    /// Convert CLUSTER_NODE_STATE to a human-readable string.
    pub fn node_state_str(state: CLUSTER_NODE_STATE) -> &'static str {
        if state == ClusterNodeUp {
            "Up"
        } else if state == ClusterNodeDown {
            "Down"
        } else if state == ClusterNodePaused {
            "Paused"
        } else if state == ClusterNodeJoining {
            "Joining"
        } else {
            "Unknown"
        }
    }

    // ---- Internal helpers ----

    /// Convert a Rust &str to a null-terminated wide (UTF-16) string.
    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(windows)]
pub use imp::*;

// Stubs for non-Windows (allows cargo check on Linux/macOS).
#[cfg(not(windows))]
mod stub {
    use anyhow::Result;

    pub struct ClusterHandle;
    pub struct NodeHandle;

    pub fn open_cluster(_name: Option<&str>) -> Result<ClusterHandle> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn open_node(_cluster: &ClusterHandle, _node_name: &str) -> Result<NodeHandle> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn enumerate_nodes(_cluster: &ClusterHandle) -> Result<Vec<String>> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn pause_node_drain(_node: &NodeHandle, _node_name: &str) -> Result<()> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn resume_node(_node: &NodeHandle, _failback: bool, _node_name: &str) -> Result<()> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn is_node_up(_node: &NodeHandle) -> bool {
        false
    }

    pub fn is_node_paused(_node: &NodeHandle) -> bool {
        false
    }

    pub fn node_state_str(_state: i32) -> &'static str {
        "Unknown"
    }

    pub fn get_node_state(_node: &NodeHandle) -> i32 {
        -1
    }
}

#[cfg(not(windows))]
pub use stub::*;
