//! Upstream ingress: demand-driven subscriptions to upstream event sources.
//!
//! One subscription exists per (connection, server, event, canonical
//! arguments) while any client consumes it, however many clients that is.
//! HTTP and WebSocket upstreams are reached over a relay-owned connection
//! shared by every client ([`RelayConnection`]). A stdio upstream runs one
//! process per downstream session, and the events of that process belong to
//! that session's client, so its subscriptions use the session's own
//! connection.
//!
//! A resource-update subscription (U5) is a classic `resources/subscribe`
//! for one URI, held while a consumer exists and re-issued periodically; its
//! `notifications/resources/updated` arrive on the connection's notification
//! path, not here.
//!
//! Ingress preference is push (`events/stream`, U1) then poll (`events/poll`,
//! U2). A dropped stream reconnects with jittered exponential backoff,
//! resuming from the last upstream cursor; a stream with no message within
//! the heartbeat timeout is treated as dead. A stream the upstream confirmed
//! and then closed with a plain result (servers bound a stream's lifetime)
//! is reopened at once from its cursor, without backoff, unless it ended
//! almost immediately and brought nothing. Every failure is logged at WARN
//! and kept as the subscription's `last_error`, which the server's push
//! status shows.
//!
//! Events can be missed: the upstream says `truncated`, it refuses the
//! cursor, or it has none to resume from. The runner reports each such gap
//! ([`GapFn`]) once it receives events again, and the relay tells readers.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use super::journal::IngressMode;
use super::limits::PushRelayLimits;
use crate::gateway::types::InitializeResult;
use crate::gateway::McpGateway;
use crate::manager::McpServerManager;
use crate::protocol::{JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, ProtocolRevision};
use crate::transport::{RpcStream, RpcStreamMessage, Transport};
use lr_config::EventDeliveryMode;
use lr_types::{AppError, AppResult};

/// Timeout of the relay-owned connection's handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Events requested per upstream `events/poll`.
const UPSTREAM_POLL_BATCH: u64 = 100;
/// Upstream event ids remembered per subscription, so events replayed after
/// a reconnect are not relayed twice.
const REPLAY_WINDOW: usize = 1024;
/// Time allowed for the `resources/unsubscribe` of a closing subscription.
const UNSUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Whose connection a subscription runs on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "session_key")]
pub enum ConnectionScope {
    /// The relay-owned connection to the server, shared by every client.
    Shared,
    /// One downstream session's own connection (stdio upstreams).
    Session(String),
}

/// One upstream subscription.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubscriptionKey {
    pub scope: ConnectionScope,
    pub server_id: String,
    /// The upstream's own event name.
    pub event: String,
    /// Canonical JSON of the arguments.
    pub args_key: String,
}

/// What to open for a key.
#[derive(Debug, Clone)]
pub struct SubscriptionSpec {
    pub arguments: Map<String, Value>,
    /// Modes the upstream offers for the event (push and/or poll).
    pub modes: Vec<EventDeliveryMode>,
    /// A resource-update subscription: the URI to `resources/subscribe` to
    /// instead of opening an MCP Events subscription.
    pub resource_uri: Option<String>,
    /// `Mcp-Param-*` headers for the `x-mcp-header`-annotated arguments
    /// (SEP-3415), sent on every upstream `events/poll` and `events/stream`.
    pub param_headers: Vec<(String, String)>,
}

/// Live state of one subscription, for the UI.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SubscriptionStatus {
    /// `push`, `poll` or `resource` once running.
    pub ingress_mode: Option<String>,
    pub connected: bool,
    pub events_received: u64,
    pub last_event_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_error: Option<String>,
    pub reconnects: u64,
}

/// One active subscription, for the UI.
#[derive(Debug, Clone, Serialize)]
pub struct SubscriptionInfo {
    pub server_id: String,
    pub event: String,
    pub arguments: Map<String, Value>,
    pub scope: ConnectionScope,
    pub status: SubscriptionStatus,
}

/// Receives each upstream occurrence object (`{eventId, name, timestamp,
/// data, cursor?}`).
pub type IngestFn = Arc<dyn Fn(&SubscriptionKey, Value, IngressMode) + Send + Sync>;

/// Told that events of a subscription may have been missed up to now.
pub type GapFn = Arc<dyn Fn(&SubscriptionKey) + Send + Sync>;

/// Receives the push notifications of a relay-owned connection that belong
/// to no stream: `notifications/claude/channel` and
/// `notifications/resources/updated`.
pub type ChannelFn = Arc<dyn Fn(&str, JsonRpcNotification) + Send + Sync>;

/// A connection to one upstream that requests and streams can use.
#[async_trait]
pub trait UpstreamPort: Send + Sync {
    async fn request(&self, method: &str, params: Value) -> AppResult<JsonRpcResponse>;
    async fn open_stream(&self, method: &str, params: Value, buffer: usize)
        -> AppResult<RpcStream>;
    async fn supports_streams(&self) -> bool;
    /// Drop a connection that failed so the next use reconnects.
    async fn reset(&self) {}
    /// The server answered a subscription with an error: the connection
    /// itself works.
    async fn rejected(&self) {}
    /// Resolves when the connection this port last used is gone, and with it
    /// every subscription the server kept for it.
    async fn connection_lost(&self) {
        std::future::pending().await
    }
    /// `resources/subscribe` for a resource-update subscription.
    async fn subscribe_resource(&self, uri: &str) -> AppResult<JsonRpcResponse> {
        self.request("resources/subscribe", json!({ "uri": uri }))
            .await
    }
    /// End a resource-update subscription (best effort).
    async fn unsubscribe_resource(&self, uri: &str) {
        let _ = self
            .request("resources/unsubscribe", json!({ "uri": uri }))
            .await;
    }
}

fn request_id() -> Value {
    json!(format!("_lr_push_{}", uuid::Uuid::new_v4()))
}

/// Timeout of the `server/discover` probe that picks the protocol revision
/// (the gateway's own probe uses the same bound).
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);

/// Protocol revision per server as the gateway last determined it
/// (`McpGateway::backend_revision_cache`).
pub type RevisionCache = Arc<dashmap::DashMap<String, ProtocolRevision>>;

/// Client name LocalRouter's relay-owned connections identify as.
const RELAY_CLIENT_NAME: &str = "LocalRouter Push Relay";

/// Create and initialise a relay-owned connection to `server_id`, choosing
/// the protocol revision the way the gateway does for sessions: a
/// `server/discover` probe first, and a 2026-07-28 server is used
/// statelessly (every request carries the revision in `_meta`, so the
/// `MCP-Protocol-Version` header says 2026-07-28 too). Otherwise the legacy
/// `initialize` handshake and `notifications/initialized`. Servers such as
/// VocalCord answer `initialize` with an older revision yet serve
/// `events/poll` and `events/stream` only to 2026-07-28 requests, so skipping
/// the probe leaves every subscription rejected. A revision the gateway
/// already determined (`known`) is used without probing again. Notifications
/// the upstream sends on the connection go to `on_notification`.
pub async fn connect_relay_upstream(
    manager: &McpServerManager,
    server_id: &str,
    known: Option<ProtocolRevision>,
    on_notification: crate::transport::NotificationCallback,
) -> AppResult<(Arc<dyn Transport>, ProtocolRevision)> {
    let transport = manager.create_listening_transport(server_id).await?;
    transport.set_notification_callback(on_notification);

    let stateless = match known {
        Some(revision) => revision.is_stateless(),
        None => probe_stateless(transport.as_ref(), server_id).await,
    };
    if stateless {
        transport.set_protocol_revision(ProtocolRevision::V2026_07_28);
        return Ok((transport, ProtocolRevision::V2026_07_28));
    }

    let initialize = JsonRpcRequest::new(
        Some(request_id()),
        "initialize".to_string(),
        Some(json!({
            "protocolVersion": crate::protocol::MCP_PROTOCOL_VERSION,
            "capabilities": {"extensions": {crate::protocol::EVENTS_EXTENSION_ID: {}}},
            "clientInfo": {
                "name": RELAY_CLIENT_NAME,
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
    );
    let response =
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, transport.send_request(initialize)).await {
            Ok(Ok(response)) => response,
            Ok(Err(e)) => {
                let _ = transport.close().await;
                return Err(e);
            }
            Err(_) => {
                let _ = transport.close().await;
                return Err(AppError::Mcp(format!(
                    "Push Relay connection to {server_id} timed out during initialize"
                )));
            }
        };
    let result = response
        .result
        .filter(|_| response.error.is_none())
        .and_then(|value| serde_json::from_value::<InitializeResult>(value).ok());
    if result.is_none() {
        let _ = transport.close().await;
        return Err(AppError::Mcp(format!(
            "Push Relay connection to {server_id}: initialize failed"
        )));
    }
    let initialized = JsonRpcRequest::new(
        None,
        "notifications/initialized".to_string(),
        Some(json!({})),
    );
    let _ = tokio::time::timeout(HANDSHAKE_TIMEOUT, transport.send_request(initialized)).await;
    Ok((transport, ProtocolRevision::V2025_11_25))
}

/// `server/discover` with 2026-07-28 `_meta`: true when the server lists
/// 2026-07-28 among its versions. Any error or timeout means legacy.
async fn probe_stateless(transport: &dyn Transport, server_id: &str) -> bool {
    let mut discover = JsonRpcRequest::new(
        Some(request_id()),
        "server/discover".to_string(),
        Some(json!({})),
    );
    add_stateless_meta(&mut discover);
    let response =
        match tokio::time::timeout(DISCOVER_TIMEOUT, transport.send_request(discover)).await {
            Ok(Ok(response)) => response,
            Ok(Err(e)) => {
                tracing::debug!("Push Relay: {server_id} does not answer server/discover: {e}");
                return false;
            }
            Err(_) => {
                tracing::debug!("Push Relay: server/discover to {server_id} timed out");
                return false;
            }
        };
    if response.error.is_some() {
        return false;
    }
    response
        .result
        .as_ref()
        .and_then(|r| {
            r.get("protocolVersions")
                .or_else(|| r.get("supportedVersions"))
        })
        .and_then(Value::as_array)
        .is_some_and(|versions| {
            versions
                .iter()
                .any(|v| v.as_str() == Some(crate::protocol::MCP_PROTOCOL_VERSION_STATELESS))
        })
}

/// Add the reserved 2026-07-28 `_meta` keys (revision, client info, client
/// capabilities with MCP Events) to a request, keeping values already there.
fn add_stateless_meta(request: &mut JsonRpcRequest) {
    use crate::protocol::meta_keys;
    let params = request.params.get_or_insert_with(|| json!({}));
    let Some(params) = params.as_object_mut() else {
        return;
    };
    let meta = params.entry("_meta").or_insert_with(|| json!({}));
    if !meta.is_object() {
        *meta = json!({});
    }
    if let Some(meta) = meta.as_object_mut() {
        meta.entry(meta_keys::PROTOCOL_VERSION.to_string())
            .or_insert_with(|| json!(crate::protocol::MCP_PROTOCOL_VERSION_STATELESS));
        meta.entry(meta_keys::CLIENT_INFO.to_string())
            .or_insert_with(
                || json!({"name": RELAY_CLIENT_NAME, "version": env!("CARGO_PKG_VERSION")}),
            );
        let capabilities = meta
            .entry(meta_keys::CLIENT_CAPABILITIES.to_string())
            .or_insert_with(|| json!({}));
        crate::protocol::declare_events_extension(capabilities);
    }
}

/// A request on a relay-owned connection: MCP Events declared on `events/*`
/// on every revision, and the 2026-07-28 `_meta` on a stateless connection.
fn relay_request(method: &str, params: Value, revision: ProtocolRevision) -> JsonRpcRequest {
    let mut request = JsonRpcRequest::new(Some(request_id()), method.to_string(), Some(params));
    crate::protocol::declare_events_on_request(&mut request);
    if revision.is_stateless() {
        add_stateless_meta(&mut request);
    }
    request
}

/// Whether any subscription on a server's relay-owned connection receives
/// events right now.
type HealthyFn = Arc<dyn Fn() -> bool + Send + Sync>;

/// The open connection of a [`RelayConnection`].
#[derive(Clone)]
struct Connected {
    transport: Arc<dyn Transport>,
    revision: ProtocolRevision,
    /// Tells this connection from the ones before and after it (never 0).
    number: u64,
}

/// The relay-owned connection to one upstream, connected on first use and
/// shared by the subscriptions to it (one [`RelayPort`] each).
pub struct RelayConnection {
    manager: Arc<McpServerManager>,
    server_id: String,
    on_channel: ChannelFn,
    revisions: RevisionCache,
    healthy: HealthyFn,
    slot: tokio::sync::Mutex<Option<Connected>>,
    next_number: AtomicU64,
    /// Number of the open connection, 0 while there is none.
    current: tokio::sync::watch::Sender<u64>,
}

impl RelayConnection {
    pub fn new(
        manager: Arc<McpServerManager>,
        server_id: String,
        on_channel: ChannelFn,
        revisions: RevisionCache,
        healthy: HealthyFn,
    ) -> Self {
        Self {
            manager,
            server_id,
            on_channel,
            revisions,
            healthy,
            slot: tokio::sync::Mutex::new(None),
            next_number: AtomicU64::new(1),
            current: tokio::sync::watch::channel(0).0,
        }
    }

    async fn connected(&self) -> AppResult<Connected> {
        let mut slot = self.slot.lock().await;
        if let Some(connection) = slot.as_ref() {
            return Ok(connection.clone());
        }
        let server_id = self.server_id.clone();
        let on_channel = self.on_channel.clone();
        let callback: crate::transport::NotificationCallback =
            Arc::new(move |notification: JsonRpcNotification| {
                if notification.method == super::CLAUDE_CHANNEL_NOTIFICATION
                    || notification.method == super::RESOURCE_UPDATED_NOTIFICATION
                {
                    on_channel(&server_id, notification);
                }
            });
        let known = self.revisions.get(&self.server_id).map(|r| *r.value());
        let (transport, revision) =
            connect_relay_upstream(&self.manager, &self.server_id, known, callback).await?;
        self.revisions.insert(self.server_id.clone(), revision);
        let connection = Connected {
            transport,
            revision,
            number: self.next_number.fetch_add(1, Ordering::Relaxed),
        };
        self.current.send_replace(connection.number);
        *slot = Some(connection.clone());
        Ok(connection)
    }

    /// Close the open connection if `which` accepts it.
    async fn close_if(&self, which: impl FnOnce(&Connected) -> bool) -> Option<Connected> {
        let mut slot = self.slot.lock().await;
        if !slot.as_ref().is_some_and(which) {
            return None;
        }
        let connection = slot.take()?;
        self.current.send_replace(0);
        let _ = connection.transport.close().await;
        Some(connection)
    }

    pub async fn close(&self) {
        self.close_if(|_| true).await;
    }

    /// Close connection `number`; a newer one stays. A failure on a legacy
    /// connection may mean the server now wants 2026-07-28 (or the earlier
    /// probe timed out): it is probed again next time.
    async fn discard(&self, number: u64, which: impl FnOnce(&Connected) -> bool) {
        let closed = self.close_if(|c| c.number == number && which(c)).await;
        if closed.is_some_and(|c| !c.revision.is_stateless()) {
            self.revisions.remove(&self.server_id);
        }
    }
}

/// One subscription's use of a [`RelayConnection`].
pub struct RelayPort {
    connection: Arc<RelayConnection>,
    /// Number of the connection the last request went over.
    used: AtomicU64,
}

impl RelayPort {
    pub fn new(connection: Arc<RelayConnection>) -> Self {
        Self {
            connection,
            used: AtomicU64::new(0),
        }
    }

    async fn connected(&self) -> AppResult<Connected> {
        let connection = self.connection.connected().await?;
        self.used.store(connection.number, Ordering::SeqCst);
        Ok(connection)
    }
}

#[async_trait]
impl UpstreamPort for RelayPort {
    async fn request(&self, method: &str, params: Value) -> AppResult<JsonRpcResponse> {
        let connection = self.connected().await?;
        connection
            .transport
            .send_request(relay_request(method, params, connection.revision))
            .await
    }

    async fn open_stream(
        &self,
        method: &str,
        params: Value,
        buffer: usize,
    ) -> AppResult<RpcStream> {
        let connection = self.connected().await?;
        connection
            .transport
            .open_rpc_stream(relay_request(method, params, connection.revision), buffer)
            .await
    }

    async fn supports_streams(&self) -> bool {
        match self.connected().await {
            Ok(connection) => connection.transport.supports_rpc_streams(),
            Err(_) => true,
        }
    }

    async fn reset(&self) {
        self.connection
            .discard(self.used.load(Ordering::SeqCst), |_| true)
            .await;
    }

    /// A server that refuses everything on a legacy connection may want
    /// 2026-07-28, so it is probed again. While another subscription works
    /// on the connection the refusal concerns this one only.
    async fn rejected(&self) {
        let healthy = self.connection.healthy.clone();
        self.connection
            .discard(self.used.load(Ordering::SeqCst), |c| {
                !c.revision.is_stateless() && !healthy()
            })
            .await;
    }

    /// A subscription ends with its connection, so a new one is not opened
    /// for this.
    async fn unsubscribe_resource(&self, uri: &str) {
        let used = self.used.load(Ordering::SeqCst);
        let open = self.connection.slot.lock().await.clone();
        if let Some(connection) = open.filter(|c| c.number == used) {
            let params = json!({ "uri": uri });
            let _ = connection
                .transport
                .send_request(relay_request(
                    "resources/unsubscribe",
                    params,
                    connection.revision,
                ))
                .await;
        }
    }

    async fn connection_lost(&self) {
        let used = self.used.load(Ordering::SeqCst);
        let mut current = self.connection.current.subscribe();
        let _ = current.wait_for(|number| *number != used).await;
    }
}

/// One downstream session's own connection to an upstream.
pub struct SessionPort {
    pub gateway: McpGateway,
    pub session_key: String,
    pub server_id: String,
}

#[async_trait]
impl UpstreamPort for SessionPort {
    async fn request(&self, method: &str, params: Value) -> AppResult<JsonRpcResponse> {
        self.gateway
            .upstream_request(&self.session_key, &self.server_id, method, Some(params))
            .await
    }

    async fn open_stream(
        &self,
        method: &str,
        params: Value,
        buffer: usize,
    ) -> AppResult<RpcStream> {
        self.gateway
            .open_upstream_stream(
                &self.session_key,
                &self.server_id,
                method,
                Some(params),
                buffer,
            )
            .await
    }

    async fn supports_streams(&self) -> bool {
        self.gateway
            .server_manager
            .get_config(&self.server_id)
            .is_some_and(|c| {
                !matches!(
                    c.transport_config,
                    lr_config::McpTransportConfig::WebSocket { .. }
                )
            })
    }

    // The session's connection is shared with the client's own
    // `resources/subscribe`, so the gateway keeps track of who holds what.
    async fn subscribe_resource(&self, uri: &str) -> AppResult<JsonRpcResponse> {
        self.gateway
            .relay_resource_subscribe(&self.session_key, &self.server_id, uri)
            .await
    }

    async fn unsubscribe_resource(&self, uri: &str) {
        self.gateway
            .relay_resource_unsubscribe(&self.session_key, &self.server_id, uri)
            .await
    }
}

/// The next reconnect delay: doubled, capped, jittered into its upper half.
pub fn next_backoff(current: Duration, limits: &PushRelayLimits) -> Duration {
    let min = limits.upstream_reconnect_backoff_min();
    let max = limits.upstream_reconnect_backoff_max().max(min);
    current.saturating_mul(2).clamp(min, max)
}

fn jittered(delay: Duration) -> Duration {
    let fraction = (uuid::Uuid::new_v4().as_u128() % 1000) as u32;
    delay / 2 + delay / 2 * fraction / 1000
}

/// How long an upstream stream may stay silent before it is treated as
/// dead: the internal timeout, or three of the upstream's granted heartbeat
/// intervals (SEP-3415) when that is longer.
fn stream_watchdog(default: Duration, granted: Option<Duration>) -> Duration {
    default.max(granted.map_or(Duration::ZERO, |interval| interval.saturating_mul(3)))
}

/// How one stream or poll run ended.
#[derive(Debug)]
enum RunEnd {
    /// The subscription was cancelled.
    Cancelled,
    /// The upstream closed an active stream normally (a final result with
    /// no error, e.g. VocalCord's `resultType: complete` at its lifetime
    /// limit). Reopen it at once from the last cursor, unless it was `idle`:
    /// it ended right after it opened, without an event.
    Completed { idle: bool },
    /// The attempt failed; reconnect after the backoff.
    Failed(String),
    /// The server refused or ended this one subscription over a working
    /// connection; try again after the backoff.
    Rejected(String),
}

/// Whether a server's answer to a request with a cursor refuses the cursor.
/// SEP-3415 has servers report a lost position as `truncated`; those that
/// answer with an error use invalid params or say what is wrong.
fn refuses_cursor(error: &crate::protocol::JsonRpcError) -> bool {
    error.code == -32602 || error.message.to_lowercase().contains("cursor")
}

/// The text of an upstream JSON-RPC error, for logs and the UI.
fn upstream_error_text(method: &str, error: &crate::protocol::JsonRpcError) -> String {
    format!(
        "{method} rejected by the server ({}): {}",
        error.code, error.message
    )
}

struct Runner {
    key: SubscriptionKey,
    /// The server's display name, for logs.
    server_name: String,
    spec: SubscriptionSpec,
    port: Arc<dyn UpstreamPort>,
    limits: Arc<parking_lot::RwLock<PushRelayLimits>>,
    ingest: IngestFn,
    on_gap: GapFn,
    status: Arc<parking_lot::Mutex<SubscriptionStatus>>,
    cancel: CancellationToken,
    cursor: Option<String>,
    /// The subscription received events (or could have) before.
    was_connected: bool,
    backoff: Duration,
    /// Delay before reopening a stream that ended right after it opened.
    idle_backoff: Duration,
    seen: std::collections::VecDeque<String>,
    /// The resource this runner subscribed to upstream and has not yet
    /// unsubscribed from.
    resource_held: Option<String>,
}

impl Runner {
    fn params(&self, extra: &[(&str, Value)]) -> Value {
        let mut params = json!({
            "name": self.key.event,
            "arguments": self.spec.arguments,
            "cursor": self.cursor,
        });
        for (key, value) in extra {
            params[*key] = value.clone();
        }
        crate::transport::param_headers::attach(&mut params, &self.spec.param_headers);
        params
    }

    /// Whether events since the last connection cannot be asked for: the
    /// next successful attempt starts at the upstream's "now".
    fn resumes_blind(&self) -> bool {
        self.was_connected && self.cursor.is_none()
    }

    fn report_gap(&self) {
        tracing::info!(
            "Push Relay: events of '{}' on {} ({}) may have been missed",
            self.key.event,
            self.server_name,
            self.key.server_id
        );
        (self.on_gap)(&self.key);
    }

    /// The server refused a request. Start over without a cursor it does
    /// not accept.
    fn refused(
        &mut self,
        method: &str,
        error: &crate::protocol::JsonRpcError,
        sent_cursor: bool,
    ) -> RunEnd {
        if sent_cursor && refuses_cursor(error) {
            self.cursor = None;
        }
        RunEnd::Rejected(upstream_error_text(method, error))
    }

    /// Relay an event. Returns whether it is new.
    fn deliver(&mut self, mut event: Value, mode: IngressMode) -> bool {
        if let Some(cursor) = event.get("cursor").and_then(Value::as_str) {
            self.cursor = Some(cursor.to_string());
        }
        if let Some(obj) = event.as_object_mut() {
            obj.remove("_meta");
        }
        if let Some(id) = event.get("eventId").and_then(Value::as_str) {
            if self.seen.iter().any(|seen| seen == id) {
                return false;
            }
            self.seen.push_back(id.to_string());
            if self.seen.len() > REPLAY_WINDOW {
                self.seen.pop_front();
            }
        }
        {
            let mut status = self.status.lock();
            status.events_received += 1;
            status.last_event_at = Some(chrono::Utc::now());
        }
        (self.ingest)(&self.key, event, mode);
        true
    }

    fn mark_connected(&mut self, mode: IngressMode) {
        self.backoff = self.limits.read().upstream_reconnect_backoff_min();
        self.was_connected = true;
        let mut status = self.status.lock();
        status.connected = true;
        status.ingress_mode = Some(mode.as_str().to_string());
        status.last_error = None;
    }

    async fn run(mut self) {
        self.run_until_cancelled().await;
        // The consumer is gone: give the upstream subscription back
        if let Some(uri) = self.resource_held.take() {
            let _ = tokio::time::timeout(UNSUBSCRIBE_TIMEOUT, self.port.unsubscribe_resource(&uri))
                .await;
        }
    }

    async fn run_until_cancelled(&mut self) {
        self.backoff = self.limits.read().upstream_reconnect_backoff_min();
        self.idle_backoff = self.backoff;
        loop {
            if self.cancel.is_cancelled() {
                return;
            }
            let push = self.spec.modes.contains(&EventDeliveryMode::Push)
                && self.port.supports_streams().await;
            let poll = self.spec.modes.contains(&EventDeliveryMode::Poll);
            let (method, end) = if let Some(uri) = self.spec.resource_uri.clone() {
                ("resources/subscribe", self.resource_loop(&uri).await)
            } else if push {
                ("events/stream", self.stream_once().await)
            } else if poll {
                ("events/poll", self.poll_loop().await)
            } else {
                return;
            };
            let (error, rejected) = match end {
                RunEnd::Cancelled => return,
                RunEnd::Completed { idle } => {
                    tracing::debug!(
                        "Push Relay: {} ({}) closed the {} stream for {}; reopening from the last cursor",
                        self.server_name,
                        self.key.server_id,
                        method,
                        self.key.event
                    );
                    if !idle {
                        self.idle_backoff = self.limits.read().upstream_reconnect_backoff_min();
                        continue;
                    }
                    let delay = jittered(self.idle_backoff);
                    self.idle_backoff = next_backoff(self.idle_backoff, &self.limits.read());
                    tokio::select! {
                        _ = self.cancel.cancelled() => return,
                        _ = tokio::time::sleep(delay) => continue,
                    }
                }
                RunEnd::Failed(error) => (error, false),
                RunEnd::Rejected(error) => (error, true),
            };
            let delay = jittered(self.backoff);
            tracing::warn!(
                "Push Relay: {} for '{}' on {} ({}) failed: {}; retrying in {:.1}s",
                method,
                self.key.event,
                self.server_name,
                self.key.server_id,
                error,
                delay.as_secs_f32()
            );
            {
                let mut status = self.status.lock();
                status.connected = false;
                status.last_error = Some(error);
                status.reconnects += 1;
            }
            if rejected {
                self.port.rejected().await;
            } else {
                self.port.reset().await;
            }
            self.backoff = next_backoff(self.backoff, &self.limits.read());
            tokio::select! {
                _ = self.cancel.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }

    /// Hold a classic resource subscription: subscribe, then re-issue the
    /// (idempotent) subscription at the resubscribe interval, which is also
    /// how a connection that died is noticed. A new connection starts
    /// without subscriptions, so they are issued on it at once.
    async fn resource_loop(&mut self, uri: &str) -> RunEnd {
        let mut missed = self.resumes_blind();
        loop {
            let response = tokio::select! {
                _ = self.cancel.cancelled() => return RunEnd::Cancelled,
                response = self.port.subscribe_resource(uri) => response,
            };
            match response {
                Err(e) => return RunEnd::Failed(e.to_string()),
                Ok(response) => {
                    if let Some(error) = response.error {
                        return self.refused("resources/subscribe", &error, false);
                    }
                }
            }
            self.resource_held = Some(uri.to_string());
            self.mark_connected(IngressMode::Resource);
            if missed {
                self.report_gap();
            }
            let interval = self.limits.read().resource_resubscribe();
            missed = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return RunEnd::Cancelled,
                _ = self.port.connection_lost() => true,
                _ = tokio::time::sleep(interval) => false,
            };
        }
    }

    async fn stream_once(&mut self) -> RunEnd {
        let started = Instant::now();
        let sent_cursor = self.cursor.is_some();
        let resumes_blind = self.resumes_blind();
        let mut productive = false;
        let opened = tokio::select! {
            _ = self.cancel.cancelled() => return RunEnd::Cancelled,
            opened = self.port.open_stream(
                "events/stream",
                self.params(&[]),
                crate::transport::rpc_stream::DEFAULT_RPC_STREAM_BUFFER,
            ) => opened,
        };
        let mut stream = match opened {
            Ok(stream) => stream,
            Err(e) => return RunEnd::Failed(e.to_string()),
        };
        // Only a stream the upstream confirmed may end normally: a final
        // result before anything else is a refusal, however it is worded.
        let mut active = false;
        // The upstream's granted heartbeat interval (SEP-3415 `heartbeatMs`
        // on `notifications/events/active`): the stream is dead after three
        // of them without a message, when that is longer than the default.
        let mut granted: Option<Duration> = None;
        loop {
            let heartbeat =
                stream_watchdog(self.limits.read().upstream_heartbeat_timeout(), granted);
            let next = tokio::select! {
                _ = self.cancel.cancelled() => return RunEnd::Cancelled,
                next = tokio::time::timeout(heartbeat, stream.next()) => next,
            };
            let message = match next {
                Err(_) => {
                    return RunEnd::Failed(format!(
                        "no message on the upstream stream for {}s",
                        heartbeat.as_secs()
                    ))
                }
                Ok(None) => return RunEnd::Failed("upstream stream ended without a result".into()),
                Ok(Some(Err(e))) => return RunEnd::Failed(e.to_string()),
                Ok(Some(Ok(message))) => message,
            };
            match message {
                RpcStreamMessage::Notification(notification) => {
                    let params = notification.params.unwrap_or(Value::Null);
                    match notification.method.as_str() {
                        "notifications/events/event" => {
                            self.mark_connected(IngressMode::Push);
                            if resumes_blind && !active {
                                self.report_gap();
                            }
                            active = true;
                            productive |= self.deliver(params, IngressMode::Push);
                        }
                        "notifications/events/active" | "notifications/events/heartbeat" => {
                            self.mark_connected(IngressMode::Push);
                            let truncated = params["truncated"] == true && (sent_cursor || active);
                            if truncated || (resumes_blind && !active) {
                                self.report_gap();
                            }
                            if truncated {
                                self.cursor = None;
                            }
                            active = true;
                            if let Some(cursor) = params.get("cursor").and_then(Value::as_str) {
                                self.cursor = Some(cursor.to_string());
                            }
                            if let Some(ms) = params.get("heartbeatMs").and_then(Value::as_u64) {
                                granted = Some(Duration::from_millis(ms));
                            }
                        }
                        "notifications/events/terminated" => {
                            return RunEnd::Rejected(format!(
                                "upstream terminated the stream: {}",
                                params
                                    .pointer("/error/message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("no reason given")
                            ))
                        }
                        "notifications/events/error" => {
                            let message = params
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .unwrap_or("no message");
                            tracing::warn!(
                                "Push Relay: {} ({}) reported an error on the '{}' stream: {}",
                                self.server_name,
                                self.key.server_id,
                                self.key.event,
                                message
                            );
                        }
                        _ => {}
                    }
                }
                RpcStreamMessage::Result(response) => {
                    return match response.error {
                        Some(error) => {
                            self.refused("events/stream", &error, sent_cursor && !active)
                        }
                        None if active => RunEnd::Completed {
                            idle: !productive
                                && started.elapsed()
                                    < self.limits.read().upstream_stream_min_lifetime(),
                        },
                        None => RunEnd::Rejected(
                            "upstream completed events/stream before confirming it".into(),
                        ),
                    };
                }
            }
        }
    }

    async fn poll_loop(&mut self) -> RunEnd {
        let mut missed = self.resumes_blind();
        loop {
            let sent = self.cursor.clone();
            let params = self.params(&[("maxEvents", json!(UPSTREAM_POLL_BATCH))]);
            let response = tokio::select! {
                _ = self.cancel.cancelled() => return RunEnd::Cancelled,
                response = self.port.request("events/poll", params) => response,
            };
            let response = match response {
                Ok(response) => response,
                Err(e) => return RunEnd::Failed(e.to_string()),
            };
            if let Some(error) = response.error {
                return self.refused("events/poll", &error, sent.is_some());
            }
            let result = response.result.unwrap_or(Value::Null);
            self.mark_connected(IngressMode::Poll);
            let truncated = result["truncated"] == true && sent.is_some();
            if truncated || missed {
                self.report_gap();
            }
            missed = false;
            if truncated {
                self.cursor = None;
            }
            let mut progress = false;
            if let Some(events) = result.get("events").and_then(Value::as_array) {
                for event in events.clone() {
                    progress |= self.deliver(event, IngressMode::Poll);
                }
            }
            if let Some(cursor) = result.get("cursor").and_then(Value::as_str) {
                self.cursor = Some(cursor.to_string());
            }
            // `hasMore` with neither events nor a new position would only
            // repeat this answer
            if result["hasMore"] == true && (progress || self.cursor != sent) {
                continue;
            }
            let delay = self.limits.read().clamp_upstream_poll_interval(
                result
                    .get("nextPollMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(1_000),
            );
            tokio::select! {
                _ = self.cancel.cancelled() => return RunEnd::Cancelled,
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}

struct ActiveSubscription {
    spec: SubscriptionSpec,
    cancel: CancellationToken,
    status: Arc<parking_lot::Mutex<SubscriptionStatus>>,
}

/// Opens, shares and closes upstream subscriptions to match demand.
pub struct UpstreamHub {
    gateway: McpGateway,
    limits: Arc<parking_lot::RwLock<PushRelayLimits>>,
    ingest: IngestFn,
    on_channel: ChannelFn,
    on_gap: GapFn,
    subscriptions: Arc<parking_lot::Mutex<HashMap<SubscriptionKey, ActiveSubscription>>>,
    connections: parking_lot::Mutex<HashMap<String, Arc<RelayConnection>>>,
}

impl UpstreamHub {
    pub fn new(
        gateway: McpGateway,
        limits: Arc<parking_lot::RwLock<PushRelayLimits>>,
        ingest: IngestFn,
        on_channel: ChannelFn,
        on_gap: GapFn,
    ) -> Self {
        Self {
            gateway,
            limits,
            ingest,
            on_channel,
            on_gap,
            subscriptions: Arc::default(),
            connections: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    fn port_for(&self, key: &SubscriptionKey) -> Arc<dyn UpstreamPort> {
        match &key.scope {
            ConnectionScope::Session(session_key) => Arc::new(SessionPort {
                gateway: self.gateway.clone(),
                session_key: session_key.clone(),
                server_id: key.server_id.clone(),
            }),
            ConnectionScope::Shared => {
                let connection = self
                    .connections
                    .lock()
                    .entry(key.server_id.clone())
                    .or_insert_with(|| {
                        let subscriptions = self.subscriptions.clone();
                        let server_id = key.server_id.clone();
                        Arc::new(RelayConnection::new(
                            self.gateway.server_manager.clone(),
                            key.server_id.clone(),
                            self.on_channel.clone(),
                            self.gateway.backend_revision_cache.clone(),
                            Arc::new(move || {
                                subscriptions.lock().iter().any(|(key, active)| {
                                    key.scope == ConnectionScope::Shared
                                        && key.server_id == server_id
                                        && active.status.lock().connected
                                })
                            }),
                        ))
                    })
                    .clone();
                Arc::new(RelayPort::new(connection))
            }
        }
    }

    /// Make the open subscriptions exactly `desired`: start missing ones,
    /// cancel unwanted ones, and close shared connections nothing uses.
    /// Callers take turns (see `PushRelay::reconcile`): an older `desired`
    /// applied late would close what a newer one opened.
    pub fn sync(&self, desired: HashMap<SubscriptionKey, SubscriptionSpec>) {
        let mut replaced = Vec::new();
        let mut subscriptions = self.subscriptions.lock();
        subscriptions.retain(|key, active| {
            let keep = desired
                .get(key)
                .is_some_and(|spec| spec.modes == active.spec.modes);
            if !keep {
                active.cancel.cancel();
                if desired.contains_key(key) {
                    replaced.push(key.clone());
                }
            }
            keep
        });
        for (key, spec) in desired {
            if subscriptions.contains_key(&key) {
                continue;
            }
            let cancel = CancellationToken::new();
            let status = Arc::new(parking_lot::Mutex::new(SubscriptionStatus::default()));
            let server_name = self
                .gateway
                .server_manager
                .get_config(&key.server_id)
                .map(|c| c.name)
                .unwrap_or_else(|| key.server_id.clone());
            let runner = Runner {
                key: key.clone(),
                server_name,
                spec: spec.clone(),
                port: self.port_for(&key),
                limits: self.limits.clone(),
                ingest: self.ingest.clone(),
                status: status.clone(),
                cancel: cancel.clone(),
                on_gap: self.on_gap.clone(),
                cursor: None,
                was_connected: false,
                backoff: Duration::ZERO,
                idle_backoff: Duration::ZERO,
                seen: std::collections::VecDeque::new(),
                resource_held: None,
            };
            tokio::spawn(runner.run());
            subscriptions.insert(
                key,
                ActiveSubscription {
                    spec,
                    cancel,
                    status,
                },
            );
        }
        let used: HashSet<String> = subscriptions
            .keys()
            .filter(|k| k.scope == ConnectionScope::Shared)
            .map(|k| k.server_id.clone())
            .collect();
        drop(subscriptions);
        for key in &replaced {
            (self.on_gap)(key);
        }
        let unused: Vec<Arc<RelayConnection>> = {
            let mut connections = self.connections.lock();
            let unused = connections
                .iter()
                .filter(|(id, _)| !used.contains(*id))
                .map(|(_, c)| c.clone())
                .collect();
            connections.retain(|id, _| used.contains(id));
            unused
        };
        for connection in unused {
            tokio::spawn(async move { connection.close().await });
        }
    }

    /// Count an event that reached an open subscription outside its runner
    /// (a resource update arrives on the connection's notification path).
    /// Returns whether the subscription is open.
    pub fn record_event(&self, key: &SubscriptionKey) -> bool {
        match self.subscriptions.lock().get(key) {
            Some(active) => {
                let mut status = active.status.lock();
                status.events_received += 1;
                status.last_event_at = Some(chrono::Utc::now());
                true
            }
            None => false,
        }
    }

    /// Every open subscription with its status.
    pub fn subscriptions(&self) -> Vec<SubscriptionInfo> {
        self.subscriptions
            .lock()
            .iter()
            .map(|(key, active)| SubscriptionInfo {
                server_id: key.server_id.clone(),
                event: key.event.clone(),
                arguments: active.spec.arguments.clone(),
                scope: key.scope.clone(),
                status: active.status.lock().clone(),
            })
            .collect()
    }

    /// Cancel everything (shutdown).
    pub fn shutdown(&self) {
        self.sync(HashMap::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_within_bounds() {
        let limits = PushRelayLimits {
            upstream_reconnect_backoff_min_ms: 1_000,
            upstream_reconnect_backoff_max_ms: 5_000,
            ..Default::default()
        };
        assert_eq!(
            next_backoff(Duration::ZERO, &limits),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_backoff(Duration::from_secs(1), &limits),
            Duration::from_secs(2)
        );
        assert_eq!(
            next_backoff(Duration::from_secs(4), &limits),
            Duration::from_secs(5)
        );
        for _ in 0..50 {
            let delay = jittered(Duration::from_secs(4));
            assert!(delay >= Duration::from_secs(2) && delay <= Duration::from_secs(4));
        }
    }

    #[test]
    fn watchdog_follows_a_longer_granted_heartbeat() {
        let default = Duration::from_secs(90);
        assert_eq!(stream_watchdog(default, None), default);
        // 3 x 15 s is shorter than the default: the default stands
        assert_eq!(
            stream_watchdog(default, Some(Duration::from_secs(15))),
            default
        );
        // A server (stdio may grant long intervals) that heartbeats every
        // 5 minutes is alive for 15
        assert_eq!(
            stream_watchdog(default, Some(Duration::from_secs(300))),
            Duration::from_secs(900)
        );
    }

    /// A port that records resource calls and fails the first `fail` of them.
    #[derive(Default)]
    struct FakePort {
        calls: parking_lot::Mutex<Vec<String>>,
        fail: parking_lot::Mutex<usize>,
        reject: bool,
        /// Notified when the connection goes away.
        lost: tokio::sync::Notify,
    }

    impl FakePort {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().clone()
        }
    }

    #[async_trait]
    impl UpstreamPort for FakePort {
        async fn request(&self, method: &str, params: Value) -> AppResult<JsonRpcResponse> {
            self.calls
                .lock()
                .push(format!("{method} {}", params["uri"].as_str().unwrap_or("")));
            let failing = {
                let mut fail = self.fail.lock();
                let failing = *fail > 0;
                *fail = fail.saturating_sub(1);
                failing
            };
            if failing {
                return Err(AppError::Mcp("connection lost".into()));
            }
            if self.reject {
                return Ok(JsonRpcResponse::error(
                    json!(1),
                    crate::protocol::JsonRpcError::custom(-32601, "no subscriptions", None),
                ));
            }
            Ok(JsonRpcResponse::success(json!(1), json!({})))
        }

        async fn open_stream(
            &self,
            _method: &str,
            _params: Value,
            _buffer: usize,
        ) -> AppResult<RpcStream> {
            Err(AppError::Mcp("no streams".into()))
        }

        async fn supports_streams(&self) -> bool {
            false
        }

        async fn reset(&self) {
            self.calls.lock().push("reset".to_string());
        }

        async fn rejected(&self) {
            self.calls.lock().push("rejected".to_string());
        }

        async fn connection_lost(&self) {
            self.lost.notified().await
        }
    }

    type Answer<T> = Box<dyn Fn(usize) -> T + Send + Sync>;

    /// A port whose n-th request or stream is answered by a closure. It
    /// records the cursor each of them carried.
    struct ScriptPort {
        cursors: parking_lot::Mutex<Vec<Value>>,
        poll: Answer<Value>,
        stream: Option<Answer<Vec<Value>>>,
        resets: AtomicU64,
    }

    impl ScriptPort {
        fn record(&self, params: &Value) -> usize {
            let mut cursors = self.cursors.lock();
            cursors.push(params["cursor"].clone());
            cursors.len() - 1
        }

        fn polling(answer: impl Fn(usize) -> Value + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                cursors: Default::default(),
                poll: Box::new(answer),
                stream: None,
                resets: AtomicU64::new(0),
            })
        }

        /// Each stream sends these messages and nothing more.
        fn streaming(answer: impl Fn(usize) -> Vec<Value> + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                cursors: Default::default(),
                poll: Box::new(|_| Value::Null),
                stream: Some(Box::new(answer)),
                resets: AtomicU64::new(0),
            })
        }

        fn cursors(&self) -> Vec<Value> {
            self.cursors.lock().clone()
        }
    }

    /// `{"error": ..}` or a result.
    fn response(answer: Value) -> JsonRpcResponse {
        match answer.get("error") {
            Some(error) => JsonRpcResponse::error(
                json!(1),
                crate::protocol::JsonRpcError::custom(
                    error["code"].as_i64().unwrap() as i32,
                    error["message"].as_str().unwrap(),
                    None,
                ),
            ),
            None => JsonRpcResponse::success(json!(1), answer),
        }
    }

    #[async_trait]
    impl UpstreamPort for ScriptPort {
        async fn request(&self, _method: &str, params: Value) -> AppResult<JsonRpcResponse> {
            let n = self.record(&params);
            Ok(response((self.poll)(n)))
        }

        async fn open_stream(
            &self,
            _method: &str,
            params: Value,
            _buffer: usize,
        ) -> AppResult<RpcStream> {
            let n = self.record(&params);
            let (stream, sink) = RpcStream::channel(json!(1), 16, None);
            for message in (self.stream.as_ref().unwrap())(n) {
                match message.get("method") {
                    Some(method) => {
                        sink.notify(JsonRpcNotification {
                            jsonrpc: "2.0".into(),
                            method: method.as_str().unwrap().to_string(),
                            params: message.get("params").cloned(),
                        })
                        .await;
                    }
                    None => sink.finish(response(message)).await,
                }
            }
            Ok(stream)
        }

        async fn supports_streams(&self) -> bool {
            self.stream.is_some()
        }

        async fn reset(&self) {
            self.resets.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn resource_runner(
        port: Arc<dyn UpstreamPort>,
        limits: PushRelayLimits,
    ) -> (
        Runner,
        CancellationToken,
        Arc<parking_lot::Mutex<SubscriptionStatus>>,
    ) {
        let cancel = CancellationToken::new();
        let status = Arc::new(parking_lot::Mutex::new(SubscriptionStatus::default()));
        let uri = "file:///a".to_string();
        let mut arguments = Map::new();
        arguments.insert("uri".to_string(), json!(uri));
        let runner = Runner {
            key: SubscriptionKey {
                scope: ConnectionScope::Shared,
                server_id: "srv".into(),
                event: "resource.updated".into(),
                args_key: r#"{"uri":"file:///a"}"#.into(),
            },
            server_name: "Srv".into(),
            spec: SubscriptionSpec {
                arguments,
                modes: Vec::new(),
                resource_uri: Some(uri),
                param_headers: Vec::new(),
            },
            port,
            limits: Arc::new(parking_lot::RwLock::new(limits)),
            ingest: Arc::new(|_, _, _| {}),
            status: status.clone(),
            cancel: cancel.clone(),
            on_gap: Arc::new(|_| {}),
            cursor: None,
            was_connected: false,
            backoff: Duration::ZERO,
            idle_backoff: Duration::ZERO,
            seen: std::collections::VecDeque::new(),
            resource_held: None,
        };
        (runner, cancel, status)
    }

    /// A runner of an event type with `mode`, and the gaps it reported.
    fn event_runner(
        port: Arc<ScriptPort>,
        mode: EventDeliveryMode,
        limits: PushRelayLimits,
    ) -> (
        Runner,
        CancellationToken,
        Arc<parking_lot::Mutex<SubscriptionStatus>>,
        Arc<AtomicU64>,
    ) {
        let (mut runner, cancel, status) = resource_runner(port, limits);
        runner.key.event = "msg".into();
        runner.spec.resource_uri = None;
        runner.spec.modes = vec![mode];
        let gaps = Arc::new(AtomicU64::new(0));
        let counted = gaps.clone();
        runner.on_gap = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        (runner, cancel, status, gaps)
    }

    fn quick() -> PushRelayLimits {
        PushRelayLimits {
            upstream_poll_min_interval_ms: 20,
            upstream_reconnect_backoff_min_ms: 20,
            upstream_reconnect_backoff_max_ms: 40,
            ..Default::default()
        }
    }

    fn active(cursor: &str) -> Value {
        json!({"method": "notifications/events/active", "params": {"cursor": cursor}})
    }

    async fn until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn resource_subscription_is_held_reissued_and_given_back() {
        let port = Arc::new(FakePort::default());
        let limits = PushRelayLimits {
            resource_resubscribe_secs: 1,
            ..Default::default()
        };
        let (runner, cancel, status) = resource_runner(port.clone(), limits);
        let task = tokio::spawn(runner.run());

        until("subscribed", || status.lock().connected).await;
        assert_eq!(status.lock().ingress_mode.as_deref(), Some("resource"));
        assert_eq!(port.calls(), vec!["resources/subscribe file:///a"]);

        // The (idempotent) subscription is issued again at the interval
        until("resubscribed", || port.calls().len() == 2).await;
        assert_eq!(port.calls()[1], "resources/subscribe file:///a");

        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            port.calls().last().map(String::as_str),
            Some("resources/unsubscribe file:///a"),
            "the last consumer going gives the subscription back"
        );
    }

    #[tokio::test]
    async fn failed_resource_subscription_retries_after_the_backoff() {
        let port = Arc::new(FakePort::default());
        *port.fail.lock() = 1;
        let limits = PushRelayLimits {
            upstream_reconnect_backoff_min_ms: 20,
            upstream_reconnect_backoff_max_ms: 40,
            ..Default::default()
        };
        let (runner, cancel, status) = resource_runner(port.clone(), limits);
        let task = tokio::spawn(runner.run());

        until("retried", || status.lock().connected).await;
        assert_eq!(
            port.calls(),
            vec![
                "resources/subscribe file:///a",
                "reset",
                "resources/subscribe file:///a"
            ]
        );
        assert_eq!(status.lock().reconnects, 1);
        assert!(status.lock().last_error.is_none());
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn refused_resource_subscription_is_reported_and_never_unsubscribed() {
        let port = Arc::new(FakePort {
            reject: true,
            ..Default::default()
        });
        let limits = PushRelayLimits {
            upstream_reconnect_backoff_min_ms: 5_000,
            upstream_reconnect_backoff_max_ms: 5_000,
            ..Default::default()
        };
        let (runner, cancel, status) = resource_runner(port.clone(), limits);
        let task = tokio::spawn(runner.run());

        until("refusal recorded", || status.lock().last_error.is_some()).await;
        let error = status.lock().last_error.clone().unwrap();
        assert!(
            error.contains("resources/subscribe rejected by the server (-32601)"),
            "{error}"
        );
        assert!(!status.lock().connected);
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !port
                .calls()
                .iter()
                .any(|c| c.starts_with("resources/unsubscribe")),
            "nothing was subscribed, so nothing is unsubscribed"
        );
    }

    #[tokio::test]
    async fn a_new_connection_gets_the_resource_subscription_at_once() {
        let port = Arc::new(FakePort::default());
        let (mut runner, cancel, status) = resource_runner(port.clone(), quick());
        let gaps = Arc::new(AtomicU64::new(0));
        let counted = gaps.clone();
        runner.on_gap = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        let task = tokio::spawn(runner.run());
        until("subscribed", || status.lock().connected).await;
        assert_eq!(gaps.load(Ordering::SeqCst), 0);
        port.lost.notify_one();
        // The interval alone would take minutes
        until("subscribed again", || port.calls().len() == 2).await;
        until("gap", || gaps.load(Ordering::SeqCst) == 1).await;
        cancel.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn a_refusal_does_not_reset_the_connection() {
        let port = Arc::new(FakePort {
            reject: true,
            ..Default::default()
        });
        let (runner, cancel, _) = resource_runner(port.clone(), quick());
        let task = tokio::spawn(runner.run());
        until("refused twice", || port.calls().len() >= 4).await;
        cancel.cancel();
        task.await.unwrap();
        let calls = port.calls();
        assert_eq!(
            calls[..2],
            ["resources/subscribe file:///a", "rejected"],
            "{calls:?}"
        );
        assert!(!calls.contains(&"reset".to_string()), "{calls:?}");
    }

    /// The server ends one subscription; the others on the connection are
    /// none of its business.
    #[tokio::test]
    async fn a_terminated_stream_does_not_reset_the_connection() {
        let port = ScriptPort::streaming(|n| match n % 2 {
            0 => vec![
                active("c"),
                json!({"method": "notifications/events/terminated",
                    "params": {"error": {"message": "gone"}}}),
            ],
            // Completed without confirming
            _ => vec![json!({"resultType": "complete"})],
        });
        let (runner, cancel, status, _) =
            event_runner(port.clone(), EventDeliveryMode::Push, quick());
        let task = tokio::spawn(runner.run());
        until("reopened", || port.cursors().len() >= 4).await;
        cancel.cancel();
        task.await.unwrap();
        assert!(status.lock().last_error.is_some());
        assert_eq!(port.resets.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_refused_cursor_is_dropped_and_any_other_refusal_keeps_it() {
        let port = ScriptPort::polling(|n| match n {
            0 => json!({"events": [], "cursor": "c0", "nextPollMs": 20}),
            1 => json!({"error": {"code": -32603, "message": "busy"}}),
            2 => json!({"error": {"code": -32602, "message": "Invalid params"}}),
            _ => json!({"events": [], "cursor": "c3", "nextPollMs": 20}),
        });
        let (runner, cancel, _, gaps) =
            event_runner(port.clone(), EventDeliveryMode::Poll, quick());
        let task = tokio::spawn(runner.run());
        until("recovered", || port.cursors().len() >= 5).await;
        cancel.cancel();
        task.await.unwrap();
        assert_eq!(
            port.cursors()[..5],
            [
                Value::Null,
                json!("c0"),
                json!("c0"),
                Value::Null,
                json!("c3")
            ]
        );
        assert_eq!(gaps.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_truncated_answer_to_a_cursor_is_a_gap() {
        // The first read has no cursor, so nothing can be missing from it
        let port = ScriptPort::polling(
            |n| json!({"events": [], "cursor": format!("c{n}"), "truncated": n <= 1, "nextPollMs": 20}),
        );
        let (runner, cancel, _, gaps) =
            event_runner(port.clone(), EventDeliveryMode::Poll, quick());
        let task = tokio::spawn(runner.run());
        until("polled", || port.cursors().len() >= 4).await;
        cancel.cancel();
        task.await.unwrap();
        assert_eq!(gaps.load(Ordering::SeqCst), 1);

        let port = ScriptPort::streaming(|n| {
            let mut first = active(&format!("s{n}"));
            first["params"]["truncated"] = json!(n <= 1);
            vec![first, json!({"resultType": "complete"})]
        });
        let limits = PushRelayLimits {
            upstream_stream_min_lifetime_ms: 0,
            ..quick()
        };
        let (runner, cancel, _, gaps) = event_runner(port.clone(), EventDeliveryMode::Push, limits);
        let task = tokio::spawn(runner.run());
        until("streamed", || port.cursors().len() >= 4).await;
        cancel.cancel();
        task.await.unwrap();
        assert_eq!(gaps.load(Ordering::SeqCst), 1);
        assert_eq!(port.cursors()[..3], [Value::Null, json!("s0"), json!("s1")]);
    }

    #[tokio::test]
    async fn a_stream_that_ends_at_once_is_not_reopened_in_a_loop() {
        let port = ScriptPort::streaming(|_| vec![active("c"), json!({"resultType": "complete"})]);
        let limits = PushRelayLimits {
            upstream_reconnect_backoff_min_ms: 200,
            upstream_reconnect_backoff_max_ms: 1_000,
            ..Default::default()
        };
        let (runner, cancel, status, gaps) =
            event_runner(port.clone(), EventDeliveryMode::Push, limits);
        let task = tokio::spawn(runner.run());
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        cancel.cancel();
        task.await.unwrap();
        let opened = port.cursors().len();
        assert!((2..=6).contains(&opened), "{opened} streams");
        // Not an error: the server confirmed every one
        assert!(status.lock().last_error.is_none());
        assert_eq!(gaps.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn has_more_without_progress_waits_for_the_next_poll() {
        let port = ScriptPort::polling(
            |_| json!({"events": [], "cursor": "same", "hasMore": true, "nextPollMs": 200}),
        );
        let limits = PushRelayLimits {
            upstream_poll_min_interval_ms: 200,
            ..quick()
        };
        let (runner, cancel, _, _) = event_runner(port.clone(), EventDeliveryMode::Poll, limits);
        let task = tokio::spawn(runner.run());
        until("polled", || port.cursors().len() >= 2).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
        task.await.unwrap();
        let polls = port.cursors().len();
        assert!(polls <= 6, "{polls} polls");
    }
}
