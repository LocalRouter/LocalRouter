//! Delivers core events to the desktop webview.

use std::sync::Arc;

use lr_events::{EventSink, SharedEventSink};
use tauri::{AppHandle, Emitter};

/// An [`EventSink`] that emits each event to every webview of the app.
///
/// Payloads arrive already serialized and are forwarded with
/// [`Emitter::emit_str`], which is what [`Emitter::emit`] does after
/// serializing, so the frontend receives the same JSON as before.
pub struct TauriEventSink {
    app: AppHandle,
}

impl TauriEventSink {
    pub fn shared(app: AppHandle) -> SharedEventSink {
        Arc::new(Self { app })
    }
}

impl EventSink for TauriEventSink {
    fn emit_json(&self, event: &str, payload_json: String) {
        if let Err(e) = self.app.emit_str(event, payload_json) {
            tracing::warn!("Failed to emit {event} event: {e}");
        }
    }
}
