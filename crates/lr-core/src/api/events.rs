//! The event stream.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use lr_control::{Grant, ServerEvent, HEARTBEAT_EVENT, HEARTBEAT_SECS, RESYNC_EVENT};
use lr_events::EventSink;
use lr_server::GatewayConnection;
use parking_lot::Mutex;
use serde::Deserialize;
use tokio::sync::Notify;

use super::routes::Stop;
use super::{Caller, ControlApi};
use crate::host::{AppHandle, SinkId};

/// A UI this far behind reloads instead.
const MAX_PENDING: usize = 2000;
const MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Pending {
    events: VecDeque<(String, String)>,
    bytes: usize,
    /// Events were dropped since the last `take`.
    lost: bool,
}

/// Events on their way to one UI.
struct Queue {
    grants: Mutex<Vec<Grant>>,
    pending: Mutex<Pending>,
    ready: Notify,
}

impl Queue {
    fn new(grants: Vec<Grant>) -> Self {
        Self {
            grants: Mutex::new(grants),
            pending: Mutex::default(),
            ready: Notify::new(),
        }
    }

    fn take(&self) -> Pending {
        std::mem::take(&mut *self.pending.lock())
    }
}

impl EventSink for Queue {
    fn emit_json(&self, event: &str, payload_json: String) {
        let Some(payload) = visible(event, payload_json, &self.grants.lock()) else {
            return;
        };
        let mut pending = self.pending.lock();
        // Most events only say that something changed. Once is enough.
        if pending
            .events
            .iter()
            .any(|(name, waiting)| name == event && *waiting == payload)
        {
            return;
        }
        pending.bytes += payload.len();
        pending.events.push_back((event.to_string(), payload));
        if pending.events.len() > MAX_PENDING || pending.bytes > MAX_PENDING_BYTES {
            *pending = Pending {
                lost: true,
                ..Pending::default()
            };
        }
        drop(pending);
        self.ready.notify_one();
    }
}

/// The payload a holder of `grants` may see, or `None` to withhold the event.
fn visible(event: &str, payload: String, grants: &[Grant]) -> Option<String> {
    let has = |grant| grants.contains(&grant);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| event.starts_with(prefix));
    let ends = |suffixes: &[&str]| suffixes.iter().any(|suffix| event.ends_with(suffix));
    if starts(&["approval-", "firewall-approval-", "push-approvals-"]) {
        return has(Grant::Intercept).then_some(payload);
    }
    if starts(&[
        "monitor",
        "llm-",
        "mcp-log-",
        "client-activity",
        "guardrail-",
        "metrics-",
        "sse-connection-",
        "memory-",
    ]) {
        return has(Grant::Monitor).then_some(payload);
    }
    if event == "config-changed" {
        // Carries the whole configuration. That it changed is no secret.
        let whole = has(Grant::Configuration) && has(Grant::Secrets);
        return Some(if whole { payload } else { "null".into() });
    }
    let known = ends(&[
        "-changed",
        "-progress",
        "-complete",
        "-completed",
        "-finished",
        "-failed",
        "-started",
        "-loaded",
        "-reloaded",
        "-conflict",
    ]);
    // An event nobody classified may carry anything.
    let everything = Grant::ALL.iter().all(|grant| has(*grant));
    Some(if known || everything {
        payload
    } else {
        "null".into()
    })
}

/// Stops the delivery when the stream is dropped.
struct Attached {
    app: AppHandle,
    sink: SinkId,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.app.detach_sink(self.sink);
    }
}

#[derive(Deserialize)]
pub(super) struct Options {
    #[serde(default)]
    tray: bool,
}

fn line(event: &str, payload: String, into: &mut Vec<u8>) {
    if serde_json::to_writer(&mut *into, &ServerEvent::new(event, payload)).is_ok() {
        into.push(b'\n');
    }
}

pub(super) async fn stream(
    State(api): State<Arc<ControlApi>>,
    Query(options): Query<Options>,
    ConnectInfo(connection): ConnectInfo<GatewayConnection>,
    Extension(Stop(stop)): Extension<Stop>,
    caller: Caller,
    headers: HeaderMap,
) -> Response {
    let token = super::routes::token(&headers)
        .unwrap_or_default()
        .to_string();
    let peer = connection.peer.ip();
    tracing::info!(%peer, "{} connected a UI", caller.name);

    let queue = Arc::new(Queue::new(caller.grants));
    let mut tokens_changed = api.tokens_changed.subscribe();
    // The token may have changed since it was checked.
    tokens_changed.mark_changed();
    let attached = Attached {
        sink: api.app.attach_sink(queue.clone()),
        app: api.app.clone(),
    };
    let watch = options
        .tray
        .then(|| crate::control::tray::watch_tray(&api.app));

    let events = async_stream::stream! {
        let _held = (attached, watch);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(HEARTBEAT_SECS));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let mut chunk = Vec::new();
            // The first tick is immediate: it tells the UI that it is attached.
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                _ = tokens_changed.changed() => {
                    let Some(caller) = api.authenticate(&token, peer) else { break };
                    *queue.grants.lock() = caller.grants;
                    continue;
                }
                _ = heartbeat.tick() => line(HEARTBEAT_EVENT, "null".into(), &mut chunk),
                () = queue.ready.notified() => {
                    let pending = queue.take();
                    if pending.lost {
                        line(RESYNC_EVENT, "null".into(), &mut chunk);
                    }
                    for (event, payload) in pending.events {
                        line(&event, payload, &mut chunk);
                    }
                }
            }
            if !chunk.is_empty() {
                yield Ok::<_, std::convert::Infallible>(chunk);
            }
        }
    };
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(events),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(pending: &Pending) -> Vec<&str> {
        pending.events.iter().map(|(name, _)| &**name).collect()
    }

    #[test]
    fn repeated_changes_are_told_once() {
        let queue = Queue::new(Grant::ALL.to_vec());
        queue.emit_json("clients-changed", "null".into());
        queue.emit_json("models-changed", "null".into());
        queue.emit_json("clients-changed", "null".into());
        queue.emit_json("clients-changed", "1".into());
        let pending = queue.take();
        assert_eq!(
            names(&pending),
            ["clients-changed", "models-changed", "clients-changed"]
        );
        queue.emit_json("clients-changed", "null".into());
        assert_eq!(names(&queue.take()), ["clients-changed"]);
    }

    #[test]
    fn a_ui_that_falls_behind_is_told_so() {
        let queue = Queue::new(Grant::ALL.to_vec());
        for i in 0..=MAX_PENDING {
            queue.emit_json("metrics-updated", i.to_string());
        }
        queue.emit_json("models-changed", "null".into());
        let pending = queue.take();
        assert!(pending.lost);
        assert_eq!(names(&pending), ["models-changed"]);
        assert!(!queue.take().lost);
    }

    #[test]
    fn events_follow_the_grants() {
        let seen = |event: &str, grants: &[Grant]| visible(event, "1".into(), grants);
        let read = [Grant::Read];
        assert_eq!(seen("approval-requested", &read), None);
        assert_eq!(seen("firewall-approval-ended", &read), None);
        assert_eq!(seen("llm-log-entry", &read), None);
        assert_eq!(seen("monitor-event-created", &read), None);
        assert_eq!(seen("clients-changed", &read).unwrap(), "1");
        assert_eq!(seen("config-changed", &read).unwrap(), "null");
        assert_eq!(seen("something-new", &read).unwrap(), "null");
        assert_eq!(seen("something-new", &Grant::ALL).unwrap(), "1");
        assert_eq!(
            seen("config-changed", &[Grant::Configuration, Grant::Secrets]).unwrap(),
            "1"
        );
        assert!(seen("approval-requested", &[Grant::Intercept]).is_some());
        assert!(seen("llm-log-entry", &[Grant::Monitor]).is_some());
    }
}
