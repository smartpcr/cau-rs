/// Windows Event Log (ETW) event sink.
///
/// Registers the "ClusterAwareUpdater" event source and writes structured events
/// using ReportEventW. On non-Windows platforms, returns None (no-op).
///
/// Event IDs:
///   1001 — Run lifecycle (started, completed, paused, recovered)
///   1002 — Node update result (per-node success/failure)
///   1003 — Error (classified errors with remediation hints)
use crate::events::{CauEvent, EventLevel, EventSink};

#[cfg(windows)]
mod platform {
    use super::*;
    use std::sync::Arc;
    use windows::core::PCWSTR;
    use windows::Win32::System::EventLog::{
        DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_ERROR_TYPE,
        EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE,
    };

    const SOURCE_NAME: &str = "ClusterAwareUpdater";

    // Event IDs
    const EVENT_RUN_LIFECYCLE: u32 = 1001;
    const EVENT_NODE_RESULT: u32 = 1002;
    const EVENT_ERROR: u32 = 1003;

    pub struct EtwEventSink {
        handle: Arc<EtwHandle>,
    }

    struct EtwHandle {
        raw: windows::Win32::System::EventLog::EventSourceHandle,
    }

    // SAFETY: EventSourceHandle is thread-safe — ReportEventW can be called from any thread.
    unsafe impl Send for EtwHandle {}
    unsafe impl Sync for EtwHandle {}

    impl Drop for EtwHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = DeregisterEventSource(self.raw);
            }
        }
    }

    impl EtwEventSink {
        pub fn new() -> Option<Self> {
            let source_wide: Vec<u16> = SOURCE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
            let handle = unsafe { RegisterEventSourceW(PCWSTR::null(), PCWSTR(source_wide.as_ptr())) };
            match handle {
                Ok(h) if !h.is_invalid() => Some(Self {
                    handle: Arc::new(EtwHandle { raw: h }),
                }),
                _ => {
                    log::warn!("[ETW] Failed to register event source '{}' — ETW disabled", SOURCE_NAME);
                    None
                }
            }
        }

        fn event_type(level: &EventLevel) -> u32 {
            match level {
                EventLevel::Info => EVENTLOG_INFORMATION_TYPE.0 as u32,
                EventLevel::Warn => EVENTLOG_WARNING_TYPE.0 as u32,
                EventLevel::Error => EVENTLOG_ERROR_TYPE.0 as u32,
            }
        }

        fn event_id(category: &str) -> u32 {
            if category.starts_with("run.") {
                EVENT_RUN_LIFECYCLE
            } else if category.starts_with("node.") && category.contains("completed") {
                EVENT_NODE_RESULT
            } else if category == "error" {
                EVENT_ERROR
            } else {
                EVENT_RUN_LIFECYCLE
            }
        }
    }

    impl EventSink for EtwEventSink {
        fn emit(&self, event: &CauEvent) {
            let msg = format!(
                "[{}] {} | {} | {}",
                event.category,
                event.message,
                event.node.as_deref().unwrap_or("-"),
                event.data,
            );
            let msg_wide: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
            let strings = [PCWSTR(msg_wide.as_ptr())];

            unsafe {
                let _ = ReportEventW(
                    self.handle.raw,
                    Self::event_type(&event.level),
                    0, // category
                    Self::event_id(&event.category),
                    None, // user SID
                    Some(&strings),
                    None, // raw data
                );
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub struct EtwEventSink;

    impl EtwEventSink {
        pub fn new() -> Option<Self> {
            None // ETW is Windows-only
        }
    }

    impl EventSink for EtwEventSink {
        fn emit(&self, _event: &CauEvent) {}
    }
}

pub use platform::EtwEventSink;
