//! The core's own application handle: shared state, events and runtime.
//!
//! Commands and background services are written against [`AppHandle`] and
//! [`State`], which mirror the parts of a UI framework's handle they need, so
//! the same code runs inside the desktop app and in the headless daemon. A
//! host (desktop window, control API) attaches [`EventSink`]s to receive the
//! events and calls commands through [`crate::dispatch`].

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use lr_events::{EventSink, SharedEventSink};
use parking_lot::RwLock;
use serde::Serialize;

use crate::dispatch::CommandError;

/// Shared state of type `T`, looked up by type from an [`AppHandle`].
///
/// Owns a reference, so it stays valid across `await` and after the core
/// that produced it stopped.
pub struct State<'a, T: Send + Sync + 'static> {
    value: Arc<T>,
    _lifetime: PhantomData<&'a ()>,
}

impl<T: Send + Sync + 'static> State<'_, T> {
    fn new(value: Arc<T>) -> Self {
        Self {
            value,
            _lifetime: PhantomData,
        }
    }

    pub fn inner(&self) -> &T {
        &self.value
    }
}

impl<T: Send + Sync + 'static> Deref for State<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: Send + Sync + 'static> Clone for State<'_, T> {
    fn clone(&self) -> Self {
        Self::new(self.value.clone())
    }
}

/// An event delivered to an in-process listener.
#[derive(Debug, Clone)]
pub struct Event {
    payload: Arc<str>,
}

impl Event {
    /// The JSON-serialized payload.
    pub fn payload(&self) -> &str {
        &self.payload
    }
}

type Listener = Arc<dyn Fn(Event) + Send + Sync>;

/// Identifies an attached sink, for [`AppHandle::detach_sink`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkId(u64);

struct Inner {
    state: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    listeners: RwLock<HashMap<String, Vec<Listener>>>,
    sinks: RwLock<Vec<(SinkId, SharedEventSink)>>,
    next_sink: AtomicU64,
    /// UIs that currently show a tray icon; see [`AppHandle::watch_tray`].
    tray_viewers: AtomicUsize,
    runtime: tokio::runtime::Handle,
}

/// Handle onto a running core. Cheap to clone.
#[derive(Clone)]
pub struct AppHandle(Arc<Inner>);

impl AppHandle {
    /// An empty handle whose tasks run on `runtime`.
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self(Arc::new(Inner {
            state: RwLock::default(),
            listeners: RwLock::default(),
            sinks: RwLock::default(),
            next_sink: AtomicU64::new(1),
            tray_viewers: AtomicUsize::new(0),
            runtime,
        }))
    }

    /// Version of the running LocalRouter build.
    pub fn version(&self) -> &'static str {
        crate::VERSION
    }

    /// The runtime every core task runs on.
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.0.runtime
    }

    /// Register shared state. The first value of a type stays, as commands
    /// may already hold it; returns whether `value` was stored.
    pub fn manage<T: Send + Sync + 'static>(&self, value: T) -> bool {
        let mut state = self.0.state.write();
        let slot = state.entry(TypeId::of::<T>());
        match slot {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Arc::new(value));
                true
            }
        }
    }

    pub fn try_state<T: Send + Sync + 'static>(&self) -> Option<State<'_, T>> {
        let value = self.0.state.read().get(&TypeId::of::<T>())?.clone();
        value.downcast::<T>().ok().map(State::new)
    }

    /// Shared state that is known to exist.
    ///
    /// # Panics
    /// If `T` was never registered or the core has stopped.
    pub fn state<T: Send + Sync + 'static>(&self) -> State<'_, T> {
        self.try_state().unwrap_or_else(|| {
            panic!(
                "core state {} is not registered",
                std::any::type_name::<T>()
            )
        })
    }

    /// State for a command argument: missing state is reported to the caller.
    pub(crate) fn command_state<T: Send + Sync + 'static>(
        &self,
        command: &str,
    ) -> Result<State<'static, T>, CommandError> {
        let value = self
            .0
            .state
            .read()
            .get(&TypeId::of::<T>())
            .cloned()
            .and_then(|value| value.downcast::<T>().ok());
        value.map(State::new).ok_or_else(|| {
            tracing::warn!(
                "Command {command} needs {}, which is not available",
                std::any::type_name::<T>()
            );
            CommandError::message(format!("{command} is not available on this server"))
        })
    }

    /// Emit an event to in-process listeners and every attached sink.
    pub fn emit<S: Serialize>(&self, event: &str, payload: S) -> Result<(), serde_json::Error> {
        self.deliver(event, serde_json::to_string(&payload)?);
        Ok(())
    }

    fn deliver(&self, event: &str, payload_json: String) {
        // Listeners may emit, listen, or spawn: run them outside the locks
        // and inside the core's runtime, whatever thread emitted.
        let listeners = self.0.listeners.read().get(event).cloned();
        if let Some(listeners) = listeners {
            let _runtime = self.0.runtime.enter();
            let delivered = Event {
                payload: Arc::from(payload_json.as_str()),
            };
            for listener in listeners {
                listener(delivered.clone());
            }
        }
        let sinks = self.0.sinks.read().clone();
        for (_, sink) in sinks {
            sink.emit_json(event, payload_json.clone());
        }
    }

    /// Run `handler` for every `event` until the core stops.
    pub fn listen<F>(&self, event: impl Into<String>, handler: F)
    where
        F: Fn(Event) + Send + Sync + 'static,
    {
        self.0
            .listeners
            .write()
            .entry(event.into())
            .or_default()
            .push(Arc::new(handler));
    }

    /// Deliver every event to `sink` until it is detached.
    pub fn attach_sink(&self, sink: SharedEventSink) -> SinkId {
        let id = SinkId(self.0.next_sink.fetch_add(1, Ordering::Relaxed));
        self.0.sinks.write().push((id, sink));
        id
    }

    pub fn detach_sink(&self, id: SinkId) {
        self.0.sinks.write().retain(|(attached, _)| *attached != id);
    }

    /// Declare that a UI shows the tray icon while the guard lives. Without
    /// one, the core skips computing icon and menu updates nobody can see.
    pub fn watch_tray(&self) -> TrayWatch {
        self.0.tray_viewers.fetch_add(1, Ordering::AcqRel);
        TrayWatch(self.clone())
    }

    pub fn tray_is_watched(&self) -> bool {
        self.0.tray_viewers.load(Ordering::Acquire) > 0
    }

    /// Drop all state, listeners and sinks. They refer back to the handle,
    /// so a stopped core is only freed once this breaks the cycles.
    pub(crate) fn clear(&self) {
        let listeners = std::mem::take(&mut *self.0.listeners.write());
        let sinks = std::mem::take(&mut *self.0.sinks.write());
        let state = std::mem::take(&mut *self.0.state.write());
        // Dropped outside the locks: destructors may use the handle.
        drop((listeners, sinks, state));
    }
}

/// Core crates emit through the handle, so their events reach in-process
/// listeners as well as the UI.
impl EventSink for AppHandle {
    fn emit_json(&self, event: &str, payload_json: String) {
        self.deliver(event, payload_json);
    }
}

/// See [`AppHandle::watch_tray`].
pub struct TrayWatch(AppHandle);

impl Drop for TrayWatch {
    fn drop(&mut self) {
        self.0 .0.tray_viewers.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_events::RecordingSink;

    fn handle() -> (tokio::runtime::Runtime, AppHandle) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let app = AppHandle::new(runtime.handle().clone());
        (runtime, app)
    }

    #[test]
    fn state_is_found_by_type_and_survives_clear() {
        let (_runtime, app) = handle();
        assert!(app.try_state::<u32>().is_none());
        assert!(app.manage(7u32));
        assert!(!app.manage(8u32), "the first value stays");
        let held = app.state::<u32>();
        app.clear();
        assert_eq!(*held, 7);
        assert!(app.try_state::<u32>().is_none());
    }

    #[test]
    fn events_reach_listeners_and_sinks_with_the_same_payload() {
        let (_runtime, app) = handle();
        let sink = RecordingSink::new();
        let id = app.attach_sink(sink.clone());
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let log = seen.clone();
        app.listen("changed", move |event| {
            log.lock().push(event.payload().to_string())
        });

        app.emit("changed", serde_json::json!({"a": 1})).unwrap();
        assert_eq!(seen.lock().as_slice(), [r#"{"a":1}"#]);
        assert_eq!(sink.named("changed")[0].payload_json, r#"{"a":1}"#);

        app.detach_sink(id);
        app.emit("changed", ()).unwrap();
        assert_eq!(sink.events().len(), 1);
        assert_eq!(seen.lock().len(), 2);
    }

    #[test]
    fn listeners_can_emit_and_spawn_from_a_thread_outside_the_runtime() {
        let (runtime, app) = handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = parking_lot::Mutex::new(Some(tx));
        let inner = app.clone();
        app.listen("first", move |_| inner.emit("second", ()).unwrap());
        app.listen("second", move |_| {
            let tx = tx.lock().take();
            tokio::spawn(async move { tx.map(|tx| tx.send(())) });
        });
        app.emit("first", ()).unwrap();
        runtime.block_on(rx).unwrap();
    }

    #[test]
    fn clear_releases_state_that_refers_back_to_the_handle() {
        let (_runtime, app) = handle();
        let probe = Arc::new(());
        app.manage((app.clone(), probe.clone()));
        let captured = (app.clone(), probe.clone());
        app.listen("x", move |_| {
            let _ = &captured;
        });
        assert_eq!(Arc::strong_count(&probe), 3);
        app.clear();
        assert_eq!(Arc::strong_count(&probe), 1);
    }

    #[test]
    fn tray_is_watched_while_a_guard_lives() {
        let (_runtime, app) = handle();
        assert!(!app.tray_is_watched());
        let watch = app.watch_tray();
        assert!(app.tray_is_watched());
        drop(watch);
        assert!(!app.tray_is_watched());
    }
}
