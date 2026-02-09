use crate::clusapi;
use crate::error::CauError;
use anyhow::Result;
use log::{error, info, warn};
use std::time::{SystemTime, UNIX_EPOCH};

const LOCK_SUBKEY: &str = "CauLock";
const LOCK_VALUE_NAME: &str = "RunLock";
const LOCK_SEPARATOR: char = '|';
const STALE_THRESHOLD_SECS: u64 = 24 * 60 * 60; // 24 hours

/// Parsed lock info from the cluster registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockInfo {
    pub run_id: String,
    pub hostname: String,
    pub timestamp: u64,
}

impl LockInfo {
    pub fn parse(value: &str) -> Option<Self> {
        let parts: Vec<&str> = value.splitn(3, LOCK_SEPARATOR).collect();
        if parts.len() == 3 {
            let timestamp = parts[2].parse().ok()?;
            Some(LockInfo {
                run_id: parts[0].to_string(),
                hostname: parts[1].to_string(),
                timestamp,
            })
        } else {
            None
        }
    }

    pub fn encode(&self) -> String {
        format!(
            "{}{}{}{}{}",
            self.run_id, LOCK_SEPARATOR, self.hostname, LOCK_SEPARATOR, self.timestamp
        )
    }

    pub fn is_stale(&self) -> bool {
        let now = now_epoch();
        now.saturating_sub(self.timestamp) > STALE_THRESHOLD_SECS
    }
}

/// Distributed lock stored in the cluster registry.
/// Prevents concurrent CAU runs on the same cluster.
/// Auto-releases on Drop.
pub struct RunLock {
    cluster_name: String,
    run_id: String,
    released: bool,
}

impl RunLock {
    /// Acquire the lock. Returns error if the lock is held by another fresh run.
    pub fn acquire(cluster_name: &str) -> Result<Self> {
        let run_id = generate_run_id();
        let hostname = get_hostname();
        let now = now_epoch();

        // Check for existing lock
        if let Some(existing) = read_lock(cluster_name)? {
            if existing.is_stale() {
                warn!(
                    "[Lock] Stale lock detected (held by '{}', run '{}', >24hr ago) — overriding",
                    existing.hostname, existing.run_id,
                );
            } else {
                return Err(CauError::RunLockHeld {
                    holder: existing.hostname,
                    run_id: existing.run_id,
                    age_secs: now.saturating_sub(existing.timestamp),
                }
                .into());
            }
        }

        let lock_info = LockInfo {
            run_id: run_id.clone(),
            hostname,
            timestamp: now,
        };

        write_lock(cluster_name, &lock_info.encode())?;
        info!("[Lock] Acquired run lock: {}", run_id);

        Ok(Self {
            cluster_name: cluster_name.to_string(),
            run_id,
            released: false,
        })
    }

    /// Release the lock explicitly.
    pub fn release(&mut self) -> Result<()> {
        if self.released {
            return Ok(());
        }
        delete_lock(&self.cluster_name)?;
        self.released = true;
        info!("[Lock] Released run lock: {}", self.run_id);
        Ok(())
    }

    /// Force-remove the lock regardless of who holds it.
    pub fn force_unlock(cluster_name: &str) -> Result<()> {
        match read_lock(cluster_name)? {
            Some(info) => {
                delete_lock(cluster_name)?;
                info!(
                    "[Lock] Force-unlocked (was held by '{}', run '{}')",
                    info.hostname, info.run_id,
                );
            }
            None => {
                info!("[Lock] No lock found — nothing to unlock");
            }
        }
        Ok(())
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        if let Err(e) = self.release() {
            error!("[Lock] Failed to release lock on drop: {:#}", e);
        }
    }
}

// ---- Cluster registry helpers ----

fn read_lock(cluster_name: &str) -> Result<Option<LockInfo>> {
    let handle = clusapi::open_cluster(Some(cluster_name))?;
    let root_key = clusapi::get_cluster_key(&handle)?;

    let lock_key = match clusapi::cluster_reg_open_key(&root_key, LOCK_SUBKEY) {
        Ok(k) => k,
        Err(_) => return Ok(None), // Key doesn't exist — no lock
    };

    match clusapi::cluster_reg_get_string(&lock_key, LOCK_VALUE_NAME) {
        Ok(value) => Ok(LockInfo::parse(&value)),
        Err(_) => Ok(None), // Value doesn't exist — no lock
    }
}

fn write_lock(cluster_name: &str, value: &str) -> Result<()> {
    let handle = clusapi::open_cluster(Some(cluster_name))?;
    let root_key = clusapi::get_cluster_key(&handle)?;
    let lock_key = clusapi::cluster_reg_create_key(&root_key, LOCK_SUBKEY)?;
    clusapi::cluster_reg_set_string(&lock_key, LOCK_VALUE_NAME, value)
}

fn delete_lock(cluster_name: &str) -> Result<()> {
    let handle = clusapi::open_cluster(Some(cluster_name))?;
    let root_key = clusapi::get_cluster_key(&handle)?;
    match clusapi::cluster_reg_open_key(&root_key, LOCK_SUBKEY) {
        Ok(lock_key) => clusapi::cluster_reg_delete_value(&lock_key, LOCK_VALUE_NAME),
        Err(_) => Ok(()), // Key doesn't exist — nothing to delete
    }
}

fn generate_run_id() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("cau-{:x}", ts)
}

fn get_hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_info_parse_valid() {
        let info = LockInfo::parse("cau-abc123|NODE01|1700000000").unwrap();
        assert_eq!(info.run_id, "cau-abc123");
        assert_eq!(info.hostname, "NODE01");
        assert_eq!(info.timestamp, 1700000000);
    }

    #[test]
    fn lock_info_parse_with_extra_separators() {
        // splitn(3, '|') on "run1|host|name|999" → ["run1", "host", "name|999"]
        // "name|999" can't parse as u64 → returns None
        assert!(LockInfo::parse("run1|host|name|999").is_none());
    }

    #[test]
    fn lock_info_parse_invalid_too_few_parts() {
        assert!(LockInfo::parse("only-one-part").is_none());
        assert!(LockInfo::parse("two|parts").is_none());
    }

    #[test]
    fn lock_info_parse_invalid_timestamp() {
        assert!(LockInfo::parse("run|host|not-a-number").is_none());
    }

    #[test]
    fn lock_info_parse_empty() {
        assert!(LockInfo::parse("").is_none());
    }

    #[test]
    fn lock_info_encode_roundtrip() {
        let original = LockInfo {
            run_id: "cau-1a2b3c".to_string(),
            hostname: "MYNODE".to_string(),
            timestamp: 1700000000,
        };
        let encoded = original.encode();
        let parsed = LockInfo::parse(&encoded).unwrap();
        assert_eq!(original, parsed);
    }

    #[test]
    fn lock_info_stale_old_timestamp() {
        let info = LockInfo {
            run_id: "old".to_string(),
            hostname: "node".to_string(),
            timestamp: 0, // epoch = definitely stale
        };
        assert!(info.is_stale());
    }

    #[test]
    fn lock_info_fresh_recent_timestamp() {
        let info = LockInfo {
            run_id: "new".to_string(),
            hostname: "node".to_string(),
            timestamp: now_epoch(), // just created
        };
        assert!(!info.is_stale());
    }

    #[test]
    fn lock_info_stale_boundary() {
        let now = now_epoch();
        // Exactly at the boundary: 24hr + 1s ago → stale
        let stale = LockInfo {
            run_id: "old".to_string(),
            hostname: "node".to_string(),
            timestamp: now - STALE_THRESHOLD_SECS - 1,
        };
        assert!(stale.is_stale());

        // Just under the boundary: 24hr - 1s ago → fresh
        let fresh = LockInfo {
            run_id: "recent".to_string(),
            hostname: "node".to_string(),
            timestamp: now - STALE_THRESHOLD_SECS + 1,
        };
        assert!(!fresh.is_stale());
    }

    #[test]
    fn generate_run_id_format() {
        let id = generate_run_id();
        assert!(id.starts_with("cau-"));
        assert!(id.len() > 4); // "cau-" + at least one hex char
        // Verify hex portion
        let hex_part = &id[4..];
        assert!(hex_part.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn generate_run_id_unique() {
        let id1 = generate_run_id();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let id2 = generate_run_id();
        assert_ne!(id1, id2);
    }

    #[test]
    fn get_hostname_returns_nonempty() {
        let name = get_hostname();
        assert!(!name.is_empty());
    }
}
