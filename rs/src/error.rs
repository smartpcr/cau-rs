use thiserror::Error;

#[derive(Error, Debug)]
pub enum CauError {
    #[error("Failed to open cluster '{0}': win32 error {1:#010X}")]
    ClusterOpenFailed(String, u32),

    #[error("Failed to open node '{0}': win32 error {1:#010X}")]
    NodeOpenFailed(String, u32),

    #[error("Cluster enumeration failed at index {0}: error {1:#010X}")]
    EnumerationFailed(u32, u32),

    #[error("Drain timeout ({0:.0}s) exceeded for node '{1}'")]
    DrainTimeout(f64, String),

    #[error("PauseClusterNodeEx failed for node '{0}': error {1:#010X}")]
    DrainFailed(String, u32),

    #[error("ResumeClusterNodeEx failed for node '{0}': error {1:#010X}")]
    ResumeFailed(String, u32),

    #[error("Storage not healthy — refusing to proceed")]
    StorageUnhealthy,

    #[error(
        "CAU run lock held by '{holder}' (run '{run_id}', {age_secs}s ago). \
         Use --force-unlock to override."
    )]
    RunLockHeld {
        holder: String,
        run_id: String,
        age_secs: u64,
    },
}
