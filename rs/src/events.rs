use chrono::Utc;
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::sync::Mutex;

// ---- Core types ----

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventLevel {
    Info,
    Warn,
    Error,
}

impl std::fmt::Display for EventLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EventLevel::Info => write!(f, "INFO"),
            EventLevel::Warn => write!(f, "WARN"),
            EventLevel::Error => write!(f, "ERROR"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CauEvent {
    pub timestamp: String,
    pub run_id: String,
    pub level: EventLevel,
    pub category: String,
    pub node: Option<String>,
    pub message: String,
    pub data: serde_json::Value,
}

// ---- EventSink trait ----

pub trait EventSink: Send + Sync {
    fn emit(&self, event: &CauEvent);
}

// ---- JsonFileEventSink ----

pub struct JsonFileEventSink {
    writer: Mutex<BufWriter<File>>,
}

impl JsonFileEventSink {
    pub fn new(path: &str) -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            writer: Mutex::new(BufWriter::new(file)),
        })
    }
}

impl EventSink for JsonFileEventSink {
    fn emit(&self, event: &CauEvent) {
        if let Ok(mut w) = self.writer.lock() {
            if let Ok(json) = serde_json::to_string(event) {
                let _ = writeln!(w, "{}", json);
                let _ = w.flush();
            }
        }
    }
}

// ---- StderrEventSink ----

pub struct StderrEventSink;

impl EventSink for StderrEventSink {
    fn emit(&self, event: &CauEvent) {
        eprintln!("[{}] [{}] {}", event.level, event.category, event.message);
    }
}

// ---- CompositeEventSink ----

pub struct CompositeEventSink {
    sinks: Vec<Box<dyn EventSink>>,
}

impl CompositeEventSink {
    pub fn new(sinks: Vec<Box<dyn EventSink>>) -> Self {
        Self { sinks }
    }
}

impl EventSink for CompositeEventSink {
    fn emit(&self, event: &CauEvent) {
        for sink in &self.sinks {
            sink.emit(event);
        }
    }
}

// ---- BroadcastEventSink ----

pub struct BroadcastEventSink {
    sender: tokio::sync::broadcast::Sender<CauEvent>,
}

impl BroadcastEventSink {
    pub fn new(sender: tokio::sync::broadcast::Sender<CauEvent>) -> Self {
        Self { sender }
    }
}

impl EventSink for BroadcastEventSink {
    fn emit(&self, event: &CauEvent) {
        let _ = self.sender.send(event.clone());
    }
}

// ---- EventBus ----

pub struct EventBus {
    sinks: Vec<Box<dyn EventSink>>,
    run_id: String,
}

// Safety: all sinks are Send + Sync, run_id is String
unsafe impl Send for EventBus {}
unsafe impl Sync for EventBus {}

impl EventBus {
    pub fn new(run_id: &str) -> Self {
        Self {
            sinks: Vec::new(),
            run_id: run_id.to_string(),
        }
    }

    pub fn add_sink(&mut self, sink: Box<dyn EventSink>) {
        self.sinks.push(sink);
    }

    pub fn emit(
        &self,
        level: EventLevel,
        category: &str,
        node: Option<&str>,
        message: &str,
        data: serde_json::Value,
    ) {
        if self.sinks.is_empty() {
            return;
        }
        let event = CauEvent {
            timestamp: Utc::now().to_rfc3339(),
            run_id: self.run_id.clone(),
            level,
            category: category.to_string(),
            node: node.map(|s| s.to_string()),
            message: message.to_string(),
            data,
        };
        for sink in &self.sinks {
            sink.emit(&event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex as StdMutex};

    /// A test sink that collects events into a shared vec.
    struct CollectorSink {
        events: Arc<StdMutex<Vec<CauEvent>>>,
    }

    impl EventSink for CollectorSink {
        fn emit(&self, event: &CauEvent) {
            self.events.lock().unwrap().push(event.clone());
        }
    }

    #[test]
    fn json_file_sink_writes_valid_jsonl() {
        let dir = std::env::temp_dir().join("cau_test_events");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("test.jsonl");
        let _ = std::fs::remove_file(&path);

        let sink = JsonFileEventSink::new(path.to_str().unwrap()).unwrap();
        let event = CauEvent {
            timestamp: "2025-01-01T00:00:00Z".into(),
            run_id: "test-run".into(),
            level: EventLevel::Info,
            category: "test.event".into(),
            node: Some("NODE1".into()),
            message: "hello world".into(),
            data: json!({"key": "value"}),
        };
        sink.emit(&event);
        sink.emit(&event);

        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(parsed["run_id"], "test-run");
            assert_eq!(parsed["category"], "test.event");
            assert_eq!(parsed["node"], "NODE1");
            assert_eq!(parsed["data"]["key"], "value");
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn composite_sink_fans_out() {
        let events1 = Arc::new(StdMutex::new(Vec::new()));
        let events2 = Arc::new(StdMutex::new(Vec::new()));

        let sink = CompositeEventSink::new(vec![
            Box::new(CollectorSink { events: events1.clone() }),
            Box::new(CollectorSink { events: events2.clone() }),
        ]);

        let event = CauEvent {
            timestamp: "2025-01-01T00:00:00Z".into(),
            run_id: "test".into(),
            level: EventLevel::Warn,
            category: "test.fanout".into(),
            node: None,
            message: "fan out".into(),
            data: json!({}),
        };
        sink.emit(&event);

        assert_eq!(events1.lock().unwrap().len(), 1);
        assert_eq!(events2.lock().unwrap().len(), 1);
    }

    #[test]
    fn event_bus_builds_correct_events() {
        let events = Arc::new(StdMutex::new(Vec::new()));
        let mut bus = EventBus::new("run-123");
        bus.add_sink(Box::new(CollectorSink { events: events.clone() }));

        bus.emit(
            EventLevel::Info,
            "run.started",
            None,
            "Run started",
            json!({"cluster": "MYCLUSTER"}),
        );
        bus.emit(
            EventLevel::Error,
            "node.drain_failed",
            Some("NODE1"),
            "Drain failed",
            json!({"reason": "timeout"}),
        );

        let collected = events.lock().unwrap();
        assert_eq!(collected.len(), 2);

        assert_eq!(collected[0].run_id, "run-123");
        assert_eq!(collected[0].category, "run.started");
        assert!(collected[0].node.is_none());
        assert!(!collected[0].timestamp.is_empty());

        assert_eq!(collected[1].category, "node.drain_failed");
        assert_eq!(collected[1].node.as_deref(), Some("NODE1"));
        assert_eq!(collected[1].data["reason"], "timeout");
    }

    #[test]
    fn event_bus_no_sinks_is_noop() {
        let bus = EventBus::new("run-456");
        // Should not panic
        bus.emit(EventLevel::Info, "test", None, "noop", json!({}));
    }
}
