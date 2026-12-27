//! The event stream.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use lr_control::{
    Grant, ServerEvent, HEARTBEAT_EVENT, HEARTBEAT_SECS, MAX_HEARTBEAT_SECS, RESYNC_EVENT,
};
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

/// A line of what the installation of an engine prints.
const INSTALL_OUTPUT: &str = "engine-install-output";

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
    /// The only events it wants, unless empty.
    only: Vec<String>,
    pending: Mutex<Pending>,
    ready: Notify,
}

impl Queue {
    fn new(grants: Vec<Grant>, only: Vec<String>) -> Self {
        Self {
            grants: Mutex::new(grants),
            only,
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
        if !self.only.is_empty() && !self.only.iter().any(|name| name == event) {
            return;
        }
        let Some(payload) = visible(event, payload_json, &self.grants.lock()) else {
            return;
        };
        let mut pending = self.pending.lock();
        // Most events only say that something changed. Once is enough. The
        // lines of an installation may repeat.
        if event != INSTALL_OUTPUT
            && pending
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
    if event == INSTALL_OUTPUT {
        return has(Grant::Manage).then_some(payload);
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
        "-health-check",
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
    /// Names of the events to send, separated by commas. Without it: all.
    #[serde(default)]
    only: String,
    /// Seconds between heartbeats.
    heartbeat: Option<u64>,
}

impl Options {
    fn only(&self) -> Vec<String> {
        let names = self.only.split(',').filter(|name| !name.is_empty());
        names.map(str::to_string).collect()
    }

    fn heartbeat(&self) -> Duration {
        let secs = self.heartbeat.unwrap_or(HEARTBEAT_SECS);
        Duration::from_secs(secs.clamp(HEARTBEAT_SECS, MAX_HEARTBEAT_SECS))
    }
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

    let queue = Arc::new(Queue::new(caller.grants, options.only()));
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
        let mut heartbeat = tokio::time::interval(options.heartbeat());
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
        let queue = Queue::new(Grant::ALL.to_vec(), vec![]);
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
        // Output may hold the same line twice.
        queue.emit_json(INSTALL_OUTPUT, "1".into());
        queue.emit_json(INSTALL_OUTPUT, "1".into());
        assert_eq!(queue.take().events.len(), 2);
    }

    #[test]
    fn a_ui_that_falls_behind_is_told_so() {
        let queue = Queue::new(Grant::ALL.to_vec(), vec![]);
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
    fn a_follower_may_ask_for_less() {
        let options = |query: &str| -> Options {
            let uri = format!("/?{query}").parse().unwrap();
            Query::try_from_uri(&uri).unwrap().0
        };
        let all = options("tray=true");
        assert!(all.only().is_empty());
        assert_eq!(all.heartbeat(), Duration::from_secs(HEARTBEAT_SECS));
        let some = options("only=approval-requested,approval-closed&heartbeat=60");
        assert_eq!(some.heartbeat(), Duration::from_secs(60));
        // Neither a flood nor a connection nobody notices is gone.
        assert_eq!(options("heartbeat=0").heartbeat().as_secs(), 15);
        assert_eq!(options("heartbeat=99999").heartbeat().as_secs(), 300);

        let queue = Queue::new(Grant::ALL.to_vec(), some.only());
        queue.emit_json("metrics-updated", "null".into());
        queue.emit_json("approval-closed", "1".into());
        assert_eq!(names(&queue.take()), ["approval-closed"]);
        // It gets no more than its token allows.
        let queue = Queue::new(vec![Grant::Read], some.only());
        queue.emit_json("approval-closed", "1".into());
        assert!(queue.take().events.is_empty());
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
        for health in ["provider-health-check", "mcp-health-check"] {
            assert_eq!(seen(health, &read).unwrap(), "1");
        }
        assert_eq!(seen("engine-install-output", &read), None);
        assert_eq!(
            seen("engine-install-output", &[Grant::Read, Grant::Manage]).unwrap(),
            "1"
        );
    }
}
