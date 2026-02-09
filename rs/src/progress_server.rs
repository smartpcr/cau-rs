use crate::events::CauEvent;
use crate::state::RunState;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::Json;
use axum::routing::{get, post};
use axum::Router;
use log::{info, warn};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

/// Shared run state, updated by the orchestrator at each checkpoint.
pub type SharedRunState = Arc<Mutex<Option<RunState>>>;

/// Application state shared across all HTTP handlers.
#[derive(Clone)]
struct AppState {
    run_state: SharedRunState,
    event_tx: broadcast::Sender<CauEvent>,
    state_dir: PathBuf,
    cluster: String,
}

/// Start the progress HTTP server on the given port.
/// Returns the broadcast sender so the EventBus can forward events.
/// The server runs as a background tokio task.
pub fn start(
    handle: &tokio::runtime::Handle,
    port: u16,
    run_state: SharedRunState,
    event_tx: broadcast::Sender<CauEvent>,
    state_dir: PathBuf,
    cluster: String,
) {
    let state = AppState {
        run_state,
        event_tx,
        state_dir,
        cluster,
    };

    let app = Router::new()
        .route("/api/status", get(get_status))
        .route("/api/events", get(get_events))
        .route("/api/pause", post(post_pause))
        .route("/api/resume", post(post_resume))
        .with_state(state);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    info!("[Progress] HTTP server listening on http://{}", addr);

    handle.spawn(async move {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                warn!("[Progress] Failed to bind {}: {} — progress API disabled", addr, e);
                return;
            }
        };
        if let Err(e) = axum::serve(listener, app).await {
            warn!("[Progress] Server error: {}", e);
        }
    });
}

/// GET /api/status — returns current RunState as JSON.
async fn get_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let guard = state.run_state.lock().unwrap();
    match &*guard {
        Some(rs) => Json(serde_json::to_value(rs).unwrap_or(serde_json::Value::Null)),
        None => Json(serde_json::json!({"status": "initializing"})),
    }
}

/// GET /api/events — SSE stream of CauEvents.
async fn get_events(
    State(state): State<AppState>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.event_tx.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|result| match result {
        Ok(event) => {
            let json = serde_json::to_string(&event).unwrap_or_default();
            Some(Ok(Event::default().data(json)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// POST /api/pause — set the pause signal.
async fn post_pause(State(state): State<AppState>) -> Json<serde_json::Value> {
    match RunState::request_pause(&state.state_dir, &state.cluster) {
        Ok(()) => Json(serde_json::json!({"ok": true, "message": "Pause signal set"})),
        Err(e) => Json(serde_json::json!({"ok": false, "message": format!("{:#}", e)})),
    }
}

/// POST /api/resume — clear the pause signal.
async fn post_resume(State(state): State<AppState>) -> Json<serde_json::Value> {
    match RunState::clear_pause_signal(&state.state_dir, &state.cluster) {
        Ok(()) => Json(serde_json::json!({"ok": true, "message": "Pause signal cleared"})),
        Err(e) => Json(serde_json::json!({"ok": false, "message": format!("{:#}", e)})),
    }
}
