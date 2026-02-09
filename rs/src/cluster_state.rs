use crate::clusapi;
use anyhow::Result;
use log::{error, info, warn};
use serde::Serialize;

/// Snapshot of cluster groups, networks, and CSVs at a point in time.
#[derive(Debug, Clone, Serialize)]
pub struct ClusterSnapshot {
    pub groups: Vec<GroupState>,
    pub networks: Vec<NetworkState>,
    pub csv_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GroupState {
    pub name: String,
    pub state: String,
    pub owner_node: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NetworkState {
    pub name: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeSeverity {
    /// Owner moved — expected during drain/resume.
    Warning,
    /// State degraded or resource disappeared — potential problem.
    Critical,
}

#[derive(Debug, Clone)]
pub struct StateChange {
    pub resource_type: &'static str,
    pub name: String,
    pub field: String,
    pub before: String,
    pub after: String,
    pub severity: ChangeSeverity,
}

impl std::fmt::Display for StateChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let level = match self.severity {
            ChangeSeverity::Warning => "WARN",
            ChangeSeverity::Critical => "CRIT",
        };
        write!(
            f,
            "[{}] {} '{}': {} changed from '{}' to '{}'",
            level, self.resource_type, self.name, self.field, self.before, self.after
        )
    }
}

impl ClusterSnapshot {
    /// Capture the current state of all groups, networks, and CSVs.
    pub fn capture(cluster_name: &str) -> Result<Self> {
        let handle = clusapi::open_cluster(Some(cluster_name))?;

        // Groups: enumerate names, then get state + owner for each.
        let group_names = clusapi::enumerate_groups(&handle)?;
        let mut groups = Vec::with_capacity(group_names.len());
        for name in &group_names {
            match clusapi::open_group(&handle, name) {
                Ok(gh) => {
                    let info = clusapi::get_group_state_info(&gh);
                    groups.push(GroupState {
                        name: name.clone(),
                        state: info.state.to_string(),
                        owner_node: info.owner_node,
                    });
                }
                Err(e) => {
                    warn!("[Snapshot] Could not open group '{}': {:#}", name, e);
                    groups.push(GroupState {
                        name: name.clone(),
                        state: "Unknown".to_string(),
                        owner_node: String::new(),
                    });
                }
            }
        }

        // Networks: enumerate names, then get state for each.
        let network_names = clusapi::enumerate_networks(&handle)?;
        let mut networks = Vec::with_capacity(network_names.len());
        for name in &network_names {
            match clusapi::open_network(&handle, name) {
                Ok(nh) => {
                    let state = clusapi::get_network_state(&nh).to_string();
                    networks.push(NetworkState {
                        name: name.clone(),
                        state,
                    });
                }
                Err(e) => {
                    warn!("[Snapshot] Could not open network '{}': {:#}", name, e);
                    networks.push(NetworkState {
                        name: name.clone(),
                        state: "Unknown".to_string(),
                    });
                }
            }
        }

        // CSVs: enumerate names only.
        let csv_names = clusapi::enumerate_csvs(&handle).unwrap_or_default();

        Ok(ClusterSnapshot {
            groups,
            networks,
            csv_names,
        })
    }

    /// Compare two snapshots and return a list of changes.
    pub fn diff(&self, after: &ClusterSnapshot) -> Vec<StateChange> {
        let mut changes = Vec::new();

        // --- Groups ---
        diff_groups(&self.groups, &after.groups, &mut changes);

        // --- Networks ---
        diff_networks(&self.networks, &after.networks, &mut changes);

        // --- CSVs ---
        diff_csv_names(&self.csv_names, &after.csv_names, &mut changes);

        changes
    }

    /// Log the snapshot contents.
    pub fn log_summary(&self, label: &str) {
        info!(
            "[Snapshot:{}] {} groups, {} networks, {} CSVs",
            label,
            self.groups.len(),
            self.networks.len(),
            self.csv_names.len()
        );
    }
}

fn diff_groups(before: &[GroupState], after: &[GroupState], changes: &mut Vec<StateChange>) {
    // Check for groups that disappeared.
    for bg in before {
        if !after.iter().any(|ag| ag.name.eq_ignore_ascii_case(&bg.name)) {
            changes.push(StateChange {
                resource_type: "ClusterGroup",
                name: bg.name.clone(),
                field: "existence".into(),
                before: "present".into(),
                after: "missing".into(),
                severity: ChangeSeverity::Critical,
            });
        }
    }
    // Check for groups that appeared (unexpected).
    for ag in after {
        if !before.iter().any(|bg| bg.name.eq_ignore_ascii_case(&ag.name)) {
            changes.push(StateChange {
                resource_type: "ClusterGroup",
                name: ag.name.clone(),
                field: "existence".into(),
                before: "missing".into(),
                after: "present".into(),
                severity: ChangeSeverity::Warning,
            });
        }
    }
    // Check state and owner changes for groups present in both.
    for bg in before {
        if let Some(ag) = after.iter().find(|ag| ag.name.eq_ignore_ascii_case(&bg.name)) {
            if bg.state != ag.state {
                let severity = if ag.state == "Failed" || ag.state == "Offline" {
                    ChangeSeverity::Critical
                } else {
                    ChangeSeverity::Warning
                };
                changes.push(StateChange {
                    resource_type: "ClusterGroup",
                    name: bg.name.clone(),
                    field: "state".into(),
                    before: bg.state.clone(),
                    after: ag.state.clone(),
                    severity,
                });
            }
            if !bg.owner_node.eq_ignore_ascii_case(&ag.owner_node) {
                changes.push(StateChange {
                    resource_type: "ClusterGroup",
                    name: bg.name.clone(),
                    field: "owner".into(),
                    before: bg.owner_node.clone(),
                    after: ag.owner_node.clone(),
                    severity: ChangeSeverity::Warning,
                });
            }
        }
    }
}

fn diff_networks(before: &[NetworkState], after: &[NetworkState], changes: &mut Vec<StateChange>) {
    for bn in before {
        if !after.iter().any(|an| an.name.eq_ignore_ascii_case(&bn.name)) {
            changes.push(StateChange {
                resource_type: "ClusterNetwork",
                name: bn.name.clone(),
                field: "existence".into(),
                before: "present".into(),
                after: "missing".into(),
                severity: ChangeSeverity::Critical,
            });
        }
    }
    for an in after {
        if !before.iter().any(|bn| bn.name.eq_ignore_ascii_case(&an.name)) {
            changes.push(StateChange {
                resource_type: "ClusterNetwork",
                name: an.name.clone(),
                field: "existence".into(),
                before: "missing".into(),
                after: "present".into(),
                severity: ChangeSeverity::Warning,
            });
        }
    }
    for bn in before {
        if let Some(an) = after.iter().find(|an| an.name.eq_ignore_ascii_case(&bn.name)) {
            if bn.state != an.state {
                let severity = if an.state != "Up" {
                    ChangeSeverity::Critical
                } else {
                    ChangeSeverity::Warning
                };
                changes.push(StateChange {
                    resource_type: "ClusterNetwork",
                    name: bn.name.clone(),
                    field: "state".into(),
                    before: bn.state.clone(),
                    after: an.state.clone(),
                    severity,
                });
            }
        }
    }
}

fn diff_csv_names(before: &[String], after: &[String], changes: &mut Vec<StateChange>) {
    for name in before {
        if !after.iter().any(|a| a.eq_ignore_ascii_case(name)) {
            changes.push(StateChange {
                resource_type: "CSV",
                name: name.clone(),
                field: "existence".into(),
                before: "present".into(),
                after: "missing".into(),
                severity: ChangeSeverity::Critical,
            });
        }
    }
    for name in after {
        if !before.iter().any(|b| b.eq_ignore_ascii_case(name)) {
            changes.push(StateChange {
                resource_type: "CSV",
                name: name.clone(),
                field: "existence".into(),
                before: "missing".into(),
                after: "present".into(),
                severity: ChangeSeverity::Warning,
            });
        }
    }
}

/// Returns true if any change is Critical.
pub fn has_critical_changes(changes: &[StateChange]) -> bool {
    changes.iter().any(|c| c.severity == ChangeSeverity::Critical)
}

/// Log all changes and return whether any are critical.
pub fn log_and_evaluate_changes(changes: &[StateChange]) -> bool {
    if changes.is_empty() {
        info!("[Snapshot] No state changes detected — cluster stable");
        return false;
    }

    for change in changes {
        match change.severity {
            ChangeSeverity::Warning => warn!("[Snapshot] {}", change),
            ChangeSeverity::Critical => error!("[Snapshot] {}", change),
        }
    }

    has_critical_changes(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_group(name: &str, state: &str, owner: &str) -> GroupState {
        GroupState {
            name: name.to_string(),
            state: state.to_string(),
            owner_node: owner.to_string(),
        }
    }

    fn make_network(name: &str, state: &str) -> NetworkState {
        NetworkState {
            name: name.to_string(),
            state: state.to_string(),
        }
    }

    #[test]
    fn diff_identical_snapshots_returns_empty() {
        let snap = ClusterSnapshot {
            groups: vec![make_group("G1", "Online", "NODE1")],
            networks: vec![make_network("Net1", "Up")],
            csv_names: vec!["CSV1".to_string()],
        };
        let changes = snap.diff(&snap);
        assert!(changes.is_empty());
    }

    #[test]
    fn diff_detects_group_owner_change() {
        let before = ClusterSnapshot {
            groups: vec![make_group("G1", "Online", "NODE1")],
            networks: vec![],
            csv_names: vec![],
        };
        let after = ClusterSnapshot {
            groups: vec![make_group("G1", "Online", "NODE2")],
            networks: vec![],
            csv_names: vec![],
        };
        let changes = before.diff(&after);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].field, "owner");
        assert_eq!(changes[0].severity, ChangeSeverity::Warning);
    }

    #[test]
    fn diff_detects_group_state_degraded() {
        let before = ClusterSnapshot {
            groups: vec![make_group("G1", "Online", "NODE1")],
            networks: vec![],
            csv_names: vec![],
        };
        let after = ClusterSnapshot {
            groups: vec![make_group("G1", "Failed", "NODE1")],
            networks: vec![],
            csv_names: vec![],
        };
        let changes = before.diff(&after);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].field, "state");
        assert_eq!(changes[0].severity, ChangeSeverity::Critical);
    }

    #[test]
    fn diff_detects_group_disappeared() {
        let before = ClusterSnapshot {
            groups: vec![make_group("G1", "Online", "NODE1"), make_group("G2", "Online", "NODE2")],
            networks: vec![],
            csv_names: vec![],
        };
        let after = ClusterSnapshot {
            groups: vec![make_group("G1", "Online", "NODE1")],
            networks: vec![],
            csv_names: vec![],
        };
        let changes = before.diff(&after);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].name, "G2");
        assert_eq!(changes[0].field, "existence");
        assert_eq!(changes[0].severity, ChangeSeverity::Critical);
    }

    #[test]
    fn diff_detects_network_state_change() {
        let before = ClusterSnapshot {
            groups: vec![],
            networks: vec![make_network("Net1", "Up")],
            csv_names: vec![],
        };
        let after = ClusterSnapshot {
            groups: vec![],
            networks: vec![make_network("Net1", "Down")],
            csv_names: vec![],
        };
        let changes = before.diff(&after);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].resource_type, "ClusterNetwork");
        assert_eq!(changes[0].severity, ChangeSeverity::Critical);
    }

    #[test]
    fn diff_detects_csv_disappeared() {
        let before = ClusterSnapshot {
            groups: vec![],
            networks: vec![],
            csv_names: vec!["CSV1".to_string(), "CSV2".to_string()],
        };
        let after = ClusterSnapshot {
            groups: vec![],
            networks: vec![],
            csv_names: vec!["CSV1".to_string()],
        };
        let changes = before.diff(&after);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].resource_type, "CSV");
        assert_eq!(changes[0].name, "CSV2");
        assert_eq!(changes[0].severity, ChangeSeverity::Critical);
    }

    #[test]
    fn diff_case_insensitive_names() {
        let before = ClusterSnapshot {
            groups: vec![make_group("MyGroup", "Online", "NODE1")],
            networks: vec![],
            csv_names: vec!["CSV1".to_string()],
        };
        let after = ClusterSnapshot {
            groups: vec![make_group("mygroup", "Online", "NODE1")],
            networks: vec![],
            csv_names: vec!["csv1".to_string()],
        };
        let changes = before.diff(&after);
        // Names match case-insensitively, owner is same → no changes
        assert!(changes.is_empty());
    }

    #[test]
    fn diff_multiple_changes() {
        let before = ClusterSnapshot {
            groups: vec![
                make_group("G1", "Online", "NODE1"),
                make_group("G2", "Online", "NODE2"),
            ],
            networks: vec![make_network("Net1", "Up"), make_network("Net2", "Up")],
            csv_names: vec!["CSV1".to_string()],
        };
        let after = ClusterSnapshot {
            groups: vec![
                make_group("G1", "Offline", "NODE1"),
                make_group("G2", "Online", "NODE3"),
            ],
            networks: vec![make_network("Net1", "Down")],
            csv_names: vec!["CSV1".to_string(), "CSV2".to_string()],
        };
        let changes = before.diff(&after);
        // G1 state: Online→Offline (Critical)
        // G2 owner: NODE2→NODE3 (Warning)
        // Net2 disappeared (Critical)
        // Net1 state: Up→Down (Critical)
        // CSV2 appeared (Warning)
        assert_eq!(changes.len(), 5);
        assert!(has_critical_changes(&changes));
    }

    #[test]
    fn has_critical_changes_empty() {
        assert!(!has_critical_changes(&[]));
    }

    #[test]
    fn has_critical_changes_warnings_only() {
        let changes = vec![StateChange {
            resource_type: "ClusterGroup",
            name: "G1".into(),
            field: "owner".into(),
            before: "N1".into(),
            after: "N2".into(),
            severity: ChangeSeverity::Warning,
        }];
        assert!(!has_critical_changes(&changes));
    }

    #[test]
    fn state_change_display() {
        let change = StateChange {
            resource_type: "ClusterGroup",
            name: "G1".into(),
            field: "state".into(),
            before: "Online".into(),
            after: "Failed".into(),
            severity: ChangeSeverity::Critical,
        };
        let s = format!("{}", change);
        assert!(s.contains("CRIT"));
        assert!(s.contains("G1"));
        assert!(s.contains("Online"));
        assert!(s.contains("Failed"));
    }
}
