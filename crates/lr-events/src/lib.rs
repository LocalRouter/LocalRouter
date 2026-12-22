//! Host-agnostic event delivery for LocalRouter core crates.
//!
//! Core crates (config, server, providers, monitoring, …) notify whatever UI
//! is attached — the desktop webview, or a remote UI connected to a headless
//! daemon — through an [`EventSink`]. They never depend on a UI framework.
//!
//! Payloads travel as serialized JSON. [`EventSinkExt::emit`] serializes with
//! `serde_json::to_string`, exactly as Tauri's `Emitter::emit` does, so a
//! sink that forwards the string unchanged delivers byte-identical payloads.

use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde::Serialize;

/// Receives events from the core.
pub trait EventSink: Send + Sync {
    /// Deliver `event` with an already-serialized JSON payload.
    ///
    /// Implementations must not block for long: events are emitted from
    /// request paths and background tasks. Delivery failures are the sink's
    /// to log; callers do not act on them.
    fn emit_json(&self, event: &str, payload_json: String);
}

impl<F> EventSink for F
where
    F: Fn(&str, String) + Send + Sync,
{
    fn emit_json(&self, event: &str, payload_json: String) {
        self(event, payload_json)
    }
}

/// A shared, type-erased sink.
pub type SharedEventSink = Arc<dyn EventSink>;

/// Typed emission on top of [`EventSink::emit_json`].
pub trait EventSinkExt {
    /// Serialize `payload` and deliver it. A payload that cannot be
    /// serialized is logged and dropped.
    fn emit<T: Serialize + ?Sized>(&self, event: &str, payload: &T);
}

impl<S: EventSink + ?Sized> EventSinkExt for S {
    fn emit<T: Serialize + ?Sized>(&self, event: &str, payload: &T) {
        match serde_json::to_string(payload) {
            Ok(json) => self.emit_json(event, json),
            Err(e) => tracing::warn!("Failed to serialize payload for event {event}: {e}"),
        }
    }
}

/// A late-bound, shareable sink slot.
///
/// Core objects are built before the host attaches its sink, so they hold an
/// `EventSlot` and the host fills it in later. Clones share the same slot:
/// setting the sink on one is visible through all of them.
#[derive(Clone, Default)]
pub struct EventSlot(Arc<RwLock<Option<SharedEventSink>>>);

impl EventSlot {
    /// An empty slot; events are dropped until [`EventSlot::set`] is called.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach (or replace) the sink.
    pub fn set(&self, sink: SharedEventSink) {
        *self.0.write() = Some(sink);
    }

    /// Detach the sink; later events are dropped.
    pub fn clear(&self) {
        *self.0.write() = None;
    }

    /// Whether a sink is attached.
    pub fn is_set(&self) -> bool {
        self.0.read().is_some()
    }

    /// The attached sink, if any.
    pub fn get(&self) -> Option<SharedEventSink> {
        self.0.read().clone()
    }

    /// Serialize and deliver `payload`. Returns `false` when no sink is
    /// attached (the event is dropped).
    pub fn emit<T: Serialize + ?Sized>(&self, event: &str, payload: &T) -> bool {
        // Clone the Arc out so the sink runs without holding the lock.
        match self.get() {
            Some(sink) => {
                sink.emit(event, payload);
                true
            }
            None => false,
        }
    }

    /// Deliver an already-serialized JSON payload. Returns `false` when no
    /// sink is attached.
    pub fn emit_json(&self, event: &str, payload_json: String) -> bool {
        match self.get() {
            Some(sink) => {
                sink.emit_json(event, payload_json);
                true
            }
            None => false,
        }
    }
}

impl std::fmt::Debug for EventSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventSlot")
            .field("set", &self.is_set())
            .finish()
    }
}

/// One event captured by [`RecordingSink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedEvent {
    pub event: String,
    pub payload_json: String,
}

impl RecordedEvent {
    /// The payload parsed as JSON.
    pub fn payload(&self) -> serde_json::Value {
        serde_json::from_str(&self.payload_json).expect("recorded payload is valid JSON")
    }
}

/// A sink that keeps every event, for tests.
#[derive(Default)]
pub struct RecordingSink {
    events: Mutex<Vec<RecordedEvent>>,
}

impl RecordingSink {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// All events received so far, in order.
    pub fn events(&self) -> Vec<RecordedEvent> {
        self.events.lock().clone()
    }

    /// Events received so far with the given name, in order.
    pub fn named(&self, event: &str) -> Vec<RecordedEvent> {
        self.events
            .lock()
            .iter()
            .filter(|e| e.event == event)
            .cloned()
            .collect()
    }
}

impl EventSink for RecordingSink {
    fn emit_json(&self, event: &str, payload_json: String) {
        self.events.lock().push(RecordedEvent {
            event: event.to_string(),
            payload_json,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn emit_serializes_like_serde_json_to_string() {
        let sink = RecordingSink::new();
        sink.emit("a", &json!({"x": 1, "y": [true, null]}));
        sink.emit("b", "plain string");
        sink.emit("c", &());
        let events = sink.events();
        assert_eq!(events[0].payload_json, r#"{"x":1,"y":[true,null]}"#);
        // A string payload stays a JSON string, as Tauri delivers it.
        assert_eq!(events[1].payload_json, r#""plain string""#);
        assert_eq!(events[2].payload_json, "null");
    }

    #[test]
    fn unserializable_payload_is_dropped() {
        let sink = RecordingSink::new();
        let mut map = std::collections::HashMap::new();
        map.insert(vec![1u8], 1u8); // non-string keys cannot become JSON
        sink.emit("bad", &map);
        assert!(sink.events().is_empty());
    }

    #[test]
    fn empty_slot_drops_events() {
        let slot = EventSlot::new();
        assert!(!slot.is_set());
        assert!(!slot.emit("x", &1));
        assert!(!slot.emit_json("x", "1".into()));
    }

    #[test]
    fn clones_share_the_slot() {
        let slot = EventSlot::new();
        let clone = slot.clone();
        let sink = RecordingSink::new();
        slot.set(sink.clone());
        assert!(clone.emit("shared", &42));
        assert_eq!(sink.named("shared")[0].payload(), json!(42));

        clone.clear();
        assert!(!slot.is_set());
        assert!(!slot.emit("shared", &43));
        assert_eq!(sink.named("shared").len(), 1);
    }

    #[test]
    fn closure_is_a_sink() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let slot = EventSlot::new();
        slot.set(Arc::new(move |event: &str, json: String| {
            seen2.lock().push((event.to_string(), json));
        }));
        slot.emit_json("raw", "{\"k\":1}".into());
        assert_eq!(
            seen.lock().as_slice(),
            &[("raw".to_string(), "{\"k\":1}".to_string())]
        );
    }
}
