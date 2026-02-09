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

    // ---- Group / Network / CSV enumeration ----

    /// RAII wrapper for HGROUP. Calls CloseClusterGroup on Drop.
    pub struct GroupHandle(HGROUP);
    unsafe impl Send for GroupHandle {}

    impl Drop for GroupHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseClusterGroup(self.0);
                }
            }
        }
    }

    /// RAII wrapper for HNETWORK. Calls CloseClusterNetwork on Drop.
    pub struct NetworkHandle(HNETWORK);
    unsafe impl Send for NetworkHandle {}

    impl Drop for NetworkHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseClusterNetwork(self.0);
                }
            }
        }
    }

    /// Generic enumeration: list names of a given cluster object type.
    fn enumerate_by_type(cluster: &ClusterHandle, enum_type: u32) -> Result<Vec<String>> {
        unsafe {
            let h_enum = ClusterOpenEnum(cluster.0, enum_type);
            if h_enum.is_invalid() {
                let err = GetLastError().0;
                return Err(CauError::EnumerationFailed(0, err).into());
            }
            let h_enum = EnumHandle(h_enum);

            let mut names = Vec::new();
            let mut index: u32 = 0;

            loop {
                let mut obj_type: u32 = 0;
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

                let name = OsString::from_wide(&name_buf[..name_len as usize])
                    .to_string_lossy()
                    .into_owned();
                names.push(name);
                index += 1;
            }

            Ok(names)
        }
    }

    /// Enumerate all cluster group names.
    pub fn enumerate_groups(cluster: &ClusterHandle) -> Result<Vec<String>> {
        enumerate_by_type(cluster, CLUSTER_ENUM_GROUP.0 as u32)
    }

    /// Enumerate all cluster network names.
    pub fn enumerate_networks(cluster: &ClusterHandle) -> Result<Vec<String>> {
        enumerate_by_type(cluster, CLUSTER_ENUM_NETWORK.0 as u32)
    }

    /// Enumerate all Cluster Shared Volume resource names.
    pub fn enumerate_csvs(cluster: &ClusterHandle) -> Result<Vec<String>> {
        enumerate_by_type(cluster, CLUSTER_ENUM_SHARED_VOLUME_RESOURCE.0 as u32)
    }

    /// Open a cluster group by name.
    pub fn open_group(cluster: &ClusterHandle, name: &str) -> Result<GroupHandle> {
        unsafe {
            let wide = to_wide(name);
            let h = OpenClusterGroup(cluster.0, PCWSTR(wide.as_ptr()));
            if h.is_invalid() {
                let err = GetLastError().0;
                return Err(anyhow::anyhow!(
                    "OpenClusterGroup('{}') failed: error {:#010X}",
                    name,
                    err
                ));
            }
            Ok(GroupHandle(h))
        }
    }

    /// Group state + owner node.
    pub struct GroupStateInfo {
        pub state: &'static str,
        pub owner_node: String,
    }

    /// Get the state and owner node of a cluster group.
    pub fn get_group_state_info(group: &GroupHandle) -> GroupStateInfo {
        unsafe {
            let mut node_buf = vec![0u16; 260];
            let mut node_len: u32 = node_buf.len() as u32;

            let state = GetClusterGroupState(
                group.0,
                PWSTR(node_buf.as_mut_ptr()),
                Some(&mut node_len),
            );

            let owner = OsString::from_wide(&node_buf[..node_len as usize])
                .to_string_lossy()
                .into_owned();

            let state_str = group_state_str(state);
            GroupStateInfo {
                state: state_str,
                owner_node: owner,
            }
        }
    }

    fn group_state_str(state: CLUSTER_GROUP_STATE) -> &'static str {
        if state == ClusterGroupOnline {
            "Online"
        } else if state == ClusterGroupOffline {
            "Offline"
        } else if state == ClusterGroupFailed {
            "Failed"
        } else if state == ClusterGroupPartialOnline {
            "PartialOnline"
        } else if state == ClusterGroupPending {
            "Pending"
        } else {
            "Unknown"
        }
    }

    /// Open a cluster network by name.
    pub fn open_network(cluster: &ClusterHandle, name: &str) -> Result<NetworkHandle> {
        unsafe {
            let wide = to_wide(name);
            let h = OpenClusterNetwork(cluster.0, PCWSTR(wide.as_ptr()));
            if h.is_invalid() {
                let err = GetLastError().0;
                return Err(anyhow::anyhow!(
                    "OpenClusterNetwork('{}') failed: error {:#010X}",
                    name,
                    err
                ));
            }
            Ok(NetworkHandle(h))
        }
    }

    /// Move a cluster group to the best available node (cluster decides target).
    /// Returns Ok(()) on success.
    pub fn move_cluster_group(group: &GroupHandle, group_name: &str) -> Result<()> {
        unsafe {
            // NULL destination = let the cluster pick the best available node
            let result = MoveClusterGroup(group.0, HNODE::default());
            if result != ERROR_SUCCESS.0 && result != 997 {
                // 997 = ERROR_IO_PENDING — move is in progress
                return Err(anyhow::anyhow!(
                    "MoveClusterGroup('{}') failed: error {:#010X}",
                    group_name,
                    result
                ));
            }
            Ok(())
        }
    }

    /// List groups currently owned by a specific node.
    pub fn groups_on_node(
        cluster: &ClusterHandle,
        node_name: &str,
    ) -> Result<Vec<String>> {
        let all_groups = enumerate_groups(cluster)?;
        let mut on_node = Vec::new();
        for name in &all_groups {
            if let Ok(gh) = open_group(cluster, name) {
                let info = get_group_state_info(&gh);
                if info.owner_node.eq_ignore_ascii_case(node_name) {
                    on_node.push(name.clone());
                }
            }
        }
        Ok(on_node)
    }

    /// Get the state of a cluster network as a string.
    pub fn get_network_state(network: &NetworkHandle) -> &'static str {
        unsafe {
            let state = GetClusterNetworkState(network.0);
            if state == ClusterNetworkUp {
                "Up"
            } else if state == ClusterNetworkDown {
                "Down"
            } else if state == ClusterNetworkPartitioned {
                "Partitioned"
            } else if state == ClusterNetworkUnavailable {
                "Unavailable"
            } else {
                "Unknown"
            }
        }
    }

    // ---- Cluster Registry ----

    use windows::Win32::System::Registry::{HKEY, KEY_ALL_ACCESS, REG_SZ};

    /// RAII wrapper for HKEY from cluster registry. Calls ClusterRegCloseKey on Drop.
    pub struct ClusterRegKey(HKEY);
    unsafe impl Send for ClusterRegKey {}

    impl Drop for ClusterRegKey {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = ClusterRegCloseKey(self.0);
                }
            }
        }
    }

    /// Open the root cluster registry key.
    pub fn get_cluster_key(cluster: &ClusterHandle) -> Result<ClusterRegKey> {
        unsafe {
            let hkey = GetClusterKey(cluster.0, KEY_ALL_ACCESS.0);
            if hkey.is_invalid() {
                let err = GetLastError().0;
                return Err(anyhow::anyhow!(
                    "GetClusterKey failed: error {:#010X}",
                    err
                ));
            }
            Ok(ClusterRegKey(hkey))
        }
    }

    /// Create or open a subkey under a cluster registry key.
    pub fn cluster_reg_create_key(
        parent: &ClusterRegKey,
        subkey: &str,
    ) -> Result<ClusterRegKey> {
        unsafe {
            let wide = to_wide(subkey);
            let mut hkey = HKEY::default();
            let mut disposition: u32 = 0;
            let result = ClusterRegCreateKey(
                parent.0,
                PCWSTR(wide.as_ptr()),
                0,                    // REG_OPTION_NON_VOLATILE
                KEY_ALL_ACCESS.0,
                std::ptr::null(),     // no custom security
                &mut hkey,
                &mut disposition,
            );
            if result != 0 {
                return Err(anyhow::anyhow!(
                    "ClusterRegCreateKey('{}') failed: error {:#010X}",
                    subkey,
                    result as u32,
                ));
            }
            Ok(ClusterRegKey(hkey))
        }
    }

    /// Open an existing subkey under a cluster registry key.
    pub fn cluster_reg_open_key(
        parent: &ClusterRegKey,
        subkey: &str,
    ) -> Result<ClusterRegKey> {
        unsafe {
            let wide = to_wide(subkey);
            let mut hkey = HKEY::default();
            let result = ClusterRegOpenKey(
                parent.0,
                PCWSTR(wide.as_ptr()),
                KEY_ALL_ACCESS.0,
                &mut hkey,
            );
            if result != 0 {
                return Err(anyhow::anyhow!(
                    "ClusterRegOpenKey('{}') failed: error {:#010X}",
                    subkey,
                    result as u32,
                ));
            }
            Ok(ClusterRegKey(hkey))
        }
    }

    /// Set a REG_SZ string value in the cluster registry.
    pub fn cluster_reg_set_string(
        key: &ClusterRegKey,
        name: &str,
        value: &str,
    ) -> Result<()> {
        unsafe {
            let wide_name = to_wide(name);
            let wide_value = to_wide(value);
            let byte_len = (wide_value.len() * 2) as u32;
            let result = ClusterRegSetValue(
                key.0,
                PCWSTR(wide_name.as_ptr()),
                REG_SZ.0,
                Some(std::slice::from_raw_parts(
                    wide_value.as_ptr() as *const u8,
                    byte_len as usize,
                )),
            );
            if result != 0 {
                return Err(anyhow::anyhow!(
                    "ClusterRegSetValue('{}') failed: error {:#010X}",
                    name,
                    result,
                ));
            }
            Ok(())
        }
    }

    /// Get a REG_SZ string value from the cluster registry.
    pub fn cluster_reg_get_string(key: &ClusterRegKey, name: &str) -> Result<String> {
        unsafe {
            let wide_name = to_wide(name);
            let mut value_type: u32 = 0;
            let mut buf = vec![0u8; 1024];
            let mut data_len: u32 = buf.len() as u32;

            let result = ClusterRegQueryValue(
                key.0,
                PCWSTR(wide_name.as_ptr()),
                Some(&mut value_type),
                Some(buf.as_mut_ptr()),
                Some(&mut data_len),
            );
            if result != 0 {
                return Err(anyhow::anyhow!(
                    "ClusterRegQueryValue('{}') failed: error {:#010X}",
                    name,
                    result as u32,
                ));
            }

            // Convert UTF-16LE bytes to String
            let wide: Vec<u16> = buf[..data_len as usize]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            // Strip null terminator if present
            let trimmed = if wide.last() == Some(&0) {
                &wide[..wide.len() - 1]
            } else {
                &wide
            };
            Ok(OsString::from_wide(trimmed).to_string_lossy().into_owned())
        }
    }

    /// Delete a value from the cluster registry.
    pub fn cluster_reg_delete_value(key: &ClusterRegKey, name: &str) -> Result<()> {
        unsafe {
            let wide_name = to_wide(name);
            let result = ClusterRegDeleteValue(key.0, PCWSTR(wide_name.as_ptr()));
            // 2 = ERROR_FILE_NOT_FOUND — value already absent, not an error
            if result != 0 && result != 2 {
                return Err(anyhow::anyhow!(
                    "ClusterRegDeleteValue('{}') failed: error {:#010X}",
                    name,
                    result,
                ));
            }
            Ok(())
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
    pub struct ClusterRegKey;
    pub struct GroupHandle;
    pub struct NetworkHandle;

    pub struct GroupStateInfo {
        pub state: &'static str,
        pub owner_node: String,
    }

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

    pub fn enumerate_groups(_cluster: &ClusterHandle) -> Result<Vec<String>> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn enumerate_networks(_cluster: &ClusterHandle) -> Result<Vec<String>> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn enumerate_csvs(_cluster: &ClusterHandle) -> Result<Vec<String>> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn open_group(_cluster: &ClusterHandle, _name: &str) -> Result<GroupHandle> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn get_group_state_info(_group: &GroupHandle) -> GroupStateInfo {
        GroupStateInfo {
            state: "Unknown",
            owner_node: String::new(),
        }
    }

    pub fn open_network(_cluster: &ClusterHandle, _name: &str) -> Result<NetworkHandle> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn get_network_state(_network: &NetworkHandle) -> &'static str {
        "Unknown"
    }

    pub fn move_cluster_group(_group: &GroupHandle, _group_name: &str) -> Result<()> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn groups_on_node(_cluster: &ClusterHandle, _node_name: &str) -> Result<Vec<String>> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn get_cluster_key(_cluster: &ClusterHandle) -> Result<ClusterRegKey> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn cluster_reg_create_key(
        _parent: &ClusterRegKey,
        _subkey: &str,
    ) -> Result<ClusterRegKey> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn cluster_reg_open_key(
        _parent: &ClusterRegKey,
        _subkey: &str,
    ) -> Result<ClusterRegKey> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn cluster_reg_set_string(
        _key: &ClusterRegKey,
        _name: &str,
        _value: &str,
    ) -> Result<()> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn cluster_reg_get_string(_key: &ClusterRegKey, _name: &str) -> Result<String> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }

    pub fn cluster_reg_delete_value(_key: &ClusterRegKey, _name: &str) -> Result<()> {
        anyhow::bail!("ClusAPI is only available on Windows")
    }
}

#[cfg(not(windows))]
pub use stub::*;
