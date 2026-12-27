//! The Push Relay service (`plan/2026-10-30-PUSH_RELAY.md`).
//!
//! Upstream occurrences (ingress) are normalised, checked against each
//! consuming client's permissions, held for approval when the client's
//! permission is Ask, and appended to that client's journal. Every delivery
//! mode (egress) reads the journal from its own position.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dashmap::{DashMap, DashSet};
use futures_util::stream::BoxStream;
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use super::ask::{AskQueues, HeldEvent, HeldPushEventInfo, PushDecision, PushDecisionAction};
use super::cursor::{canonical_json, CursorError, CursorKey, CursorPosition, CursorScope};
use super::journal::{
    ClientJournal, DirectDelivery, GapScope, IngressMode, JournalLimits, Occurrence, ReadScope,
    ReaderSessions,
};
use super::limits::PushRelayLimits;
use super::permission::{
    Behavior, PermissionRequest, PermissionRequests, Verdict, PERMISSION_EVENT_NAME,
    PERMISSION_REQUEST_EVENT_NAME,
};
use super::render;
use super::upstream::{
    ConnectionScope, SubscriptionInfo, SubscriptionKey, SubscriptionSpec, UpstreamHub,
};
use super::webhook;
use super::{
    PushAdvertisement, PushRelayService, PushRelaySessionContext, RememberedPushSource,
    UpstreamPushNotification, CLAUDE_CHANNEL_CAPABILITY, CLAUDE_CHANNEL_NOTIFICATION,
    CLAUDE_CHANNEL_PERMISSION_CAPABILITY, CLAUDE_CHANNEL_PERMISSION_NOTIFICATION,
    CLAUDE_CHANNEL_PERMISSION_REQUEST_NOTIFICATION, EVENTS_EXTENSION_ID,
    EVENTS_LIST_CHANGED_NOTIFICATION, EVENTS_NOTIFICATION_PREFIX, EVENTS_TOP_LEVEL_CAPABILITY,
    RESOURCE_UPDATED_NOTIFICATION,
};
use crate::gateway::firewall::{InterceptCategory, PushApprovalKind, PushEventApprovalDetails};
use crate::gateway::McpGateway;
use crate::protocol::{JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse};
use crate::transport::SUBSCRIPTION_ID_META_KEY;
use lr_config::{EventDeliveryMode, PushPermission, PushRelayConfig};
use lr_types::AppResult;

/// SEP-3415 `NotFound`.
pub const ERROR_NOT_FOUND: i32 = -32023;
/// SEP-3415 `Forbidden`.
pub const ERROR_FORBIDDEN: i32 = -32024;
/// SEP-3415 `ResourceExhausted`.
pub const ERROR_RESOURCE_EXHAUSTED: i32 = -32025;
/// SEP-3415 `Unsupported`.
pub const ERROR_UNSUPPORTED: i32 = -32026;

/// Synthetic event type of an upstream Claude Code channel.
pub const CHANNEL_EVENT_NAME: &str = "channel.message";
/// Synthetic event type of a classic resource update
/// (`notifications/resources/updated`), ingress U5.
pub const RESOURCE_EVENT_NAME: &str = "resource.updated";

/// Whether a server's remembered capabilities give it the synthetic
/// `resource.updated` event type: it accepts `resources/subscribe`, and its
/// own event catalogue has no event of that name (the upstream's would win).
fn offers_resource_updates(snapshot: &lr_config::UpstreamCapabilitySnapshot) -> bool {
    snapshot.push.resource_subscribe
        && !snapshot
            .event_catalogue
            .iter()
            .any(|e| e.get("name").and_then(Value::as_str) == Some(RESOURCE_EVENT_NAME))
}

/// Whether a server's remembered capabilities opt it into the Claude
/// Channels permission relay: a channel server that declares
/// `experimental["claude/channel/permission"]` as an object (`false` or
/// absent opts out).
fn offers_permission_relay(snapshot: &lr_config::UpstreamCapabilitySnapshot) -> bool {
    snapshot.push.channels
        && snapshot
            .capabilities
            .get("experimental")
            .and_then(|e| e.get(CLAUDE_CHANNEL_PERMISSION_CAPABILITY))
            .is_some_and(Value::is_object)
}

/// The `events/list` entry of the synthetic `resource.updated` event type.
fn resource_descriptor() -> Value {
    json!({
        "name": RESOURCE_EVENT_NAME,
        "description": "A resource of this server changed (notifications/resources/updated). \
            Pass `uri` to watch one resource; without it, the updates of resources already \
            subscribed to are delivered.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "uri": {
                    "type": "string",
                    "description": "URI of the resource to watch, as resources/list shows it"
                }
            }
        },
        "payloadSchema": {
            "type": "object",
            "properties": {
                "uri": {"type": "string"},
                "resource": {"type": "string"}
            },
            "required": ["uri"]
        }
    })
}

/// Arguments of one resource subscription.
fn resource_arguments(uri: &str) -> Map<String, Value> {
    let mut arguments = Map::new();
    arguments.insert("uri".to_string(), json!(uri));
    arguments
}

/// How often expired demand, sessions and leases are swept.
const SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// `nextPollMs` LocalRouter suggests to pollers.
const DOWNSTREAM_NEXT_POLL_MS: u64 = 1_000;
/// Default and largest `EventPoll` page.
const TOOL_POLL_DEFAULT: usize = 20;
const TOOL_POLL_MAX: usize = 100;
/// Recent event ids a channel pump remembers to skip duplicates.
const CHANNEL_DEDUPE_WINDOW: usize = 512;

/// LocalRouter event type for requests entering or leaving the approval queue.
pub const ADMIN_INTERCEPT_EVENT: &str = "intercept.changed";
const ADMIN_SOURCE: &str = crate::gateway::firewall::ADMIN_MCP_SERVER_ID;

/// Server id (and slug) of the built-in push test source for sessions that
/// opted into testing with [`super::PUSH_TEST_HEADER`].
pub const TEST_SOURCE_SERVER_ID: &str = "localrouter";
/// Display name of the test source.
pub const TEST_SOURCE_NAME: &str = "LocalRouter test source";
/// The test source's only event type (qualified: `localrouter__test.event`).
pub const TEST_EVENT_NAME: &str = "test.event";

/// Looks up a client's current configuration.
pub type ClientLookup = Arc<dyn Fn(&str) -> Option<lr_config::Client> + Send + Sync>;

/// Called whenever the held (Ask) queue changes: an event is held, decided
/// or released. The desktop app refreshes its pending-approvals view on it.
pub type HeldChangedListener = Arc<dyn Fn() + Send + Sync>;

/// A change Push Relay writes back to a client's configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushConfigChange {
    /// "Allow / Deny this event type permanently".
    EventPermission {
        server_id: String,
        event_name: String,
        permission: PushPermission,
    },
    /// "Always allow" a webhook callback URL.
    WebhookUrl { url: String },
}

/// Persists [`PushConfigChange`]s for a client (wired to the config file).
pub type PushConfigPersister = Arc<
    dyn Fn(String, PushConfigChange) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// One event type a client may receive.
#[derive(Debug, Clone)]
pub struct CatalogueEntry {
    pub qualified_name: String,
    pub server_id: String,
    pub server_slug: String,
    pub server_name: String,
    pub upstream_name: String,
    /// The upstream's `events/list` entry (empty for channel events).
    pub descriptor: Value,
    /// Push/poll modes the upstream offers (empty for channel events and
    /// resource updates).
    pub modes: Vec<EventDeliveryMode>,
    pub is_channel: bool,
    /// The synthetic `resource.updated` type: subscribed upstream with
    /// `resources/subscribe` for the `uri` argument.
    pub is_resource: bool,
    pub permission: PushPermission,
}

impl CatalogueEntry {
    /// `Mcp-Param-*` headers the upstream's `x-mcp-header` annotations ask
    /// for with these subscription arguments (SEP-3415). The catalogue
    /// holds only types whose annotations are valid.
    fn param_headers(&self, arguments: &Map<String, Value>) -> Vec<(String, String)> {
        let schema = self.descriptor.get("inputSchema").unwrap_or(&Value::Null);
        crate::transport::param_headers::annotations(schema)
            .map(|found| crate::transport::param_headers::headers_for(&found, arguments))
            .unwrap_or_default()
    }

    /// Check a consumer's subscription arguments against what the type
    /// accepts. A resource update takes nothing, or exactly one `uri`; any
    /// other type needs the arguments its schema requires.
    fn check_arguments(&self, arguments: &Map<String, Value>) -> Result<(), String> {
        let missing = self
            .descriptor
            .pointer("/inputSchema/required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|name| !arguments.contains_key(*name));
        if let Some(name) = missing {
            return Err(format!(
                "{} requires the argument {name}",
                self.qualified_name
            ));
        }
        if !self.is_resource || arguments.is_empty() {
            return Ok(());
        }
        if arguments.len() == 1 && arguments.get("uri").is_some_and(Value::is_string) {
            return Ok(());
        }
        Err(format!(
            "{} takes one optional argument, uri (a string)",
            self.qualified_name
        ))
    }
}

/// An upstream server as the UI shows it.
#[derive(Debug, Clone, Serialize)]
pub struct UpstreamSourceInfo {
    pub server_id: String,
    pub server_name: String,
    pub enabled: bool,
    /// `stdio`, `http` or `websocket`.
    pub transport: String,
    /// `shared` (one relay-owned connection) or `per_session` (stdio).
    pub connection: String,
    /// A snapshot exists and still matches the server's configuration.
    pub snapshot_current: bool,
    pub protocol_version: Option<String>,
    pub observed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub channels: bool,
    pub resource_subscribe: bool,
    pub event_types: Vec<UpstreamEventTypeInfo>,
}

/// One upstream event type as the UI shows it.
#[derive(Debug, Clone, Serialize)]
pub struct UpstreamEventTypeInfo {
    pub name: String,
    pub description: Option<String>,
    /// Modes the upstream offers (`push`, `poll`, `webhook`).
    pub modes: Vec<String>,
    /// The mode LocalRouter consumes (`push` preferred, else `poll`).
    pub ingress: Option<String>,
    pub supported: bool,
    pub unsupported_reason: Option<String>,
}

/// Live ingress of one upstream event type, for the UI.
#[derive(Debug, Clone, Serialize)]
pub struct EventIngressStatus {
    /// The upstream's own event name (`channel.message` for Claude Code
    /// channel messages).
    pub event: String,
    /// `push`, `poll` or `channel` while LocalRouter listens.
    pub ingress_mode: Option<String>,
    /// `listening` (stream open, polling, or channel sessions live),
    /// `connecting` (subscribed, no answer yet), `reconnecting` (the last
    /// attempt failed; `last_error` says why) or `idle` (nothing consumes
    /// it, so LocalRouter is not listening).
    pub state: String,
    pub last_error: Option<String>,
    /// Open upstream subscriptions for it (one per connection and
    /// arguments).
    pub subscriptions: usize,
    /// Events received from the upstream since LocalRouter started.
    pub events_received: u64,
    pub last_event_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// What LocalRouter is doing with one server's push right now, for the UI.
#[derive(Debug, Clone, Serialize)]
pub struct ServerPushStatus {
    pub server_id: String,
    /// At least one event type is `listening`.
    pub listening: bool,
    /// Event types with an open subscription, live channel sessions, or
    /// events received since start. A type missing here is idle with no
    /// events.
    pub event_types: Vec<EventIngressStatus>,
    /// Events received from this server since LocalRouter started.
    pub events_received: u64,
    pub last_event_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Clients consuming this server's events right now (an open stream,
    /// a recent poll, a webhook, a watch, or a channel session).
    pub consuming_clients: usize,
    /// Downstream sessions among those consumers.
    pub consuming_sessions: usize,
}

/// Events received from one upstream event type since start.
#[derive(Debug, Clone, Copy, Default)]
struct ReceivedCount {
    count: u64,
    last: Option<chrono::DateTime<chrono::Utc>>,
}

/// One event type of one client, with its effective permission.
#[derive(Debug, Clone, Serialize)]
pub struct ClientEventTypeInfo {
    pub qualified_name: String,
    pub server_id: String,
    pub event_name: String,
    pub permission: PushPermission,
    /// A session-scoped decision overrides the configured permission.
    pub session_override: Option<PushPermission>,
    /// The built-in push test source, not an upstream server.
    pub test_source: bool,
}

/// A client's webhook subscription as the UI shows it.
#[derive(Debug, Clone, Serialize)]
pub struct WebhookSubscriptionInfo {
    pub id: String,
    pub client_id: String,
    pub client_name: String,
    pub server_id: String,
    /// Slugified server name (the prefix of `event`).
    pub server_name: String,
    /// The upstream's own event name.
    pub event_name: String,
    /// Qualified name, `<server slug>__<event>`.
    pub event: String,
    pub url: String,
    /// `awaiting_approval`, `active`, `suspended`, `denied`.
    pub state: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub delivered: u64,
    pub last_error: Option<String>,
}

/// Which fallback tools a session sees.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolsView {
    pub gate: bool,
    pub list: bool,
    pub poll: bool,
    pub wait: bool,
}

/// What the `_push_relay` virtual server knows about a session.
#[derive(Debug, Clone, Default)]
pub struct PushToolsState {
    pub client_id: String,
    pub session_key: Option<String>,
    pub is_stdio_bridge: bool,
    pub declares_events: bool,
    pub visible_servers: Vec<String>,
    /// The session opted into the built-in push test source.
    pub push_test_source: bool,
}

impl PushToolsState {
    fn localrouter_only(&self) -> bool {
        self.session_key
            .as_deref()
            .is_some_and(crate::gateway::types::is_localrouter_session)
    }
}

/// What [`PushRelay::send_test_event`] produced.
#[derive(Debug, Clone, Serialize)]
pub struct TestEventSent {
    pub event_id: String,
    /// `localrouter__test.event`.
    pub name: String,
    /// Clients the occurrence was admitted to (each under its own permission).
    pub client_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HolderKind {
    Stream,
    Poll,
    Channel,
    Webhook,
    Watch,
    Tools,
}

impl HolderKind {
    fn egress(&self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Poll => "poll",
            Self::Channel => "channel",
            Self::Webhook => "webhook",
            Self::Watch | Self::Tools => "tools",
        }
    }
}

/// One consumer's demand for upstream subscriptions.
struct Holder {
    client_id: String,
    /// The downstream session that reads for this consumer; `None` for
    /// webhook deliveries and `/events/watch`, which no session reads.
    session_key: Option<String>,
    kind: HolderKind,
    keys: HashMap<SubscriptionKey, SubscriptionSpec>,
    expires: Option<Instant>,
    /// For a consumer no session reads for: what `keys` are made from.
    unattached: Option<Arc<Unattached>>,
    /// The sessions whose own servers an unattached consumer listens to.
    sessions: HashSet<String>,
    /// Keeps `sessions`, and so their server processes, alive.
    holds: Vec<crate::gateway::SessionHold>,
}

impl Holder {
    fn new(
        client_id: &str,
        session_key: Option<&str>,
        kind: HolderKind,
        keys: HashMap<SubscriptionKey, SubscriptionSpec>,
    ) -> Self {
        Self {
            client_id: client_id.to_string(),
            session_key: session_key.map(str::to_string),
            kind,
            keys,
            expires: None,
            unattached: None,
            sessions: HashSet::new(),
            holds: Vec::new(),
        }
    }
}

/// The demand of a webhook or `/events/watch`, which outlives sessions. A
/// server with one process per session is heard through a live session of
/// the client, chosen again whenever that changes.
struct Unattached {
    entries: Vec<CatalogueEntry>,
    arguments: Map<String, Value>,
    /// The session that asked for it, preferred while it lives.
    preferred: Option<String>,
}

/// A decision for the rest of this run about one event type of one client.
/// It holds until the setting it overrides changes.
#[derive(Debug, Clone, Copy)]
struct SessionOverride {
    permission: PushPermission,
    /// What the configuration said when the decision was made.
    configured: Configured,
    /// The Monitor intercept rule it was made under: it answers that rule,
    /// and no later one.
    intercept: Option<u64>,
}

/// The configured permission of an event type and the setting that decides.
type Configured = (PermissionLevel, PushPermission);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionLevel {
    Event,
    Server,
    Client,
    Global,
}

fn configured_permission(
    client: &lr_config::Client,
    config: &PushRelayConfig,
    server_id: &str,
    event_name: &str,
) -> Configured {
    let permissions = &client.push_permissions;
    let event = lr_config::PushPermissions::event_key(server_id, event_name);
    let level = if permissions.events.contains_key(&event) {
        PermissionLevel::Event
    } else if permissions.servers.contains_key(server_id) {
        PermissionLevel::Server
    } else if permissions.global.is_some() {
        PermissionLevel::Client
    } else {
        PermissionLevel::Global
    };
    (level, client.push_permission(config, server_id, event_name))
}

struct SessionInfo {
    ctx: PushRelaySessionContext,
    /// Names this session called an `events/*` method for: their channel
    /// copies stop.
    claimed: HashSet<String>,
    streams: usize,
    channel: Option<CancellationToken>,
    signature: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebhookState {
    AwaitingApproval,
    Active,
    Suspended,
    Denied,
}

impl WebhookState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::AwaitingApproval => "awaiting_approval",
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Denied => "denied",
        }
    }
}

struct WebhookSubscription {
    id: String,
    client_id: String,
    client_name: String,
    entry: CatalogueEntry,
    arguments: Map<String, Value>,
    url: String,
    secret: Mutex<webhook::SigningSecret>,
    expires_at: Mutex<chrono::DateTime<chrono::Utc>>,
    position: AtomicU64,
    state: Mutex<WebhookState>,
    delivered: AtomicU64,
    last_error: Mutex<Option<String>>,
    cancel: CancellationToken,
}

struct AskState {
    queues: AskQueues,
    workers: HashSet<(String, String)>,
}

/// Parameters shared by `events/poll`, `events/stream` and `events/subscribe`.
struct EventParams {
    name: String,
    arguments: Map<String, Value>,
    cursor: Option<String>,
    max_events: Option<u64>,
    /// `events/stream`: the client's suggested heartbeat interval (SEP-3415).
    heartbeat_ms: Option<u64>,
}

fn parse_event_params(params: Option<&Value>) -> Result<EventParams, String> {
    let params = params
        .and_then(Value::as_object)
        .ok_or("params are required")?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or("name is required")?
        .to_string();
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err("arguments must be an object".into()),
    };
    let cursor = match params.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err("cursor must be a string or null".into()),
    };
    let max_events = match params.get("maxEvents") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("maxEvents must be a positive integer")?,
        ),
    };
    Ok(EventParams {
        name,
        arguments,
        cursor,
        max_events,
        heartbeat_ms: params.get("heartbeatMs").and_then(Value::as_u64),
    })
}

fn error_response(id: Value, code: i32, message: &str, data: Option<Value>) -> JsonRpcResponse {
    JsonRpcResponse::error(id, JsonRpcError::custom(code, message, data))
}

fn invalid_params(id: Value, message: impl Into<String>) -> JsonRpcResponse {
    JsonRpcResponse::error(id, JsonRpcError::invalid_params(message))
}

fn not_found(id: Value) -> JsonRpcResponse {
    error_response(
        id,
        ERROR_NOT_FOUND,
        "NotFound",
        Some(json!({"kind": "event"})),
    )
}

fn notification(method: &str, params: Value) -> JsonRpcNotification {
    JsonRpcNotification {
        jsonrpc: "2.0".to_string(),
        method: method.to_string(),
        params: Some(params),
    }
}

fn tag_subscription(mut params: Value, id: &Value) -> Value {
    if let Some(obj) = params.as_object_mut() {
        obj.insert("_meta".to_string(), json!({ SUBSCRIPTION_ID_META_KEY: id }));
    }
    params
}

fn session_stream_key(session_key: &str, id: &Value) -> String {
    format!(
        "{session_key}\u{1f}{}",
        crate::transport::rpc_stream::id_key(id)
    )
}

/// The Push Relay. Register with [`McpGateway::set_push_relay`] and its
/// fallback tools with [`McpGateway::register_virtual_server`]
/// ([`Self::tools_server`]).
pub struct PushRelay {
    weak: Weak<PushRelay>,
    gateway: McpGateway,
    config: RwLock<PushRelayConfig>,
    limits: Arc<RwLock<PushRelayLimits>>,
    clients: ClientLookup,
    persister: RwLock<Option<PushConfigPersister>>,
    held_listener: RwLock<Option<HeldChangedListener>>,
    cursor_key: CursorKey,
    journals: DashMap<String, Arc<Mutex<ClientJournal>>>,
    sessions: DashMap<String, SessionInfo>,
    holders: Mutex<HashMap<String, Holder>>,
    /// The subscriptions open for each client as of the last
    /// [`Self::reconcile`], which holds this lock while it works.
    demand: Mutex<HashSet<(String, SubscriptionKey)>>,
    hub: UpstreamHub,
    /// Events received per (server id, upstream event name) since start.
    received: Mutex<HashMap<(String, String), ReceivedCount>>,
    ask: Mutex<AskState>,
    ask_wakers: DashMap<(String, String), Arc<Notify>>,
    /// By (client id, server id, upstream event name).
    overrides: DashMap<(String, String, String), SessionOverride>,
    streams: DashMap<String, CancellationToken>,
    webhooks: DashMap<String, Arc<WebhookSubscription>>,
    /// Webhook URLs approved for this run only (client id, URL). Those
    /// approved for good are in the client's configuration.
    approved_urls: DashSet<(String, String)>,
    /// Wakes readers that must notice changed permissions.
    settings_changed: tokio::sync::watch::Sender<u64>,
    /// Claude Code permission prompts awaiting a verdict, per bridge session.
    permissions: Mutex<PermissionRequests>,
    local_base_url: RwLock<Option<String>>,
    background: AtomicBool,
    http: reqwest::Client,
}

impl PushRelay {
    pub fn new(gateway: McpGateway, config: PushRelayConfig, clients: ClientLookup) -> Arc<Self> {
        let limits = Arc::new(RwLock::new(PushRelayLimits::from_config(&config)));
        Arc::new_cyclic(|weak: &Weak<PushRelay>| {
            let ingest_weak = weak.clone();
            let channel_weak = weak.clone();
            let gap_weak = weak.clone();
            let hub = UpstreamHub::new(
                gateway.clone(),
                limits.clone(),
                Arc::new(move |key, event, mode| {
                    if let Some(relay) = ingest_weak.upgrade() {
                        relay.ingest(key, event, mode);
                    }
                }),
                Arc::new(move |server_id, notification| {
                    if let Some(relay) = channel_weak.upgrade() {
                        relay.ingest_shared_notification(server_id, notification);
                    }
                }),
                Arc::new(move |key| {
                    if let Some(relay) = gap_weak.upgrade() {
                        relay.upstream_gap(key);
                    }
                }),
            );
            Self {
                weak: weak.clone(),
                http: webhook::http_client(PushRelayLimits::default().webhook_timeout()),
                gateway,
                config: RwLock::new(config),
                limits,
                clients,
                persister: RwLock::new(None),
                held_listener: RwLock::new(None),
                cursor_key: CursorKey::new(),
                journals: DashMap::new(),
                sessions: DashMap::new(),
                holders: Mutex::new(HashMap::new()),
                demand: Mutex::new(HashSet::new()),
                hub,
                received: Mutex::new(HashMap::new()),
                ask: Mutex::new(AskState {
                    queues: AskQueues::default(),
                    workers: HashSet::new(),
                }),
                ask_wakers: DashMap::new(),
                overrides: DashMap::new(),
                streams: DashMap::new(),
                webhooks: DashMap::new(),
                approved_urls: DashSet::new(),
                settings_changed: tokio::sync::watch::channel(0).0,
                permissions: Mutex::new(PermissionRequests::default()),
                local_base_url: RwLock::new(None),
                background: AtomicBool::new(false),
            }
        })
    }

    fn this(&self) -> Arc<Self> {
        self.weak
            .upgrade()
            .expect("PushRelay is alive while in use")
    }

    /// The `_push_relay` virtual server providing the fallback tools.
    pub fn tools_server(&self) -> Arc<super::tools::PushRelayTools> {
        Arc::new(super::tools::PushRelayTools::new(self.weak.clone()))
    }

    /// Install the callback that writes permanent decisions to the config.
    pub fn set_persister(&self, persister: PushConfigPersister) {
        *self.persister.write() = Some(persister);
    }

    /// Install the callback told about every change to the held queue.
    pub fn set_held_changed_listener(&self, listener: HeldChangedListener) {
        *self.held_listener.write() = Some(listener);
    }

    fn held_changed(&self) {
        let listener = self.held_listener.read().clone();
        if let Some(listener) = listener {
            listener();
        }
    }

    /// Where programs on this machine reach LocalRouter's HTTP server
    /// (usually `http://127.0.0.1:<port>`), used in the `EventWait` commands.
    pub fn set_local_base_url(&self, url: impl Into<String>) {
        *self.local_base_url.write() = Some(url.into());
    }

    /// Apply changed Push Relay settings (also forwarded to the gateway).
    /// The channel rate takes effect on the next message; existing journals
    /// adopt the history bounds at once, dropping their oldest entries when
    /// the bounds were lowered.
    pub fn update_config(&self, config: &PushRelayConfig) {
        *self.config.write() = config.clone();
        self.limits.write().apply_config(config);
        self.prune_journals();
        self.gateway.update_push_relay_config(config);
        self.refresh();
    }

    /// Replace every limit, the user settings included until the next
    /// [`Self::update_config`]. Tests use this to reach a bound quickly.
    #[doc(hidden)]
    pub fn set_limits(&self, limits: PushRelayLimits) {
        *self.limits.write() = limits;
    }

    /// The limits in force.
    pub fn limits(&self) -> PushRelayLimits {
        self.limits.read().clone()
    }

    /// Entries held in a client's journal (0 when it has none).
    pub fn journal_len(&self, client_id: &str) -> usize {
        self.journals
            .get(client_id)
            .map(|j| j.lock().len())
            .unwrap_or(0)
    }

    fn prune_journals(&self) {
        let limits = JournalLimits::from_limits(&self.limits.read());
        for journal in self.journals.iter() {
            journal.lock().prune(&limits);
        }
    }

    /// Re-evaluate permissions after client settings changed: list changes
    /// are announced, channel demand recomputed, streams, watches and webhook
    /// subscriptions of types now Off end, session decisions about a changed
    /// setting are forgotten, and upstream subscriptions nobody may receive
    /// any more close.
    pub fn notify_clients_changed(&self) {
        self.refresh();
    }

    fn refresh(&self) {
        // The newest explicit choice wins: a decision made before the setting
        // changed must not come back when it is set to its old value again
        let config = self.config();
        self.overrides.retain(|(client_id, server_id, event), o| {
            self.client(client_id).is_some_and(|client| {
                configured_permission(&client, &config, server_id, event) == o.configured
            })
        });
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let ended: Vec<String> = self
            .webhooks
            .iter()
            .filter(|w| !self.receives(&w.client_id, &w.entry.server_id, &w.entry.upstream_name))
            .map(|w| w.key().clone())
            .collect();
        for id in ended {
            self.end_webhook(&id);
        }
        self.settings_changed.send_modify(|n| *n += 1);
        let contexts: Vec<PushRelaySessionContext> =
            self.sessions.iter().map(|s| s.ctx.clone()).collect();
        for ctx in contexts {
            if ctx.is_stdio_bridge {
                self.ensure_channel(&ctx);
            }
        }
        // Held events whose type is no longer Ask follow the new permission
        let held = self.ask.lock().queues.list();
        for (_, event) in held.into_iter().filter(|(_, e)| e.decision.is_none()) {
            let Some(client) = self.client(&event.client_id) else {
                continue;
            };
            let action = match self.permission(
                &client,
                &event.occurrence.server_id,
                &event.occurrence.upstream_name,
            ) {
                PushPermission::Allow => PushDecisionAction::Allow,
                PushPermission::Off => PushDecisionAction::Deny,
                PushPermission::Ask => continue,
            };
            let _ = self.decide(&event.hold_id, PushDecision::new(action));
        }
        self.check_list_changed();
        self.reconcile();
    }

    pub fn config(&self) -> PushRelayConfig {
        self.config.read().clone()
    }

    fn ensure_background(&self) {
        if self.background.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = self.weak.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let Some(relay) = weak.upgrade() else {
                    return;
                };
                relay.sweep();
            }
        });
    }

    // ---------------------------------------------------------------
    // Permissions and catalogue
    // ---------------------------------------------------------------

    fn client(&self, client_id: &str) -> Option<lr_config::Client> {
        (self.clients)(client_id)
    }

    fn server_visible(&self, client: &lr_config::Client, server_id: &str) -> bool {
        self.gateway
            .server_manager
            .get_config(server_id)
            .is_some_and(|config| {
                !client
                    .mcp_permissions
                    .allowed_server_ids(std::iter::once(&config))
                    .is_empty()
            })
    }

    /// Servers a client may see under its MCP permissions.
    pub fn visible_servers(&self, client: &lr_config::Client) -> Vec<String> {
        client
            .mcp_permissions
            .allowed_server_ids(&self.gateway.server_manager.list_configs())
    }

    /// Whether any push could reach this client: it is enabled, has no
    /// restricted privacy profile, and the global default or one of its
    /// overrides (configured or decided for the session) is not `Off`. When
    /// false nothing is advertised to it, nothing is subscribed upstream on
    /// its behalf and its sessions never wait for first discovery.
    pub fn push_possible(&self, client: &lr_config::Client) -> bool {
        let config = self.config.read();
        client.enabled
            && !client.security.privacy.restricted()
            && (client.security.admin_mcp.intercept
                || client.may_receive_push(&config)
                || self.overrides.iter().any(|o| {
                    let (client_id, server_id, event) = o.key();
                    *client_id == client.id
                        && o.permission != PushPermission::Off
                        && o.configured == configured_permission(client, &config, server_id, event)
                }))
    }

    /// The decision for this run that overrides an event type's setting.
    fn session_override(
        &self,
        client: &lr_config::Client,
        config: &PushRelayConfig,
        server_id: &str,
        event_name: &str,
    ) -> Option<SessionOverride> {
        self.overrides
            .get(&(
                client.id.clone(),
                server_id.to_string(),
                event_name.to_string(),
            ))
            .map(|o| *o)
            .filter(|o| {
                o.configured == configured_permission(client, config, server_id, event_name)
            })
    }

    /// Whether an event type is anything but Off for a client.
    fn receives(&self, client_id: &str, server_id: &str, event_name: &str) -> bool {
        self.client(client_id).is_some_and(|client| {
            self.permission(&client, server_id, event_name) != PushPermission::Off
        })
    }

    /// Effective permission of one upstream event type for one client. Never
    /// wider than the client's MCP access; restricted privacy profiles turn
    /// everything off.
    pub fn permission(
        &self,
        client: &lr_config::Client,
        server_id: &str,
        event_name: &str,
    ) -> PushPermission {
        if server_id == ADMIN_SOURCE {
            return if event_name == ADMIN_INTERCEPT_EVENT
                && client.credentials_active()
                && !client.security.privacy.restricted()
                && client.security.admin_mcp.intercept
            {
                PushPermission::Allow
            } else {
                PushPermission::Off
            };
        }
        let config = self.config.read();
        if !client.enabled
            || client.security.privacy.restricted()
            || (!self.is_test_source(server_id) && !self.server_visible(client, server_id))
        {
            return PushPermission::Off;
        }
        let decided = self.session_override(client, &config, server_id, event_name);
        let permission = match &decided {
            Some(decided) => decided.permission,
            None => client.push_permission(&config, server_id, event_name),
        };
        let intercept = self
            .gateway
            .firewall_manager
            .matching_intercept(&client.id, InterceptCategory::PushEvent);
        let answered = decided.is_some_and(|decided| decided.intercept == intercept);
        if permission == PushPermission::Allow && intercept.is_some() && !answered {
            PushPermission::Ask
        } else {
            permission
        }
    }

    /// The built-in test source: [`TEST_SOURCE_SERVER_ID`], unless a real
    /// MCP server happens to use that id.
    fn is_test_source(&self, server_id: &str) -> bool {
        server_id == TEST_SOURCE_SERVER_ID
            && self.gateway.server_manager.get_config(server_id).is_none()
    }

    /// Every upstream event type of `visible` servers this client may
    /// receive. The test source is never part of it.
    pub fn catalogue(&self, client: &lr_config::Client, visible: &[String]) -> Vec<CatalogueEntry> {
        self.catalogue_for(client, visible, false, false)
    }

    /// The test source's catalogue entry for a client, unless Off.
    fn test_entry(&self, client: &lr_config::Client) -> Option<CatalogueEntry> {
        if self
            .gateway
            .server_manager
            .get_config(TEST_SOURCE_SERVER_ID)
            .is_some()
        {
            return None;
        }
        let permission = self.permission(client, TEST_SOURCE_SERVER_ID, TEST_EVENT_NAME);
        (permission != PushPermission::Off).then(|| CatalogueEntry {
            qualified_name: format!("{TEST_SOURCE_SERVER_ID}__{TEST_EVENT_NAME}"),
            server_id: TEST_SOURCE_SERVER_ID.to_string(),
            server_slug: TEST_SOURCE_SERVER_ID.to_string(),
            server_name: TEST_SOURCE_NAME.to_string(),
            upstream_name: TEST_EVENT_NAME.to_string(),
            descriptor: json!({
                "name": TEST_EVENT_NAME,
                "description": "Test events sent from LocalRouter (Try it out → MCP → Push). Only sessions that opted into push testing see this source.",
                "delivery": ["push", "poll"],
                "inputSchema": {"type": "object"},
                "payloadSchema": {"type": "object"},
            }),
            modes: vec![EventDeliveryMode::Push, EventDeliveryMode::Poll],
            is_channel: false,
            is_resource: false,
            permission,
        })
    }

    /// Whether classic resource updates are an ingress (U5).
    fn resource_ingress(&self) -> bool {
        self.limits.read().resource_update_ingress
    }

    /// Enabled servers among `server_ids` whose remembered capabilities
    /// include push this relay consumes.
    fn push_sources(&self, server_ids: &[String]) -> Vec<RememberedPushSource> {
        self.gateway
            .remembered_push_sources(server_ids, self.resource_ingress())
    }

    /// The catalogue, with the test source added when `include_test` (the
    /// reading session opted into push testing).
    fn catalogue_for(
        &self,
        client: &lr_config::Client,
        visible: &[String],
        include_test: bool,
        localrouter_only: bool,
    ) -> Vec<CatalogueEntry> {
        if !self.push_possible(client) {
            return Vec::new();
        }
        let mut entries = Vec::new();
        if localrouter_only
            && self.permission(client, ADMIN_SOURCE, ADMIN_INTERCEPT_EVENT) == PushPermission::Allow
        {
            entries.push(CatalogueEntry {
                qualified_name: format!("{ADMIN_SOURCE}__{ADMIN_INTERCEPT_EVENT}"),
                server_id: ADMIN_SOURCE.to_string(),
                server_slug: ADMIN_SOURCE.to_string(),
                server_name: "LocalRouter".into(),
                upstream_name: ADMIN_INTERCEPT_EVENT.to_string(),
                descriptor: json!({
                    "name": ADMIN_INTERCEPT_EVENT,
                    "description": "A request matching your LocalRouter Monitor rule entered or left the pending approval queue.",
                    "delivery": ["push", "poll"],
                    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
                    "payloadSchema": {"type": "object"},
                }),
                modes: vec![EventDeliveryMode::Push, EventDeliveryMode::Poll],
                is_channel: false,
                is_resource: false,
                permission: PushPermission::Allow,
            });
        }
        if include_test {
            entries.extend(self.test_entry(client));
        }
        let resource_ingress = self.resource_ingress();
        for source in self.push_sources(visible) {
            let slug = crate::gateway::types::slugify(&source.server_name);
            for descriptor in &source.snapshot.event_catalogue {
                let Some(name) = descriptor.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let modes: Vec<EventDeliveryMode> = super::delivery_modes(descriptor)
                    .into_iter()
                    .filter(|m| matches!(m, EventDeliveryMode::Push | EventDeliveryMode::Poll))
                    .collect();
                if modes.is_empty() {
                    continue;
                }
                // SEP-3415: a type whose `x-mcp-header` annotations break the
                // transport's rules is left out of `events/list`.
                if let Err(why) = crate::transport::param_headers::annotations(
                    descriptor.get("inputSchema").unwrap_or(&Value::Null),
                ) {
                    // Warned once when the catalogue was read (observe_upstream)
                    tracing::debug!(
                        "Push Relay: leaving out event type {} of {}: {}",
                        name,
                        source.server_name,
                        why
                    );
                    continue;
                }
                let permission = self.permission(client, &source.server_id, name);
                if permission == PushPermission::Off {
                    continue;
                }
                entries.push(CatalogueEntry {
                    qualified_name: format!("{slug}__{name}"),
                    server_id: source.server_id.clone(),
                    server_slug: slug.clone(),
                    server_name: source.server_name.clone(),
                    upstream_name: name.to_string(),
                    descriptor: descriptor.clone(),
                    modes,
                    is_channel: false,
                    is_resource: false,
                    permission,
                });
            }
            if resource_ingress && offers_resource_updates(&source.snapshot) {
                let permission = self.permission(client, &source.server_id, RESOURCE_EVENT_NAME);
                if permission != PushPermission::Off {
                    entries.push(CatalogueEntry {
                        qualified_name: format!("{slug}__{RESOURCE_EVENT_NAME}"),
                        server_id: source.server_id.clone(),
                        server_slug: slug.clone(),
                        server_name: source.server_name.clone(),
                        upstream_name: RESOURCE_EVENT_NAME.to_string(),
                        descriptor: resource_descriptor(),
                        modes: Vec::new(),
                        is_channel: false,
                        is_resource: true,
                        permission,
                    });
                }
            }
            if source.snapshot.push.channels {
                let permission = self.permission(client, &source.server_id, CHANNEL_EVENT_NAME);
                if permission != PushPermission::Off {
                    entries.push(CatalogueEntry {
                        qualified_name: format!("{slug}__{CHANNEL_EVENT_NAME}"),
                        server_id: source.server_id.clone(),
                        server_slug: slug.clone(),
                        server_name: source.server_name.clone(),
                        upstream_name: CHANNEL_EVENT_NAME.to_string(),
                        descriptor: Value::Null,
                        modes: Vec::new(),
                        is_channel: true,
                        is_resource: false,
                        permission,
                    });
                }
            }
        }
        entries.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
        entries
    }

    fn session_catalogue(&self, ctx: &PushRelaySessionContext) -> Vec<CatalogueEntry> {
        match self.client(&ctx.client_id) {
            Some(client) => self.catalogue_for(
                &client,
                &ctx.visible_servers,
                ctx.push_test_source,
                crate::gateway::types::is_localrouter_session(&ctx.session_key),
            ),
            None => Vec::new(),
        }
    }

    /// The `events/list` descriptor of an entry for this relay's delivery modes.
    fn descriptor(&self, entry: &CatalogueEntry) -> Value {
        let delivery = ["poll", "push", "webhook"];
        let upstream_description = entry
            .descriptor
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or(if entry.is_channel {
                "A message the server sent as a Claude Code channel notification."
            } else {
                ""
            });
        let mut descriptor = json!({
            "name": entry.qualified_name,
            "description": format!("[{}] {}", entry.server_name, upstream_description).trim_end().to_string(),
            "delivery": delivery,
            "inputSchema": entry
                .descriptor
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object"})),
        });
        if entry.is_channel {
            descriptor["payloadSchema"] = json!({
                "type": "object",
                "properties": {
                    "content": {"type": "string"},
                    "meta": {"type": "object", "additionalProperties": {"type": "string"}}
                },
                "required": ["content"]
            });
        } else if let Some(schema) = entry.descriptor.get("payloadSchema") {
            descriptor["payloadSchema"] = schema.clone();
        }
        descriptor
    }

    // ---------------------------------------------------------------
    // Sessions, demand and upstream subscriptions
    // ---------------------------------------------------------------

    /// Learn (or refresh) a downstream session.
    pub fn observe(&self, ctx: &PushRelaySessionContext) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        self.ensure_background();
        self.sessions
            .entry(ctx.session_key.clone())
            .and_modify(|s| s.ctx = ctx.clone())
            .or_insert_with(|| SessionInfo {
                ctx: ctx.clone(),
                claimed: HashSet::new(),
                streams: 0,
                channel: None,
                signature: None,
            });
        if ctx.is_stdio_bridge {
            self.ensure_channel(ctx);
        }
    }

    fn claim(&self, session_key: &str, name: &str) {
        if let Some(mut session) = self.sessions.get_mut(session_key) {
            session.claimed.insert(name.to_string());
        }
    }

    /// Whether a server runs one process per session.
    fn runs_per_session(&self, server_id: &str) -> bool {
        self.gateway
            .server_manager
            .get_config(server_id)
            .is_some_and(|config| {
                matches!(
                    config.transport_config,
                    lr_config::McpTransportConfig::Stdio { .. }
                )
            })
    }

    /// The upstream subscription a reader needs. For a server that runs one
    /// process per session it is that of `session_key`; without a session
    /// there is none.
    fn subscription_for(
        &self,
        session_key: Option<&str>,
        entry: &CatalogueEntry,
        arguments: &Map<String, Value>,
    ) -> Option<(SubscriptionKey, SubscriptionSpec)> {
        if entry.is_channel {
            return None;
        }
        // A resource update is subscribed upstream per URI; a reader that
        // names none opens nothing.
        let (arguments, resource_uri) = if entry.is_resource {
            let uri = arguments.get("uri").and_then(Value::as_str)?;
            (resource_arguments(uri), Some(uri.to_string()))
        } else {
            (arguments.clone(), None)
        };
        self.gateway.server_manager.get_config(&entry.server_id)?;
        let scope = if self.runs_per_session(&entry.server_id) {
            ConnectionScope::Session(session_key?.to_string())
        } else {
            ConnectionScope::Shared
        };
        Some((
            SubscriptionKey {
                scope,
                server_id: entry.server_id.clone(),
                event: entry.upstream_name.clone(),
                args_key: canonical_json(&Value::Object(arguments.clone())),
            },
            SubscriptionSpec {
                param_headers: entry.param_headers(&arguments),
                arguments,
                modes: entry.modes.clone(),
                resource_uri,
            },
        ))
    }

    /// The session of `client_id` through which an unattached consumer hears
    /// a server that runs per session: the preferred one, else the one it
    /// has, else any other, as long as the server runs there.
    fn session_running(
        &self,
        client_id: &str,
        server_id: &str,
        preferred: Option<&str>,
        current: &HashSet<String>,
    ) -> Option<String> {
        let mut known: Vec<&str> = preferred.into_iter().collect();
        known.extend(current.iter().map(String::as_str));
        let runs = |key: &str| self.gateway.session_runs_server(key, client_id, server_id);
        if let Some(key) = known.iter().find(|key| runs(key) == Some(true)) {
            return Some(key.to_string());
        }
        let mut others: Vec<String> = self
            .gateway
            .get_sessions_for_client(client_id)
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        others.sort();
        others
            .iter()
            .find(|key| runs(key) == Some(true))
            .cloned()
            // Nowhere yet: a server may still be starting
            .or_else(|| {
                known
                    .iter()
                    .find(|key| runs(key).is_some())
                    .map(|key| key.to_string())
            })
            .or_else(|| others.into_iter().next())
    }

    /// Give every unattached consumer the subscriptions of sessions that are
    /// alive now.
    fn attach_holders(&self) {
        let unattached: Vec<(String, String, Arc<Unattached>, HashSet<String>)> = self
            .holders
            .lock()
            .iter()
            .filter_map(|(id, h)| {
                Some((
                    id.clone(),
                    h.client_id.clone(),
                    h.unattached.clone()?,
                    h.sessions.clone(),
                ))
            })
            .collect();
        for (id, client_id, wanted, current) in unattached {
            let mut sessions = HashSet::new();
            let mut keys = HashMap::new();
            for entry in &wanted.entries {
                // Channel messages come over the sessions' own connections
                let session = (entry.is_channel || self.runs_per_session(&entry.server_id))
                    .then(|| {
                        self.session_running(
                            &client_id,
                            &entry.server_id,
                            wanted.preferred.as_deref(),
                            &current,
                        )
                    })
                    .flatten();
                keys.extend(self.subscription_for(session.as_deref(), entry, &wanted.arguments));
                sessions.extend(session);
            }
            if let Some(holder) = self.holders.lock().get_mut(&id) {
                if holder.expires.is_none() && (holder.holds.is_empty() || sessions != current) {
                    holder.holds = sessions
                        .iter()
                        .map(|key| self.gateway.hold_session(key))
                        .collect();
                }
                holder.keys = keys;
                holder.sessions = sessions;
            }
        }
    }

    /// Bring `sessions` up to date with those an unattached consumer listens
    /// to. Between two sessions it still belongs to the last one. Returns
    /// whether it moved: it may have missed what came in between.
    fn follow_sessions(&self, holder_id: &str, sessions: &mut HashSet<String>) -> bool {
        let holders = self.holders.lock();
        let Some(holder) = holders.get(holder_id).filter(|h| !h.sessions.is_empty()) else {
            return false;
        };
        let moved = !sessions.is_subset(&holder.sessions);
        sessions.clone_from(&holder.sessions);
        moved
    }

    /// Make `session_key` the session an unattached consumer prefers.
    fn prefer_session(&self, holder_id: &str, session_key: &str) {
        {
            let mut holders = self.holders.lock();
            let Some(holder) = holders.get_mut(holder_id) else {
                return;
            };
            match &holder.unattached {
                Some(wanted) if wanted.preferred.as_deref() != Some(session_key) => {
                    holder.unattached = Some(Arc::new(Unattached {
                        entries: wanted.entries.clone(),
                        arguments: wanted.arguments.clone(),
                        preferred: Some(session_key.to_string()),
                    }));
                }
                _ => return,
            }
        }
        self.reconcile();
    }

    fn set_holder(&self, id: String, holder: Holder) {
        self.holders.lock().insert(id, holder);
        self.reconcile();
    }

    /// Keep a demand for the lease time. A session (or, for watches, a
    /// client) has a bounded number of leases; the one that would end first
    /// gives way to a new one.
    fn lease_holder(&self, id: String, holder: Holder) {
        self.insert_lease(&mut self.holders.lock(), id, holder);
        self.reconcile();
    }

    /// Turn the demand `id` into a lease, unless it is gone already. Both
    /// happen under one lock: demand that is missing for a moment closes its
    /// upstream subscriptions.
    fn holder_to_lease(&self, id: &str, lease_id: String, kind: HolderKind) {
        {
            let mut holders = self.holders.lock();
            let Some(mut holder) = holders.remove(id) else {
                return;
            };
            holder.kind = kind;
            self.insert_lease(&mut holders, lease_id, holder);
        }
        self.reconcile();
    }

    fn insert_lease(&self, holders: &mut HashMap<String, Holder>, id: String, mut holder: Holder) {
        let (lease, max) = {
            let limits = self.limits.read();
            (limits.demand_lease(), limits.max_leases_per_session.max(1))
        };
        holder.expires = Some(Instant::now() + lease);
        holder.holds.clear();
        holders.remove(&id);
        let mut leases: Vec<(Instant, String)> = holders
            .iter()
            .filter(|(_, h)| h.client_id == holder.client_id && h.session_key == holder.session_key)
            .filter_map(|(id, h)| Some((h.expires?, id.clone())))
            .collect();
        leases.sort();
        let excess = (leases.len() + 1).saturating_sub(max);
        for (_, oldest) in leases.into_iter().take(excess) {
            holders.remove(&oldest);
        }
        holders.insert(id, holder);
    }

    fn remove_holder(&self, id: &str) {
        if self.holders.lock().remove(id).is_some() {
            self.reconcile();
        }
    }

    /// Open and close upstream subscriptions to match what the consumers
    /// need now. One caller at a time, from reading the demand to applying
    /// it: an older picture of it would close what a newer one opened.
    fn reconcile(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let mut demand = self.demand.lock();
        self.attach_holders();
        let live: Vec<(String, SubscriptionKey, SubscriptionSpec)> = {
            let now = Instant::now();
            let mut holders = self.holders.lock();
            holders.retain(|_, h| h.expires.is_none_or(|e| e > now));
            holders
                .values()
                .flat_map(|h| {
                    h.keys
                        .iter()
                        .map(|(key, spec)| (h.client_id.clone(), key.clone(), spec.clone()))
                })
                .collect()
        };
        // Only events a client may receive hold subscriptions open
        let mut permitted: HashMap<(String, String, String), bool> = HashMap::new();
        let mut current = HashSet::new();
        let mut desired = HashMap::new();
        for (client_id, key, spec) in live {
            let event = (client_id.clone(), key.server_id.clone(), key.event.clone());
            if *permitted
                .entry(event)
                .or_insert_with(|| self.receives(&client_id, &key.server_id, &key.event))
            {
                current.insert((client_id, key.clone()));
                desired.insert(key, spec);
            }
        }
        self.mark_ended_demand(&demand, &current);
        *demand = current;
        self.hub.sync(desired);
    }

    /// Nothing is received for a client while it has no demand, so a cursor
    /// from before that no longer covers everything.
    fn mark_ended_demand(
        &self,
        before: &HashSet<(String, SubscriptionKey)>,
        after: &HashSet<(String, SubscriptionKey)>,
    ) {
        for (client_id, key) in before.difference(after) {
            if let Some(scope) = self.gap_scope(key) {
                self.journal(client_id).lock().mark_gap(scope);
            }
        }
        for (client_id, key) in after.difference(before) {
            if key.scope == ConnectionScope::Shared {
                continue;
            }
            if let Some(scope) = self.gap_scope(key) {
                self.journal(client_id)
                    .lock()
                    .inherit_gap(scope, |s| self.gateway.get_session(s).is_some());
            }
        }
    }

    fn gap_scope(&self, key: &SubscriptionKey) -> Option<GapScope> {
        let config = self.gateway.server_manager.get_config(&key.server_id)?;
        Some(GapScope {
            name: format!(
                "{}__{}",
                crate::gateway::types::slugify(&config.name),
                key.event
            ),
            args_key: key.args_key.clone(),
            session: match &key.scope {
                ConnectionScope::Session(session_key) => Some(session_key.clone()),
                ConnectionScope::Shared => None,
            },
        })
    }

    /// An upstream subscription may have missed events.
    fn upstream_gap(&self, key: &SubscriptionKey) {
        let Some(scope) = self.gap_scope(key) else {
            return;
        };
        for client_id in self.consumers(key) {
            self.journal(&client_id).lock().mark_gap(scope.clone());
        }
    }

    /// Clients consuming an upstream subscription. A lease counts until
    /// [`Self::reconcile`] ends it.
    fn consumers(&self, key: &SubscriptionKey) -> Vec<String> {
        let holders = self.holders.lock();
        let mut clients: Vec<String> = holders
            .values()
            .filter(|h| h.keys.contains_key(key))
            .map(|h| h.client_id.clone())
            .collect();
        clients.sort();
        clients.dedup();
        clients
    }

    /// The one downstream session an occurrence reaches for this client, if
    /// exactly one is known: the session whose own upstream connection
    /// produced it, or the only session reading the subscription. `None`
    /// when several sessions read it, or a webhook or `/events/watch` (which
    /// no session reads) consumes it too. Monitor groups the record with that
    /// session's requests (see "Monitor grouping" in the plan).
    fn delivery_session(&self, client_id: &str, occurrence: &Occurrence) -> Option<String> {
        let mut sessions: HashSet<String> = HashSet::new();
        if let Some(origin) = &occurrence.origin_session {
            sessions.insert(origin.clone());
        }
        if occurrence.ingress == IngressMode::Test {
            // No upstream subscription: the opted-in sessions read it
            sessions.extend(self.test_sessions(client_id));
        } else if occurrence.ingress != IngressMode::Channel {
            let key = SubscriptionKey {
                scope: match &occurrence.origin_session {
                    Some(session_key) => ConnectionScope::Session(session_key.clone()),
                    None => ConnectionScope::Shared,
                },
                server_id: occurrence.server_id.clone(),
                event: occurrence.upstream_name.clone(),
                args_key: occurrence.args_key.clone(),
            };
            let now = Instant::now();
            for holder in self.holders.lock().values().filter(|h| {
                h.client_id == client_id
                    && h.expires.is_none_or(|e| e > now)
                    && h.keys.contains_key(&key)
            }) {
                // A consumer no session reads (webhook, `/events/watch`)
                sessions.insert(holder.session_key.clone()?);
            }
        }
        if sessions.len() == 1 {
            sessions.into_iter().next()
        } else {
            None
        }
    }

    fn egress_modes(&self, client_id: &str) -> Vec<String> {
        let now = Instant::now();
        let mut modes: Vec<String> = self
            .holders
            .lock()
            .values()
            .filter(|h| h.client_id == client_id && h.expires.is_none_or(|e| e > now))
            .map(|h| h.kind.egress().to_string())
            .collect();
        modes.sort();
        modes.dedup();
        modes
    }

    /// Every open upstream subscription (for the UI).
    pub fn active_subscriptions(&self) -> Vec<SubscriptionInfo> {
        self.hub.subscriptions()
    }

    /// What LocalRouter is doing with `server_id`'s push right now: which
    /// event types it listens to and how, what it received since start, and
    /// how many clients consume them.
    pub fn server_push_status(&self, server_id: &str) -> ServerPushStatus {
        let mut types: std::collections::BTreeMap<String, EventIngressStatus> =
            std::collections::BTreeMap::new();
        let blank = |event: &str| EventIngressStatus {
            event: event.to_string(),
            ingress_mode: None,
            state: "idle".to_string(),
            last_error: None,
            subscriptions: 0,
            events_received: 0,
            last_event_at: None,
        };
        let subscriptions: Vec<SubscriptionInfo> = self
            .hub
            .subscriptions()
            .into_iter()
            .filter(|s| s.server_id == server_id)
            .collect();
        let shared_connected = subscriptions
            .iter()
            .any(|s| s.scope == ConnectionScope::Shared && s.status.connected);
        for sub in &subscriptions {
            let entry = types
                .entry(sub.event.clone())
                .or_insert_with(|| blank(&sub.event));
            entry.subscriptions += 1;
            let rank = |state: &str| match state {
                "listening" => 3,
                "connecting" => 2,
                "reconnecting" => 1,
                _ => 0,
            };
            let state = if sub.status.connected {
                "listening"
            } else if sub.status.last_error.is_some() {
                "reconnecting"
            } else {
                "connecting"
            };
            if rank(state) > rank(&entry.state) {
                entry.state = state.to_string();
                entry.ingress_mode = sub.status.ingress_mode.clone();
            }
            if entry.state != "listening" && sub.status.last_error.is_some() {
                entry.last_error = sub.status.last_error.clone();
            }
        }
        for entry in types.values_mut() {
            if entry.state == "listening" {
                entry.last_error = None;
            }
        }

        // Claude Code channel messages arrive on any live session's own
        // connection to the server (and on the relay-owned one) once push
        // can reach that session's client.
        let offers_channels = self
            .gateway
            .server_manager
            .get_config(server_id)
            .and_then(|c| c.capability_snapshot)
            .is_some_and(|s| s.push.channels);
        let channel_sessions: Vec<(String, String)> = if offers_channels {
            let candidates: Vec<(String, String)> = self
                .sessions
                .iter()
                .filter(|s| s.ctx.running_servers.iter().any(|id| id == server_id))
                .map(|s| (s.key().clone(), s.ctx.client_id.clone()))
                .collect();
            candidates
                .into_iter()
                .filter(|(_, client_id)| self.push_possible_for(client_id))
                .collect()
        } else {
            Vec::new()
        };
        if offers_channels && (!channel_sessions.is_empty() || shared_connected) {
            let entry = types
                .entry(CHANNEL_EVENT_NAME.to_string())
                .or_insert_with(|| blank(CHANNEL_EVENT_NAME));
            entry.state = "listening".to_string();
            entry.ingress_mode = Some("channel".to_string());
        }

        let mut events_received = 0;
        let mut last_event_at: Option<chrono::DateTime<chrono::Utc>> = None;
        for ((server, event), count) in self.received.lock().iter() {
            if server != server_id {
                continue;
            }
            let entry = types.entry(event.clone()).or_insert_with(|| blank(event));
            entry.events_received = count.count;
            entry.last_event_at = count.last;
            events_received += count.count;
            last_event_at = last_event_at.max(count.last);
        }

        let now = Instant::now();
        let mut clients: HashSet<String> = HashSet::new();
        let mut sessions: HashSet<String> = HashSet::new();
        let consumers: Vec<(String, Option<String>)> = self
            .holders
            .lock()
            .values()
            .filter(|h| {
                h.expires.is_none_or(|e| e > now) && h.keys.keys().any(|k| k.server_id == server_id)
            })
            .map(|h| (h.client_id.clone(), h.session_key.clone()))
            .collect();
        for (client_id, session_key) in consumers {
            // Demand of a client push cannot reach opens nothing upstream
            if self.push_possible_for(&client_id) {
                clients.insert(client_id);
                sessions.extend(session_key);
            }
        }
        for (session_key, client_id) in channel_sessions {
            clients.insert(client_id);
            sessions.insert(session_key);
        }

        let event_types: Vec<EventIngressStatus> = types.into_values().collect();
        ServerPushStatus {
            server_id: server_id.to_string(),
            listening: event_types.iter().any(|t| t.state == "listening"),
            event_types,
            events_received,
            last_event_at,
            consuming_clients: clients.len(),
            consuming_sessions: sessions.len(),
        }
    }

    /// Drop everything the relay keeps for a downstream session: its
    /// record (claimed names, channel, list signature), open streams,
    /// consumers it reads for, and pending permission prompts. Upstream
    /// subscriptions nobody else needs are released by the next reconcile.
    fn forget_session(&self, session_key: &str) {
        if let Some((_, session)) = self.sessions.remove(session_key) {
            if let Some(cancel) = session.channel {
                cancel.cancel();
            }
        }
        let channel = format!("channel:{session_key}");
        self.holders.lock().retain(|id, holder| {
            *id != channel && holder.session_key.as_deref() != Some(session_key)
        });
        let prefix = format!("{session_key}\u{1f}");
        self.streams.retain(|key, cancel| {
            let ours = key.starts_with(&prefix);
            if ours {
                cancel.cancel();
            }
            !ours
        });
        self.permissions
            .lock()
            .sweep(Duration::MAX, |key| key != session_key);
    }

    fn sweep(&self) {
        let gone: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| self.gateway.get_session(s.key()).is_none())
            .map(|s| s.key().clone())
            .collect();
        for session_key in gone {
            self.forget_session(&session_key);
        }
        let utc_now = chrono::Utc::now();
        let expired: Vec<String> = self
            .webhooks
            .iter()
            .filter(|w| *w.expires_at.lock() <= utc_now)
            .map(|w| w.key().clone())
            .collect();
        for id in expired {
            self.end_webhook(&id);
        }
        let permission_ttl = self.limits.read().permission_request_ttl();
        self.permissions
            .lock()
            .sweep(permission_ttl, |session_key| {
                self.gateway.get_session(session_key).is_some()
            });
        self.prune_journals();
        self.check_list_changed();
        self.reconcile();
    }

    fn signature(&self, ctx: &PushRelaySessionContext) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for entry in self.session_catalogue(ctx) {
            entry.qualified_name.hash(&mut hasher);
            entry.permission.hash(&mut hasher);
        }
        let view = self.tools_view_for_ctx(ctx);
        (view.list, view.poll, view.wait).hash(&mut hasher);
        hasher.finish()
    }

    /// Tell sessions whose event catalogue or fallback tools changed.
    fn check_list_changed(&self) {
        let contexts: Vec<(String, PushRelaySessionContext, Option<u64>)> = self
            .sessions
            .iter()
            .map(|s| (s.key().clone(), s.ctx.clone(), s.signature))
            .collect();
        for (session_key, ctx, old) in contexts {
            let new = self.signature(&ctx);
            if let Some(mut session) = self.sessions.get_mut(&session_key) {
                session.signature = Some(new);
            }
            if old.is_some_and(|old| old != new) {
                self.gateway.invalidate_tools_cache(&ctx.client_id);
                for method in [
                    EVENTS_LIST_CHANGED_NOTIFICATION,
                    "notifications/tools/list_changed",
                ] {
                    self.gateway.send_session_notification(
                        &session_key,
                        JsonRpcNotification {
                            jsonrpc: "2.0".to_string(),
                            method: method.to_string(),
                            params: None,
                        },
                    );
                }
            }
        }
    }

    // ---------------------------------------------------------------
    // Ingress → permissions → Ask → journal
    // ---------------------------------------------------------------

    fn journal(&self, client_id: &str) -> Arc<Mutex<ClientJournal>> {
        self.journals
            .entry(client_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(ClientJournal::new())))
            .clone()
    }

    fn occurrence(
        &self,
        server_id: &str,
        upstream_name: &str,
        event: &Value,
        mode: IngressMode,
        args_key: String,
        origin_session: Option<String>,
        direct: Option<DirectDelivery>,
    ) -> Option<Arc<Occurrence>> {
        let config = self.gateway.server_manager.get_config(server_id)?;
        let slug = crate::gateway::types::slugify(&config.name);
        let upstream_id = event
            .get("eventId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let timestamp = event
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&chrono::Utc))
            .unwrap_or_else(chrono::Utc::now);
        Some(Arc::new(Occurrence {
            event_id: format!("{slug}__{upstream_id}"),
            name: format!("{slug}__{upstream_name}"),
            server_id: server_id.to_string(),
            server_slug: slug,
            upstream_name: upstream_name.to_string(),
            timestamp,
            data: event.get("data").cloned().unwrap_or(Value::Null),
            upstream_cursor: event
                .get("cursor")
                .and_then(Value::as_str)
                .map(str::to_string),
            ingress: mode,
            args_key,
            origin_session,
            direct,
        }))
    }

    /// Count one event received from an upstream (once per upstream
    /// delivery, however many clients it is admitted to).
    fn record_received(&self, server_id: &str, upstream_name: &str) {
        let mut received = self.received.lock();
        let entry = received
            .entry((server_id.to_string(), upstream_name.to_string()))
            .or_default();
        entry.count += 1;
        entry.last = Some(chrono::Utc::now());
    }

    fn ingest(&self, key: &SubscriptionKey, event: Value, mode: IngressMode) {
        self.record_received(&key.server_id, &key.event);
        let Some(occurrence) = self.occurrence(
            &key.server_id,
            &key.event,
            &event,
            mode,
            key.args_key.clone(),
            match &key.scope {
                ConnectionScope::Session(session_key) => Some(session_key.clone()),
                ConnectionScope::Shared => None,
            },
            None,
        ) else {
            return;
        };
        for client_id in self.consumers(key) {
            self.admit(&client_id, occurrence.clone());
        }
    }

    fn channel_occurrence(
        &self,
        server_id: &str,
        notification: &JsonRpcNotification,
        origin_session: Option<String>,
    ) -> Option<Arc<Occurrence>> {
        let params = notification.params.clone().unwrap_or(Value::Null);
        let data = json!({
            "content": params.get("content").cloned().unwrap_or_else(|| json!("")),
            "meta": params.get("meta").cloned().unwrap_or_else(|| json!({})),
        });
        self.occurrence(
            server_id,
            CHANNEL_EVENT_NAME,
            &json!({ "data": data }),
            IngressMode::Channel,
            String::new(),
            origin_session,
            None,
        )
    }

    /// The occurrence of one `notifications/resources/updated`. Its data is
    /// the URI as the gateway lists the resource (the gateway keeps backend
    /// URIs and namespaces resource names) and, when known, that namespaced
    /// name.
    fn resource_occurrence(
        &self,
        server_id: &str,
        uri: &str,
        resource_name: Option<&str>,
        origin_session: Option<String>,
        direct: Option<DirectDelivery>,
    ) -> Option<Arc<Occurrence>> {
        let mut data = json!({ "uri": uri });
        if let Some(name) = resource_name {
            data["resource"] = json!(name);
        }
        self.occurrence(
            server_id,
            RESOURCE_EVENT_NAME,
            &json!({ "data": data }),
            IngressMode::Resource,
            canonical_json(&Value::Object(resource_arguments(uri))),
            origin_session,
            direct,
        )
    }

    /// Whether `server_id` currently has the `resource.updated` event type.
    fn has_resource_event(&self, server_id: &str) -> bool {
        self.resource_ingress()
            && self
                .gateway
                .server_manager
                .get_config(server_id)
                .is_some_and(|config| {
                    config
                        .current_capability_snapshot()
                        .is_some_and(offers_resource_updates)
                })
    }

    /// A resource update on a session's own connection. It is admitted to
    /// that session's client when the client subscribed to the resource
    /// itself (it then also gets the native notification once released) or
    /// a consumer of the client holds the relay's subscription for the URI.
    /// Returns `false` to leave the notification to the gateway's raw
    /// forwarding (U5 off, or a server without the event type).
    fn ingest_session_resource(&self, n: &UpstreamPushNotification) -> bool {
        let params = n.notification.params.clone().unwrap_or(Value::Null);
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return false;
        };
        if !self.has_resource_event(&n.server_id) {
            return false;
        }
        self.record_received(&n.server_id, RESOURCE_EVENT_NAME);
        let context = n.resource.clone().unwrap_or(super::ResourceUpdateContext {
            client_subscribed: true,
            resource_name: None,
        });
        let key = SubscriptionKey {
            scope: ConnectionScope::Session(n.session_key.clone()),
            server_id: n.server_id.clone(),
            event: RESOURCE_EVENT_NAME.to_string(),
            args_key: canonical_json(&Value::Object(resource_arguments(uri))),
        };
        let consumed = self.hub.record_event(&key) && self.consumers(&key).contains(&n.client_id);
        if !context.client_subscribed && !consumed {
            // The relay's subscription just closed: nobody reads this one
            return true;
        }
        // The same change also arrives on the relay-owned connection when a
        // consumer of this client holds the relay's subscription there (an
        // HTTP upstream): that copy is the one the journal keeps.
        let shared = SubscriptionKey {
            scope: ConnectionScope::Shared,
            ..key.clone()
        };
        let journaled_elsewhere = self.consumers(&shared).contains(&n.client_id);
        let direct = context
            .client_subscribed
            .then(|| DirectDelivery::ResourceUpdated {
                session_key: n.session_key.clone(),
                server_id: n.server_id.clone(),
                params: params.clone(),
                journal: !journaled_elsewhere,
            });
        if let Some(occurrence) = self.resource_occurrence(
            &n.server_id,
            uri,
            context.resource_name.as_deref(),
            Some(n.session_key.clone()),
            direct,
        ) {
            self.admit(&n.client_id, occurrence);
        }
        true
    }

    /// A resource update on a relay-owned connection: the consumers of the
    /// relay's subscription for that URI receive it.
    fn ingest_shared_resource(&self, server_id: &str, notification: &JsonRpcNotification) {
        let Some(uri) = notification
            .params
            .as_ref()
            .and_then(|p| p.get("uri"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let key = SubscriptionKey {
            scope: ConnectionScope::Shared,
            server_id: server_id.to_string(),
            event: RESOURCE_EVENT_NAME.to_string(),
            args_key: canonical_json(&Value::Object(resource_arguments(uri))),
        };
        if !self.hub.record_event(&key) {
            return;
        }
        self.record_received(server_id, RESOURCE_EVENT_NAME);
        let Some(occurrence) = self.resource_occurrence(server_id, uri, None, None, None) else {
            return;
        };
        for client_id in self.consumers(&key) {
            self.admit(&client_id, occurrence.clone());
        }
    }

    /// A push notification on a relay-owned connection that belongs to no
    /// stream: a channel message or a resource update.
    fn ingest_shared_notification(&self, server_id: &str, notification: JsonRpcNotification) {
        if notification.method == RESOURCE_UPDATED_NOTIFICATION {
            self.ingest_shared_resource(server_id, &notification);
            return;
        }
        if notification.method != CLAUDE_CHANNEL_NOTIFICATION {
            return;
        }
        self.record_received(server_id, CHANNEL_EVENT_NAME);
        let Some(occurrence) = self.channel_occurrence(server_id, &notification, None) else {
            return;
        };
        let clients: HashSet<String> = self
            .holders
            .lock()
            .values()
            .filter(|h| h.keys.keys().any(|k| k.server_id == server_id))
            .map(|h| h.client_id.clone())
            .collect();
        for client_id in clients {
            self.admit(&client_id, occurrence.clone());
        }
    }

    /// Route one occurrence to one client: drop, hold for Ask, or deliver.
    pub fn admit(&self, client_id: &str, occurrence: Arc<Occurrence>) {
        let Some(client) = self.client(client_id) else {
            return;
        };
        let max_bytes = self.limits.read().max_event_bytes;
        if Occurrence::data_bytes(&occurrence.data) as u64 > max_bytes {
            self.monitor(
                &client,
                &occurrence,
                "too_large",
                None,
                lr_monitor::EventStatus::Error,
                None,
                Some(format!("Event data exceeds {max_bytes} bytes")),
            );
            return;
        }
        match self.permission(&client, &occurrence.server_id, &occurrence.upstream_name) {
            PushPermission::Off => {
                self.monitor(
                    &client,
                    &occurrence,
                    "off",
                    None,
                    lr_monitor::EventStatus::Complete,
                    None,
                    None,
                );
            }
            PushPermission::Allow => {
                let data = occurrence.data.clone();
                self.release(&client.id, occurrence.clone(), data.clone());
                self.monitor(
                    &client,
                    &occurrence,
                    "allowed",
                    Some(&data),
                    lr_monitor::EventStatus::Complete,
                    None,
                    None,
                );
            }
            PushPermission::Ask => self.hold(&client, occurrence),
        }
    }

    /// Release an occurrence to a client once it is allowed (or approved):
    /// make its direct delivery, if it has one, and append it to the journal
    /// every delivery mode reads. A permission verdict is delivered directly
    /// and never journaled.
    fn release(&self, client_id: &str, occurrence: Arc<Occurrence>, data: Value) {
        match &occurrence.direct {
            Some(DirectDelivery::PermissionVerdict {
                session_key,
                request_id,
            }) => {
                // An edit may change the answer, never the prompt it answers
                let behavior = [&data, &occurrence.data]
                    .into_iter()
                    .find_map(|d| d.get("behavior")?.as_str().and_then(Behavior::parse));
                if let Some(behavior) = behavior {
                    self.gateway.send_session_notification(
                        session_key,
                        notification(
                            CLAUDE_CHANNEL_PERMISSION_NOTIFICATION,
                            Verdict::params(request_id, behavior),
                        ),
                    );
                }
                return;
            }
            Some(DirectDelivery::ResourceUpdated {
                session_key,
                server_id,
                params,
                journal,
            }) => {
                let mut params = params.clone();
                if let (Some(uri), Some(obj)) = (
                    data.get("uri").filter(|u| u.is_string()),
                    params.as_object_mut(),
                ) {
                    obj.insert("uri".to_string(), uri.clone());
                }
                self.gateway.forward_upstream_notification(
                    session_key,
                    server_id,
                    notification(RESOURCE_UPDATED_NOTIFICATION, params),
                );
                if !journal {
                    return;
                }
            }
            None => {}
        }
        self.append(client_id, occurrence, data);
    }

    fn append(&self, client_id: &str, occurrence: Arc<Occurrence>, data: Value) {
        let limits = JournalLimits::from_limits(&self.limits.read());
        self.journal(client_id)
            .lock()
            .append(occurrence, data, &limits);
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor(
        &self,
        client: &lr_config::Client,
        occurrence: &Occurrence,
        decision: &str,
        delivered: Option<&Value>,
        status: lr_monitor::EventStatus,
        held_ms: Option<u64>,
        error: Option<String>,
    ) -> String {
        let keep_payload = !client.security.privacy.redact_payloads();
        let monitor_session = self
            .delivery_session(&client.id, occurrence)
            .and_then(|session_key| self.gateway.monitor_session_id(&session_key));
        self.gateway.emit_monitor_event(
            lr_monitor::MonitorEventType::McpPushEvent,
            Some(client.id.clone()),
            Some(client.name.clone()),
            monitor_session,
            lr_monitor::MonitorEventData::McpPushEvent {
                server_id: occurrence.server_id.clone(),
                server_name: Some(occurrence.server_slug.clone()),
                event_name: occurrence.name.clone(),
                event_id: occurrence.event_id.clone(),
                ingress_mode: occurrence.ingress.as_str().to_string(),
                egress_modes: self.egress_for(&client.id, occurrence),
                decision: decision.to_string(),
                original_payload: keep_payload.then(|| occurrence.data.clone()),
                delivered_payload: delivered.filter(|_| keep_payload).cloned(),
                held_ms,
                error,
            },
            status,
            held_ms,
        )
    }

    /// The ways an occurrence reaches a client: its consumers' delivery
    /// modes, plus (or, for a verdict, only) its direct delivery.
    fn egress_for(&self, client_id: &str, occurrence: &Occurrence) -> Vec<String> {
        match &occurrence.direct {
            Some(DirectDelivery::PermissionVerdict { .. }) => vec!["channel".to_string()],
            Some(DirectDelivery::ResourceUpdated { .. }) => {
                let mut modes = self.egress_modes(client_id);
                modes.push("resource".to_string());
                modes.sort();
                modes
            }
            None => self.egress_modes(client_id),
        }
    }

    fn update_monitor(
        &self,
        monitor_id: &str,
        decision: &str,
        delivered: Option<Value>,
        status: lr_monitor::EventStatus,
        held_ms: u64,
        egress: Vec<String>,
    ) {
        if monitor_id.is_empty() {
            return;
        }
        let decision = decision.to_string();
        self.gateway.update_monitor_event(
            monitor_id,
            Box::new(move |event| {
                if let lr_monitor::MonitorEventData::McpPushEvent {
                    decision: d,
                    delivered_payload,
                    held_ms: h,
                    egress_modes,
                    original_payload,
                    ..
                } = &mut event.data
                {
                    *d = decision;
                    if original_payload.is_some() {
                        *delivered_payload = delivered;
                    }
                    *h = Some(held_ms);
                    *egress_modes = egress;
                }
                event.status = status;
                event.duration_ms = Some(held_ms);
            }),
        );
    }

    fn hold(&self, client: &lr_config::Client, occurrence: Arc<Occurrence>) {
        let cap = self.limits.read().ask_hold_cap;
        if self.ask.lock().queues.count_for_client(&client.id) >= cap {
            self.monitor(
                client,
                &occurrence,
                "hold_cap",
                None,
                lr_monitor::EventStatus::Error,
                None,
                Some(format!("{cap} events already await a decision")),
            );
            return;
        }
        let monitor_id = self.monitor(
            client,
            &occurrence,
            "pending",
            None,
            lr_monitor::EventStatus::Pending,
            None,
            None,
        );
        let held = HeldEvent {
            hold_id: uuid::Uuid::new_v4().to_string(),
            client_id: client.id.clone(),
            client_name: client.name.clone(),
            occurrence: occurrence.clone(),
            held_at: Instant::now(),
            held_at_utc: chrono::Utc::now(),
            monitor_id: monitor_id.clone(),
            decision: None,
        };
        let queue = (client.id.clone(), occurrence.name.clone());
        let start_worker = {
            let mut ask = self.ask.lock();
            if ask.queues.push(held, cap).is_err() {
                drop(ask);
                self.update_monitor(
                    &monitor_id,
                    "hold_cap",
                    None,
                    lr_monitor::EventStatus::Error,
                    0,
                    Vec::new(),
                );
                return;
            }
            ask.workers.insert(queue.clone())
        };
        self.held_changed();
        if start_worker {
            let relay = self.this();
            tokio::spawn(async move { relay.ask_worker(queue.0, queue.1).await });
        }
    }

    fn approval_details(&self, held: &HeldEvent) -> PushEventApprovalDetails {
        let (pending_for_client, pending_of_type) = {
            let ask = self.ask.lock();
            (
                ask.queues.count_for_client(&held.client_id),
                ask.queues
                    .count_for_type(&held.client_id, &held.occurrence.name),
            )
        };
        let entry = super::journal::JournalEntry::preview(held.occurrence.clone());
        PushEventApprovalDetails {
            kind: PushApprovalKind::Event,
            hold_id: held.hold_id.clone(),
            server_id: held.occurrence.server_id.clone(),
            server_name: held.occurrence.server_slug.clone(),
            event_name: held.occurrence.upstream_name.clone(),
            qualified_name: held.occurrence.name.clone(),
            event_id: held.occurrence.event_id.clone(),
            ingress_mode: held.occurrence.ingress.as_str().to_string(),
            data: held.occurrence.data.clone(),
            rendered_content: match &held.occurrence.direct {
                Some(DirectDelivery::PermissionVerdict { .. }) => {
                    render::permission_verdict_content(
                        &held.occurrence.server_slug,
                        &held.occurrence.data,
                    )
                }
                _ => render::channel_content(&entry, self.limits.read().channel_max_content_bytes),
            },
            webhook_url: None,
            pending_for_client,
            pending_of_type,
        }
    }

    async fn ask_worker(self: Arc<Self>, client_id: String, name: String) {
        let queue = (client_id.clone(), name.clone());
        let waker = self
            .ask_wakers
            .entry(queue.clone())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone();
        loop {
            let head = {
                let mut ask = self.ask.lock();
                match ask.queues.front(&client_id, &name) {
                    Some(head) => head,
                    None => {
                        ask.workers.remove(&queue);
                        self.ask_wakers.remove(&queue);
                        break;
                    }
                }
            };
            // A held event waits for its decision for as long as it takes
            let decision = match head.decision.clone() {
                Some(decision) => decision,
                None => {
                    let details = self.approval_details(&head);
                    let approval = self.gateway.firewall_manager.request_push_event_approval(
                        head.client_id.clone(),
                        head.client_name.clone(),
                        details,
                    );
                    tokio::select! {
                        response = approval => match response {
                            Ok(response) => PushDecision {
                                action: PushDecisionAction::from(&response.action),
                                edited_data: response.edited_arguments,
                            },
                            Err(_) => PushDecision::new(PushDecisionAction::Deny),
                        },
                        _ = waker.notified() => continue,
                    }
                }
            };
            let popped = self.ask.lock().queues.pop(&client_id, &name, &head.hold_id);
            if let Some(held) = popped {
                self.held_changed();
                self.resolve(held, decision).await;
            }
        }
    }

    /// Apply a decision to a held event.
    async fn resolve(&self, held: HeldEvent, decision: PushDecision) {
        let held_ms = held.held_at.elapsed().as_millis() as u64;
        let occurrence = held.occurrence.clone();
        if let Some(permission) = decision.action.permission() {
            let (server_id, event_name) = (&occurrence.server_id, &occurrence.upstream_name);
            let key = (
                held.client_id.clone(),
                server_id.clone(),
                event_name.clone(),
            );
            let intercept = self
                .gateway
                .firewall_manager
                .matching_intercept(&held.client_id, InterceptCategory::PushEvent);
            if let Some(client) = self.client(&held.client_id) {
                let configured =
                    configured_permission(&client, &self.config.read(), server_id, event_name);
                self.overrides.insert(
                    key.clone(),
                    SessionOverride {
                        permission,
                        configured,
                        intercept,
                    },
                );
            }
            if decision.action.is_permanent() {
                self.persist(
                    &held.client_id,
                    PushConfigChange::EventPermission {
                        server_id: server_id.clone(),
                        event_name: event_name.clone(),
                        permission,
                    },
                )
                .await;
                // Once it is configured the setting decides, as for any
                // other, except that it also answers the intercept rule it
                // was made under. It stands for this run if it could not be
                // saved.
                let configured = self.client(&held.client_id).map(|client| {
                    configured_permission(&client, &self.config.read(), server_id, event_name)
                });
                if configured.is_some_and(|(_, saved)| saved == permission) {
                    match (intercept, configured) {
                        (Some(_), Some(configured)) => {
                            self.overrides.insert(
                                key,
                                SessionOverride {
                                    permission,
                                    configured,
                                    intercept,
                                },
                            );
                        }
                        _ => {
                            self.overrides.remove(&key);
                        }
                    }
                }
            }
            // The rest of the queue follows the type-wide decision
            let follow = PushDecision::new(if decision.action.allows() {
                PushDecisionAction::Allow
            } else {
                PushDecisionAction::Deny
            });
            self.ask
                .lock()
                .queues
                .decide_all(&held.client_id, &occurrence.name, &follow);
            // A denied type is Off now: its consumers end like for a setting
            self.refresh();
        }
        if decision.action.allows() {
            let data = decision
                .edited_data
                .clone()
                .unwrap_or_else(|| occurrence.data.clone());
            let label = if data != occurrence.data {
                "asked_edited"
            } else {
                "asked_allowed"
            };
            self.release(&held.client_id, occurrence.clone(), data.clone());
            self.update_monitor(
                &held.monitor_id,
                label,
                Some(data),
                lr_monitor::EventStatus::Complete,
                held_ms,
                self.egress_for(&held.client_id, &occurrence),
            );
        } else {
            self.update_monitor(
                &held.monitor_id,
                "denied",
                None,
                lr_monitor::EventStatus::Complete,
                held_ms,
                self.egress_for(&held.client_id, &occurrence),
            );
        }
    }

    async fn persist(&self, client_id: &str, change: PushConfigChange) {
        let persister = self.persister.read().clone();
        if let Some(persister) = persister {
            if let Err(e) = persister(client_id.to_string(), change).await {
                tracing::warn!("Push Relay could not save a decision: {}", e);
            }
        }
    }

    /// Held events awaiting a decision (all clients, or one).
    pub fn pending_events(&self, client_id: Option<&str>) -> Vec<HeldPushEventInfo> {
        let held = self.ask.lock().queues.list();
        let mut out: Vec<HeldPushEventInfo> = held
            .into_iter()
            .filter(|(_, e)| client_id.is_none_or(|id| id == e.client_id))
            .map(|(position, e)| HeldPushEventInfo {
                firewall_request_id: self
                    .gateway
                    .firewall_manager
                    .push_request_for_hold(&e.hold_id),
                hold_id: e.hold_id.clone(),
                client_id: e.client_id.clone(),
                client_name: e.client_name.clone(),
                server_id: e.occurrence.server_id.clone(),
                server_name: e.occurrence.server_slug.clone(),
                event_name: e.occurrence.upstream_name.clone(),
                qualified_name: e.occurrence.name.clone(),
                event_id: e.occurrence.event_id.clone(),
                ingress_mode: e.occurrence.ingress.as_str().to_string(),
                data: e.occurrence.data.clone(),
                held_at: e.held_at_utc,
                held_secs: e.held_at.elapsed().as_secs(),
                position,
                decided: e.decision.is_some(),
            })
            .collect();
        out.sort_by_key(|e| e.held_at);
        out
    }

    /// Decide one held event (or a webhook URL approval, `webhook:<id>`).
    pub fn decide(&self, hold_id: &str, decision: PushDecision) -> Result<(), String> {
        let firewall = &self.gateway.firewall_manager;
        if let Some(request_id) = firewall.push_request_for_hold(hold_id) {
            return firewall
                .submit_response(
                    &request_id,
                    decision.action.firewall_action(),
                    decision.edited_data,
                )
                .map_err(|e| e.to_string());
        }
        let (queue, is_head) = {
            let mut ask = self.ask.lock();
            let Some(queue) = ask.queues.decide(hold_id, decision) else {
                return Err(format!("No held event {hold_id}"));
            };
            let is_head = ask
                .queues
                .front(&queue.0, &queue.1)
                .is_some_and(|head| head.hold_id == hold_id);
            (queue, is_head)
        };
        self.held_changed();
        // Only the head is being asked about; later events wait their turn
        if is_head {
            if let Some(waker) = self.ask_wakers.get(&queue) {
                waker.notify_one();
            }
        }
        Ok(())
    }

    /// Decide every held event of one type for one client ("allow all
    /// pending of this type"). Returns how many were decided.
    pub fn decide_all(
        &self,
        client_id: &str,
        qualified_name: &str,
        decision: PushDecision,
    ) -> usize {
        let ids: Vec<String> = self
            .ask
            .lock()
            .queues
            .list()
            .into_iter()
            .filter(|(_, e)| e.client_id == client_id && e.occurrence.name == qualified_name)
            .map(|(_, e)| e.hold_id)
            .collect();
        ids.iter()
            .filter(|id| self.decide(id, decision.clone()).is_ok())
            .count()
    }

    /// Every server with remembered capabilities, with its ingress modes
    /// (webhook-only event types marked unsupported).
    pub fn upstream_sources(&self) -> Vec<UpstreamSourceInfo> {
        self.gateway
            .server_manager
            .list_configs()
            .into_iter()
            .filter_map(|config| {
                let snapshot = config.capability_snapshot.clone()?;
                let current = snapshot.is_current_for(&config);
                let (transport, connection) = match &config.transport_config {
                    lr_config::McpTransportConfig::Stdio { .. } => ("stdio", "per_session"),
                    lr_config::McpTransportConfig::WebSocket { .. } => ("websocket", "shared"),
                    _ => ("http", "shared"),
                };
                let mut event_types: Vec<UpstreamEventTypeInfo> = snapshot
                    .event_catalogue
                    .iter()
                    .filter_map(|entry| {
                        let name = entry.get("name")?.as_str()?.to_string();
                        let modes = super::delivery_modes(entry);
                        let ingress = if modes.contains(&EventDeliveryMode::Push) {
                            Some("push")
                        } else if modes.contains(&EventDeliveryMode::Poll) {
                            Some("poll")
                        } else {
                            None
                        };
                        Some(UpstreamEventTypeInfo {
                            name,
                            description: entry
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            modes: modes
                                .iter()
                                .map(|m| {
                                    match m {
                                        EventDeliveryMode::Push => "push",
                                        EventDeliveryMode::Poll => "poll",
                                        EventDeliveryMode::Webhook => "webhook",
                                    }
                                    .to_string()
                                })
                                .collect(),
                            ingress: ingress.map(str::to_string),
                            supported: ingress.is_some(),
                            unsupported_reason: ingress
                                .is_none()
                                .then(|| "webhook-only — not supported".to_string()),
                        })
                    })
                    .collect();
                if snapshot.push.channels {
                    event_types.push(UpstreamEventTypeInfo {
                        name: CHANNEL_EVENT_NAME.to_string(),
                        description: Some("Claude Code channel messages".to_string()),
                        modes: vec!["channel".to_string()],
                        ingress: Some("channel".to_string()),
                        supported: true,
                        unsupported_reason: None,
                    });
                }
                if offers_permission_relay(&snapshot) {
                    event_types.push(UpstreamEventTypeInfo {
                        name: PERMISSION_EVENT_NAME.to_string(),
                        description: Some(
                            "Answers to Claude Code permission prompts relayed to this server"
                                .to_string(),
                        ),
                        modes: vec!["channel".to_string()],
                        ingress: Some("channel".to_string()),
                        supported: true,
                        unsupported_reason: None,
                    });
                }
                if self.resource_ingress() && offers_resource_updates(&snapshot) {
                    event_types.push(UpstreamEventTypeInfo {
                        name: RESOURCE_EVENT_NAME.to_string(),
                        description: Some("Updates of subscribed resources".to_string()),
                        modes: vec!["resource".to_string()],
                        ingress: Some("resource".to_string()),
                        supported: true,
                        unsupported_reason: None,
                    });
                }
                Some(UpstreamSourceInfo {
                    server_id: config.id.clone(),
                    server_name: config.name.clone(),
                    enabled: config.enabled,
                    transport: transport.to_string(),
                    connection: connection.to_string(),
                    snapshot_current: current,
                    protocol_version: Some(snapshot.protocol_version.clone()),
                    observed_at: Some(snapshot.observed_at),
                    channels: snapshot.push.channels,
                    resource_subscribe: snapshot.push.resource_subscribe,
                    event_types,
                })
            })
            .collect()
    }

    /// A client's event types with their effective permissions, for the
    /// permission tree (Off types included).
    pub fn client_event_types(&self, client_id: &str) -> Vec<ClientEventTypeInfo> {
        let Some(client) = self.client(client_id) else {
            return Vec::new();
        };
        let visible = self.visible_servers(&client);
        let config = self.config();
        let mut out = Vec::new();
        let resource_ingress = self.resource_ingress();
        for source in self.push_sources(&visible) {
            let slug = crate::gateway::types::slugify(&source.server_name);
            let mut names: Vec<String> = source
                .snapshot
                .event_catalogue
                .iter()
                .filter(|e| {
                    super::delivery_modes(e)
                        .iter()
                        .any(|m| matches!(m, EventDeliveryMode::Push | EventDeliveryMode::Poll))
                })
                .filter_map(|e| e.get("name")?.as_str().map(str::to_string))
                .collect();
            if source.snapshot.push.channels {
                names.push(CHANNEL_EVENT_NAME.to_string());
            }
            if offers_permission_relay(&source.snapshot) {
                names.push(PERMISSION_EVENT_NAME.to_string());
            }
            if resource_ingress && offers_resource_updates(&source.snapshot) {
                names.push(RESOURCE_EVENT_NAME.to_string());
            }
            for name in names {
                out.push(ClientEventTypeInfo {
                    qualified_name: format!("{slug}__{name}"),
                    server_id: source.server_id.clone(),
                    permission: self.permission(&client, &source.server_id, &name),
                    session_override: self
                        .session_override(&client, &config, &source.server_id, &name)
                        .map(|o| o.permission),
                    event_name: name,
                    test_source: false,
                });
            }
        }
        // The test source is listed only where it matters for this client: a
        // permission configured for it, or a session that opted into it.
        let configured =
            client
                .push_permissions
                .events
                .contains_key(&lr_config::PushPermissions::event_key(
                    TEST_SOURCE_SERVER_ID,
                    TEST_EVENT_NAME,
                ));
        if !self.is_test_source(TEST_SOURCE_SERVER_ID) {
            return out;
        }
        if configured || !self.test_sessions(&client.id).is_empty() {
            out.push(ClientEventTypeInfo {
                qualified_name: format!("{TEST_SOURCE_SERVER_ID}__{TEST_EVENT_NAME}"),
                server_id: TEST_SOURCE_SERVER_ID.to_string(),
                event_name: TEST_EVENT_NAME.to_string(),
                permission: self.permission(&client, TEST_SOURCE_SERVER_ID, TEST_EVENT_NAME),
                session_override: self
                    .session_override(&client, &config, TEST_SOURCE_SERVER_ID, TEST_EVENT_NAME)
                    .map(|o| o.permission),
                test_source: true,
            });
        }
        out
    }

    /// Live sessions of a client that opted into the push test source.
    fn test_sessions(&self, client_id: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| {
                s.ctx.push_test_source
                    && s.ctx.client_id == client_id
                    && self.gateway.get_session(s.key()).is_some()
            })
            .map(|s| s.key().clone())
            .collect();
        out.sort();
        out
    }

    fn can_receive_admin_intercept(&self, client_id: &str) -> bool {
        self.client(client_id).is_some_and(|client| {
            self.permission(&client, ADMIN_SOURCE, ADMIN_INTERCEPT_EVENT) == PushPermission::Allow
        })
    }

    /// Publish metadata for a local intercept to its operator's relay journal.
    pub fn publish_intercept(&self, client_id: &str, data: Value) {
        if !self.can_receive_admin_intercept(client_id)
            || !self.sessions.iter().any(|session| {
                session.ctx.client_id == client_id
                    && crate::gateway::types::is_localrouter_session(session.key())
                    && self.gateway.get_session(session.key()).is_some()
            })
        {
            return;
        }
        let event = Arc::new(Occurrence {
            event_id: format!("{ADMIN_SOURCE}__{}", uuid::Uuid::new_v4()),
            name: format!("{ADMIN_SOURCE}__{ADMIN_INTERCEPT_EVENT}"),
            server_id: ADMIN_SOURCE.into(),
            server_slug: ADMIN_SOURCE.into(),
            upstream_name: ADMIN_INTERCEPT_EVENT.into(),
            timestamp: chrono::Utc::now(),
            data: data.clone(),
            upstream_cursor: None,
            ingress: IngressMode::Local,
            args_key: canonical_json(&Value::Object(Map::new())),
            origin_session: None,
            direct: None,
        });
        self.append(client_id, event, data);
    }

    /// Send one occurrence from the built-in test source through the real
    /// pipeline (permissions and Ask, Monitor, the journal and every delivery
    /// mode) to each client with a session that opted into push testing, or
    /// only to `client_id`. `data` is the event's data; without it the data
    /// is `{message, sent_at}`.
    pub fn send_test_event(
        &self,
        client_id: Option<&str>,
        message: Option<String>,
        data: Option<Value>,
    ) -> Result<TestEventSent, String> {
        if !self.is_test_source(TEST_SOURCE_SERVER_ID) {
            return Err(format!(
                "An MCP server uses the id \"{TEST_SOURCE_SERVER_ID}\"; the push test source is unavailable"
            ));
        }
        let mut client_ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| s.ctx.push_test_source && client_id.is_none_or(|c| c == s.ctx.client_id))
            .filter(|s| self.gateway.get_session(s.key()).is_some())
            .map(|s| s.ctx.client_id.clone())
            .collect();
        client_ids.sort();
        client_ids.dedup();
        if client_ids.is_empty() {
            return Err(
                "No session has opted into push testing. Connect Try it out → MCP against a client, \
                 or run the STDIO bridge with LOCALROUTER_PUSH_TEST=1."
                    .into(),
            );
        }
        let now = chrono::Utc::now();
        let data = data.unwrap_or_else(|| {
            json!({
                "message": message.unwrap_or_else(|| "Test event from LocalRouter".to_string()),
                "sent_at": now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            })
        });
        let occurrence = Arc::new(Occurrence {
            event_id: format!("{TEST_SOURCE_SERVER_ID}__test-{}", uuid::Uuid::new_v4()),
            name: format!("{TEST_SOURCE_SERVER_ID}__{TEST_EVENT_NAME}"),
            server_id: TEST_SOURCE_SERVER_ID.to_string(),
            server_slug: TEST_SOURCE_SERVER_ID.to_string(),
            upstream_name: TEST_EVENT_NAME.to_string(),
            timestamp: now,
            data,
            upstream_cursor: None,
            ingress: IngressMode::Test,
            args_key: canonical_json(&Value::Object(Map::new())),
            origin_session: None,
            direct: None,
        });
        for id in &client_ids {
            self.admit(id, occurrence.clone());
        }
        Ok(TestEventSent {
            event_id: occurrence.event_id.clone(),
            name: occurrence.name.clone(),
            client_ids,
        })
    }

    /// The Claude Code channel message (`content`, `meta`) a STDIO bridge
    /// session receives for an occurrence in SEP-3415 wire form
    /// (`eventId`, `name`, `timestamp`, `data`), rendered exactly as the
    /// channel pump renders it.
    pub fn preview_channel_message(&self, event: &Value) -> Result<(String, Value), String> {
        let name = event
            .get("name")
            .and_then(Value::as_str)
            .ok_or("name is required")?
            .to_string();
        let (slug, upstream_name) = name
            .split_once("__")
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .unwrap_or_else(|| (name.clone(), name.clone()));
        let event_id = event
            .get("eventId")
            .and_then(Value::as_str)
            .unwrap_or("preview")
            .to_string();
        let timestamp = event
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&chrono::Utc))
            .unwrap_or_else(chrono::Utc::now);
        let occurrence = Arc::new(Occurrence {
            event_id: event_id.clone(),
            name: name.clone(),
            server_id: String::new(),
            server_slug: slug.clone(),
            ingress: if upstream_name == CHANNEL_EVENT_NAME {
                IngressMode::Channel
            } else {
                IngressMode::Push
            },
            upstream_name,
            timestamp,
            data: event.get("data").cloned().unwrap_or(Value::Null),
            upstream_cursor: None,
            args_key: String::new(),
            origin_session: None,
            direct: None,
        });
        let entry = super::journal::JournalEntry::preview(occurrence);
        let max = self.limits.read().channel_max_content_bytes.max(64);
        Ok((
            render::channel_content(&entry, max),
            json!({"source": slug, "event": name, "event_id": event_id}),
        ))
    }

    // ---------------------------------------------------------------
    // Reading the journal
    // ---------------------------------------------------------------

    /// Resolve a presented cursor to a journal position. `None` starts at
    /// "now"; a foreign cursor resets to now with truncation.
    fn position(
        &self,
        client_id: &str,
        scope: &CursorScope,
        cursor: Option<&str>,
    ) -> Result<(u64, bool), CursorError> {
        let now = self.journal(client_id).lock().now();
        match cursor {
            None => Ok((now, false)),
            Some(cursor) => match self.cursor_key.decode(client_id, scope, cursor)? {
                CursorPosition::At(seq) if seq <= now => Ok((seq, false)),
                CursorPosition::At(_) | CursorPosition::Reset => Ok((now, true)),
            },
        }
    }

    fn read_scope(
        names: &[String],
        arguments: &Map<String, Value>,
        sessions: Option<ReaderSessions>,
    ) -> ReadScope {
        ReadScope {
            names: Some(names.iter().cloned().collect()),
            args_key: Some(canonical_json(&Value::Object(arguments.clone()))),
            sessions,
        }
    }

    /// What a reader of the sessions `own` leaves to the client's other
    /// sessions.
    fn reader_sessions(&self, client_id: &str, own: HashSet<String>) -> ReaderSessions {
        let others: HashSet<String> = self
            .sessions
            .iter()
            .filter(|s| {
                s.ctx.client_id == client_id
                    && !own.contains(s.key())
                    && self.gateway.get_session(s.key()).is_some()
            })
            .map(|s| s.key().clone())
            .collect();
        let per_session_servers = if others.is_empty() {
            HashSet::new()
        } else {
            self.gateway
                .server_manager
                .list_configs()
                .into_iter()
                .filter(|c| {
                    matches!(
                        c.transport_config,
                        lr_config::McpTransportConfig::Stdio { .. }
                    )
                })
                .map(|c| c.id)
                .collect()
        };
        ReaderSessions {
            own,
            others,
            per_session_servers,
        }
    }

    fn session_reader(&self, client_id: &str, session_key: &str) -> ReaderSessions {
        self.reader_sessions(client_id, HashSet::from([session_key.to_string()]))
    }

    async fn wait_for_entries(&self, client_id: &str, after: u64, timeout: Duration) {
        let mut changed = self.journal(client_id).lock().subscribe();
        if self.journal(client_id).lock().now() > after {
            return;
        }
        let _ = tokio::time::timeout(timeout, changed.changed()).await;
    }

    // ---------------------------------------------------------------
    // Downstream events/*
    // ---------------------------------------------------------------

    async fn handle_poll(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> JsonRpcResponse {
        let id = request.id.clone().unwrap_or(Value::Null);
        let params = match parse_event_params(request.params.as_ref()) {
            Ok(p) => p,
            Err(e) => return invalid_params(id, e),
        };
        let Some(entry) = self
            .session_catalogue(ctx)
            .into_iter()
            .find(|e| e.qualified_name == params.name)
        else {
            return not_found(id);
        };
        if let Err(e) = entry.check_arguments(&params.arguments) {
            return invalid_params(id, e);
        }
        self.claim(&ctx.session_key, &entry.qualified_name);
        self.hold_poll_demand(
            &ctx.client_id,
            Some(&ctx.session_key),
            HolderKind::Poll,
            std::slice::from_ref(&entry),
            &params.arguments,
        );
        let names = vec![entry.qualified_name.clone()];
        let scope = CursorScope::new(&names, &params.arguments);
        let (position, reset) =
            match self.position(&ctx.client_id, &scope, params.cursor.as_deref()) {
                Ok(p) => p,
                Err(e) => return invalid_params(id, e.message()),
            };
        let limits = self.limits.read().clone();
        let limit = params
            .max_events
            .map(|n| n as usize)
            .unwrap_or(limits.poll_default_events)
            .min(limits.poll_max_events.max(1));
        let reader = self.session_reader(&ctx.client_id, &ctx.session_key);
        let batch = if params.cursor.is_none() {
            None
        } else {
            Some(self.journal(&ctx.client_id).lock().read(
                position,
                &Self::read_scope(&names, &params.arguments, Some(reader)),
                limit,
            ))
        };
        let (events, next, truncated, has_more) = match batch {
            None => (Vec::new(), position, reset, false),
            Some(batch) => (
                batch.entries.iter().map(|e| e.wire()).collect(),
                batch.position,
                reset || batch.truncated,
                batch.has_more,
            ),
        };
        JsonRpcResponse::success(
            id,
            json!({
                "resultType": "complete",
                "events": events,
                "cursor": self.cursor_key.issue(&ctx.client_id, &scope, next),
                "truncated": truncated,
                "hasMore": has_more,
                "nextPollMs": DOWNSTREAM_NEXT_POLL_MS,
            }),
        )
    }

    fn hold_poll_demand(
        &self,
        client_id: &str,
        session_key: Option<&str>,
        kind: HolderKind,
        entries: &[CatalogueEntry],
        arguments: &Map<String, Value>,
    ) {
        let keys: HashMap<SubscriptionKey, SubscriptionSpec> = entries
            .iter()
            .filter_map(|e| self.subscription_for(session_key, e, arguments))
            .collect();
        self.lease_holder(
            Self::lease_id(kind, client_id, session_key, entries, arguments),
            Holder::new(client_id, session_key, kind, keys),
        );
    }

    fn lease_id(
        kind: HolderKind,
        client_id: &str,
        session_key: Option<&str>,
        entries: &[CatalogueEntry],
        arguments: &Map<String, Value>,
    ) -> String {
        let mut names: Vec<&str> = entries.iter().map(|e| e.qualified_name.as_str()).collect();
        names.sort_unstable();
        format!(
            "{}:{client_id}:{}:{}:{}",
            kind.egress(),
            session_key.unwrap_or_default(),
            names.join(","),
            canonical_json(&Value::Object(arguments.clone()))
        )
    }

    async fn send_stream_notification(
        &self,
        ctx: &PushRelaySessionContext,
        sink: &Option<mpsc::Sender<JsonRpcNotification>>,
        id: &Value,
        method: &str,
        params: Value,
    ) -> bool {
        let message = notification(method, tag_subscription(params, id));
        match sink {
            Some(sink) => sink.send(message).await.is_ok(),
            None => {
                self.gateway
                    .send_session_notification(&ctx.session_key, message);
                self.gateway.get_session(&ctx.session_key).is_some()
            }
        }
    }

    async fn handle_stream(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> JsonRpcResponse {
        let id = request.id.clone().unwrap_or(Value::Null);
        let params = match parse_event_params(request.params.as_ref()) {
            Ok(p) if p.max_events.is_some() => {
                return invalid_params(id, "maxEvents is only valid for events/poll")
            }
            Ok(p) => p,
            Err(e) => return invalid_params(id, e),
        };
        let Some(entry) = self
            .session_catalogue(ctx)
            .into_iter()
            .find(|e| e.qualified_name == params.name)
        else {
            return not_found(id);
        };
        if let Err(e) = entry.check_arguments(&params.arguments) {
            return invalid_params(id, e);
        }
        let max_streams = self.limits.read().max_streams_per_session;
        {
            let Some(mut session) = self.sessions.get_mut(&ctx.session_key) else {
                return not_found(id);
            };
            if session.streams >= max_streams {
                return error_response(
                    id,
                    ERROR_RESOURCE_EXHAUSTED,
                    "ResourceExhausted",
                    Some(json!({"limit": "subscriptions", "max": max_streams})),
                );
            }
            session.streams += 1;
            session.claimed.insert(entry.qualified_name.clone());
        }
        // Released when this future ends, including when the transport
        // aborts it because the client went away
        let _slot = StreamSlotGuard {
            relay: self.this(),
            session_key: ctx.session_key.clone(),
        };
        let names = vec![entry.qualified_name.clone()];
        let scope = CursorScope::new(&names, &params.arguments);
        match self.position(&ctx.client_id, &scope, params.cursor.as_deref()) {
            Err(e) => invalid_params(id.clone(), e.message()),
            Ok((position, reset)) => {
                self.run_stream(
                    ctx,
                    &id,
                    &entry,
                    &params.arguments,
                    &scope,
                    (position, reset),
                    params.heartbeat_ms,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_stream(
        &self,
        ctx: &PushRelaySessionContext,
        id: &Value,
        entry: &CatalogueEntry,
        arguments: &Map<String, Value>,
        scope: &CursorScope,
        (mut position, reset): (u64, bool),
        suggested_heartbeat_ms: Option<u64>,
    ) -> JsonRpcResponse {
        let stream_key = session_stream_key(&ctx.session_key, id);
        let cancel = CancellationToken::new();
        self.streams.insert(stream_key.clone(), cancel.clone());
        let holder_id = format!("stream:{stream_key}");
        // The stream's registration and its upstream demand end with this
        // future, however it ends (see `StreamSlotGuard`)
        let _registration = StreamRegistrationGuard {
            relay: self.this(),
            stream_key: stream_key.clone(),
        };
        let _holder = HolderGuard {
            relay: self.this(),
            id: holder_id.clone(),
            lease_id: Self::lease_id(
                HolderKind::Poll,
                &ctx.client_id,
                Some(&ctx.session_key),
                std::slice::from_ref(entry),
                arguments,
            ),
            lease_kind: HolderKind::Poll,
        };
        let keys = self
            .subscription_for(Some(&ctx.session_key), entry, arguments)
            .into_iter()
            .collect();
        self.set_holder(
            holder_id,
            Holder::new(
                &ctx.client_id,
                Some(&ctx.session_key),
                HolderKind::Stream,
                keys,
            ),
        );
        let sink = self.gateway.push_stream_sinks.sink(&ctx.session_key, id);
        let names = vec![entry.qualified_name.clone()];
        let journal = self.journal(&ctx.client_id);
        let mut changed = journal.lock().subscribe();
        let mut settings = self.settings_changed.subscribe();
        // The interval LocalRouter grants (SEP-3415 `heartbeatMs`): the
        // client's suggestion within bounds, else the configured one.
        let heartbeat_interval = self
            .limits
            .read()
            .granted_downstream_heartbeat(suggested_heartbeat_ms);
        let heartbeat_ms = heartbeat_interval.as_millis() as u64;
        let mut heartbeat = tokio::time::interval(heartbeat_interval);
        heartbeat.tick().await;
        let mut first = true;
        let mut pending_truncation = reset;
        let mut ended = "cancelled";
        'outer: loop {
            changed.borrow_and_update();
            let reader = self.session_reader(&ctx.client_id, &ctx.session_key);
            let read_scope = Self::read_scope(&names, arguments, Some(reader));
            let batch = journal.lock().read(position, &read_scope, 100);
            if first || batch.truncated || pending_truncation {
                let start = if first { position } else { batch.start };
                if !self
                    .send_stream_notification(
                        ctx,
                        &sink,
                        id,
                        "notifications/events/active",
                        json!({
                            "cursor": self.cursor_key.issue(&ctx.client_id, scope, start),
                            "truncated": pending_truncation || batch.truncated,
                            "heartbeatMs": heartbeat_ms,
                        }),
                    )
                    .await
                {
                    break;
                }
                first = false;
                pending_truncation = false;
            }
            for entry in &batch.entries {
                if entry.occurrence.ingress == IngressMode::Local
                    && !self.can_receive_admin_intercept(&ctx.client_id)
                {
                    continue;
                }
                let mut params = entry.wire();
                params["cursor"] = json!(self.cursor_key.issue(&ctx.client_id, scope, entry.seq));
                if !self
                    .send_stream_notification(ctx, &sink, id, "notifications/events/event", params)
                    .await
                {
                    break 'outer;
                }
            }
            position = batch.position;
            if batch.has_more {
                continue;
            }
            let beat = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                result = changed.changed() => {
                    if result.is_err() {
                        break;
                    }
                    continue;
                }
                result = settings.changed() => {
                    if result.is_err() {
                        break;
                    }
                    false
                }
                _ = heartbeat.tick() => true,
                _ = async {
                    match &sink {
                        Some(sink) => sink.closed().await,
                        None => std::future::pending().await,
                    }
                } => break,
            };
            let still_permitted = self
                .session_catalogue(ctx)
                .iter()
                .any(|e| e.qualified_name == entry.qualified_name);
            if !still_permitted {
                let _ = self
                    .send_stream_notification(
                        ctx,
                        &sink,
                        id,
                        "notifications/events/terminated",
                        json!({"reason": "off"}),
                    )
                    .await;
                ended = "off";
                break;
            }
            if beat
                && !self
                    .send_stream_notification(
                        ctx,
                        &sink,
                        id,
                        "notifications/events/heartbeat",
                        json!({"cursor": self.cursor_key.issue(&ctx.client_id, scope, position)}),
                    )
                    .await
            {
                break;
            }
        }
        tracing::debug!(
            "Push Relay stream {} for {} ended ({})",
            entry.qualified_name,
            ctx.client_id,
            ended
        );
        JsonRpcResponse::success(
            id.clone(),
            json!({
                "resultType": "complete",
                "_meta": { SUBSCRIPTION_ID_META_KEY: id },
            }),
        )
    }

    fn handle_list(
        &self,
        ctx: &PushRelaySessionContext,
        request: &JsonRpcRequest,
    ) -> JsonRpcResponse {
        let id = request.id.clone().unwrap_or(Value::Null);
        let events: Vec<Value> = self
            .session_catalogue(ctx)
            .iter()
            .map(|e| self.descriptor(e))
            .collect();
        JsonRpcResponse::success(id, json!({"resultType": "complete", "events": events}))
    }

    // ---------------------------------------------------------------
    // Webhook egress (D3)
    // ---------------------------------------------------------------

    fn webhook_id(client_id: &str, url: &str, name: &str, args_key: &str) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(format!("{client_id}\n{url}\n{name}\n{args_key}").as_bytes());
        let hex: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
        format!("whsub_{hex}")
    }

    async fn handle_subscribe(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> JsonRpcResponse {
        let id = request.id.clone().unwrap_or(Value::Null);
        let limits = self.limits.read().clone();
        let params = match parse_event_params(request.params.as_ref()) {
            Ok(p) => p,
            Err(e) => return invalid_params(id, e),
        };
        let raw = request.params.clone().unwrap_or(Value::Null);
        let delivery = raw.get("delivery").cloned().unwrap_or(Value::Null);
        match delivery.get("mode").and_then(Value::as_str) {
            None | Some("webhook") => {}
            Some(_) => {
                return error_response(
                    id,
                    ERROR_UNSUPPORTED,
                    "Only webhook delivery uses events/subscribe",
                    Some(json!({"feature": "deliveryMode"})),
                )
            }
        }
        let Some(url) = delivery.get("url").and_then(Value::as_str) else {
            return invalid_params(id, "delivery.url is required");
        };
        let Some(secret) = delivery.get("secret").and_then(Value::as_str) else {
            return invalid_params(id, "delivery.secret is required");
        };
        if let Err(e) = webhook::validate_callback_url(url) {
            return invalid_params(id, e.0);
        }
        let secret = match webhook::decode_secret(secret) {
            Ok(s) => s,
            Err(e) => return invalid_params(id, e.0),
        };
        let Some(entry) = self
            .session_catalogue(ctx)
            .into_iter()
            .find(|e| e.qualified_name == params.name)
        else {
            return not_found(id);
        };
        let Some(client) = self.client(&ctx.client_id) else {
            return not_found(id);
        };
        if let Err(e) = entry.check_arguments(&params.arguments) {
            return invalid_params(id, e);
        }
        self.claim(&ctx.session_key, &entry.qualified_name);
        let args_key = canonical_json(&Value::Object(params.arguments.clone()));
        let sub_id = Self::webhook_id(&ctx.client_id, url, &entry.qualified_name, &args_key);
        let ttl_secs = raw.get("ttlMs").and_then(Value::as_u64).map(|ms| ms / 1000);
        let lease = limits.webhook_lease(ttl_secs);
        let expires_at = chrono::Utc::now()
            + chrono::Duration::from_std(lease).unwrap_or_else(|_| chrono::Duration::hours(1));
        let names = vec![entry.qualified_name.clone()];
        let scope = CursorScope::new(&names, &params.arguments);

        if let Some(existing) = self.webhooks.get(&sub_id).map(|w| w.clone()) {
            let denied = |id| {
                error_response(
                    id,
                    ERROR_FORBIDDEN,
                    "The user denied event delivery to this URL",
                    None,
                )
            };
            if *existing.state.lock() == WebhookState::Denied {
                return denied(id);
            }
            // A new secret replaces the old one once the receiver knows it
            let rotated = !existing.secret.lock().is(&secret);
            if rotated {
                if let Err(reason) =
                    webhook::verify_endpoint(&self.http, url, &sub_id, &secret).await
                {
                    return invalid_params(id, format!("Callback verification failed: {reason}"));
                }
                existing.secret.lock().rotate(secret);
            }
            if existing.cancel.is_cancelled() {
                return error_response(
                    id,
                    ERROR_NOT_FOUND,
                    "NotFound",
                    Some(json!({"kind": "subscription"})),
                );
            }
            let resume = {
                let mut state = existing.state.lock();
                match *state {
                    WebhookState::Denied => return denied(id),
                    WebhookState::Suspended => {
                        *state = WebhookState::Active;
                        true
                    }
                    WebhookState::Active | WebhookState::AwaitingApproval => false,
                }
            };
            *existing.expires_at.lock() = expires_at;
            // The session that asks now is the one in use; the one that
            // asked before may be abandoned, and only this kept it alive
            self.prefer_session(&format!("webhook:{sub_id}"), &ctx.session_key);
            if resume {
                self.spawn_webhook_worker(existing.clone());
            }
            let position = existing.position.load(Ordering::SeqCst);
            return JsonRpcResponse::success(
                id,
                json!({
                    "id": sub_id,
                    "refreshBefore": expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "cursor": self.cursor_key.issue(&ctx.client_id, &scope, position),
                    "truncated": false,
                }),
            );
        }
        let active = self
            .webhooks
            .iter()
            .filter(|w| w.client_id == ctx.client_id)
            .count();
        if active >= limits.webhook_max_subscriptions {
            return error_response(
                id,
                ERROR_RESOURCE_EXHAUSTED,
                "Too many event subscriptions",
                Some(json!({"limit": "subscriptions", "max": limits.webhook_max_subscriptions})),
            );
        }
        let (position, reset) =
            match self.position(&ctx.client_id, &scope, params.cursor.as_deref()) {
                Ok(p) => p,
                Err(e) => return invalid_params(id, e.message()),
            };
        if let Err(reason) = webhook::verify_endpoint(&self.http, url, &sub_id, &secret).await {
            return invalid_params(id, format!("Callback verification failed: {reason}"));
        }
        let subscription = Arc::new(WebhookSubscription {
            id: sub_id.clone(),
            client_id: ctx.client_id.clone(),
            client_name: client.name.clone(),
            entry: entry.clone(),
            arguments: params.arguments.clone(),
            url: url.to_string(),
            secret: Mutex::new(webhook::SigningSecret::new(secret)),
            expires_at: Mutex::new(expires_at),
            position: AtomicU64::new(position),
            state: Mutex::new(if self.webhook_url_approved(&ctx.client_id, url) {
                WebhookState::Active
            } else {
                WebhookState::AwaitingApproval
            }),
            delivered: AtomicU64::new(0),
            last_error: Mutex::new(None),
            cancel: CancellationToken::new(),
        });
        // Of two requests for the same subscription at once the last one counts
        if let Some(other) = self.webhooks.insert(sub_id.clone(), subscription.clone()) {
            other.cancel.cancel();
        }
        self.set_holder(
            format!("webhook:{sub_id}"),
            Holder {
                unattached: Some(Arc::new(Unattached {
                    entries: vec![entry],
                    arguments: params.arguments,
                    preferred: Some(ctx.session_key.clone()),
                })),
                ..Holder::new(&ctx.client_id, None, HolderKind::Webhook, HashMap::new())
            },
        );
        self.spawn_webhook_worker(subscription);
        JsonRpcResponse::success(
            id,
            json!({
                "id": sub_id,
                "refreshBefore": expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "cursor": self.cursor_key.issue(&ctx.client_id, &scope, position),
                "truncated": reset,
            }),
        )
    }

    fn handle_unsubscribe(
        &self,
        ctx: &PushRelaySessionContext,
        request: &JsonRpcRequest,
    ) -> JsonRpcResponse {
        let id = request.id.clone().unwrap_or(Value::Null);
        let params = match parse_event_params(request.params.as_ref()) {
            Ok(p) => p,
            Err(e) => return invalid_params(id, e),
        };
        let Some(url) = request
            .params
            .as_ref()
            .and_then(|p| p.pointer("/delivery/url"))
            .and_then(Value::as_str)
        else {
            return invalid_params(id, "delivery.url is required");
        };
        let args_key = canonical_json(&Value::Object(params.arguments));
        let sub_id = Self::webhook_id(&ctx.client_id, url, &params.name, &args_key);
        if !self.end_webhook(&sub_id) {
            return not_found(id);
        }
        JsonRpcResponse::success(id, json!({"resultType": "complete"}))
    }

    fn end_webhook(&self, sub_id: &str) -> bool {
        let Some((_, subscription)) = self.webhooks.remove(sub_id) else {
            return false;
        };
        subscription.cancel.cancel();
        self.remove_holder(&format!("webhook:{sub_id}"));
        true
    }

    fn spawn_webhook_worker(&self, subscription: Arc<WebhookSubscription>) {
        let relay = self.this();
        tokio::spawn(async move { relay.webhook_worker(subscription).await });
    }

    fn webhook_url_configured(&self, client_id: &str, url: &str) -> bool {
        self.client(client_id)
            .is_some_and(|client| client.push_webhook_urls.iter().any(|u| u == url))
    }

    fn webhook_url_approved(&self, client_id: &str, url: &str) -> bool {
        self.webhook_url_configured(client_id, url)
            || self
                .approved_urls
                .contains(&(client_id.to_string(), url.to_string()))
    }

    /// Whether the subscription may deliver to its URL, asking the user when
    /// it was not approved or the approval was taken back.
    async fn ensure_webhook_approved(&self, subscription: &WebhookSubscription) -> bool {
        if !self.webhook_url_approved(&subscription.client_id, &subscription.url) {
            *subscription.state.lock() = WebhookState::AwaitingApproval;
            if !self.approve_webhook_url(subscription).await {
                *subscription.state.lock() = WebhookState::Denied;
                return false;
            }
        }
        *subscription.state.lock() = WebhookState::Active;
        true
    }

    async fn approve_webhook_url(&self, subscription: &WebhookSubscription) -> bool {
        let details = PushEventApprovalDetails {
            kind: PushApprovalKind::WebhookUrl,
            hold_id: format!("webhook:{}", subscription.id),
            server_id: subscription.entry.server_id.clone(),
            server_name: subscription.entry.server_slug.clone(),
            event_name: subscription.entry.upstream_name.clone(),
            qualified_name: subscription.entry.qualified_name.clone(),
            event_id: String::new(),
            ingress_mode: String::new(),
            data: json!({"url": subscription.url}),
            rendered_content: format!(
                "{} wants {} delivered to {}",
                subscription.client_name, subscription.entry.qualified_name, subscription.url
            ),
            webhook_url: Some(subscription.url.clone()),
            pending_for_client: 0,
            pending_of_type: 0,
        };
        let approval = self.gateway.firewall_manager.request_push_event_approval(
            subscription.client_id.clone(),
            subscription.client_name.clone(),
            details,
        );
        let decision = tokio::select! {
            _ = subscription.cancel.cancelled() => return false,
            response = approval => response
                .map(|r| PushDecisionAction::from(&r.action))
                .unwrap_or(PushDecisionAction::Deny),
        };
        if !decision.allows() {
            return false;
        }
        if decision.is_permanent() {
            self.persist(
                &subscription.client_id,
                PushConfigChange::WebhookUrl {
                    url: subscription.url.clone(),
                },
            )
            .await;
        }
        // An approval in the settings lasts until it is removed there
        let approval = (subscription.client_id.clone(), subscription.url.clone());
        if self.webhook_url_configured(&approval.0, &approval.1) {
            self.approved_urls.remove(&approval);
        } else {
            self.approved_urls.insert(approval);
        }
        true
    }

    async fn webhook_worker(&self, subscription: Arc<WebhookSubscription>) {
        if !self.ensure_webhook_approved(&subscription).await {
            return;
        }
        let names = vec![subscription.entry.qualified_name.clone()];
        let holder_id = format!("webhook:{}", subscription.id);
        // Events of every session are delivered, so there are no `others`.
        // Only a gap of the sessions it listens to is one for the receiver.
        let mut reader = ReaderSessions::default();
        let cursor_scope = CursorScope::new(&names, &subscription.arguments);
        let journal = self.journal(&subscription.client_id);
        let mut changed = journal.lock().subscribe();
        loop {
            changed.borrow_and_update();
            let moved = self.follow_sessions(&holder_id, &mut reader.own);
            let read_scope =
                Self::read_scope(&names, &subscription.arguments, Some(reader.clone()));
            let position = subscription.position.load(Ordering::SeqCst);
            let batch = journal.lock().read(position, &read_scope, 50);
            if batch.truncated || moved {
                // Its own end is a gap in the journal, too
                if subscription.cancel.is_cancelled()
                    || !self.ensure_webhook_approved(&subscription).await
                {
                    return;
                }
                let cursor =
                    self.cursor_key
                        .issue(&subscription.client_id, &cursor_scope, batch.start);
                let secret = subscription.secret.lock().clone();
                if let Err(e) = webhook::deliver_gap(
                    &self.http,
                    &subscription.url,
                    &subscription.id,
                    &secret,
                    &cursor,
                )
                .await
                {
                    tracing::debug!("Push Relay: a webhook receiver took no gap notice: {e}");
                }
            }
            for entry in &batch.entries {
                let mut body = entry.wire();
                body["cursor"] =
                    json!(self
                        .cursor_key
                        .issue(&subscription.client_id, &cursor_scope, entry.seq));
                let delays = self.limits.read().webhook_retry_delays_secs.clone();
                let mut attempt = 0usize;
                loop {
                    if subscription.cancel.is_cancelled()
                        || !self.ensure_webhook_approved(&subscription).await
                    {
                        return;
                    }
                    let secret = subscription.secret.lock().clone();
                    let result = webhook::deliver_event(
                        &self.http,
                        &subscription.url,
                        &subscription.id,
                        &secret,
                        &entry.occurrence.event_id,
                        &body,
                    )
                    .await;
                    match result {
                        Ok(()) => {
                            subscription.delivered.fetch_add(1, Ordering::SeqCst);
                            *subscription.last_error.lock() = None;
                            break;
                        }
                        Err(error) => {
                            *subscription.last_error.lock() = Some(error);
                            let Some(delay) = delays.get(attempt) else {
                                *subscription.state.lock() = WebhookState::Suspended;
                                return;
                            };
                            attempt += 1;
                            tokio::select! {
                                _ = subscription.cancel.cancelled() => return,
                                _ = tokio::time::sleep(Duration::from_secs(*delay)) => {}
                            }
                        }
                    }
                }
                subscription.position.store(entry.seq, Ordering::SeqCst);
            }
            subscription
                .position
                .fetch_max(batch.position, Ordering::SeqCst);
            if batch.has_more {
                continue;
            }
            tokio::select! {
                _ = subscription.cancel.cancelled() => return,
                result = changed.changed() => if result.is_err() { return },
            }
        }
    }

    /// Webhook subscriptions (all clients, or one).
    pub fn webhook_subscriptions(&self, client_id: Option<&str>) -> Vec<WebhookSubscriptionInfo> {
        self.webhooks
            .iter()
            .filter(|w| client_id.is_none_or(|id| id == w.client_id))
            .map(|w| WebhookSubscriptionInfo {
                id: w.id.clone(),
                client_id: w.client_id.clone(),
                client_name: w.client_name.clone(),
                server_id: w.entry.server_id.clone(),
                server_name: w.entry.server_slug.clone(),
                event_name: w.entry.upstream_name.clone(),
                event: w.entry.qualified_name.clone(),
                url: w.url.clone(),
                state: w.state.lock().as_str().to_string(),
                expires_at: *w.expires_at.lock(),
                delivered: w.delivered.load(Ordering::SeqCst),
                last_error: w.last_error.lock().clone(),
            })
            .collect()
    }

    // ---------------------------------------------------------------
    // Claude Channels egress (D4)
    // ---------------------------------------------------------------

    /// Start (or stop) channel delivery for a STDIO bridge session.
    fn ensure_channel(&self, ctx: &PushRelaySessionContext) {
        let catalogue = self.session_catalogue(ctx);
        let holder_id = format!("channel:{}", ctx.session_key);
        if catalogue.is_empty() {
            if let Some(mut session) = self.sessions.get_mut(&ctx.session_key) {
                if let Some(cancel) = session.channel.take() {
                    cancel.cancel();
                }
            }
            self.remove_holder(&holder_id);
            return;
        }
        let keys: HashMap<SubscriptionKey, SubscriptionSpec> = catalogue
            .iter()
            // A type that needs arguments is read by those who give them
            .filter(|e| e.check_arguments(&Map::new()).is_ok())
            .filter_map(|e| self.subscription_for(Some(&ctx.session_key), e, &Map::new()))
            .collect();
        let unchanged = self
            .holders
            .lock()
            .get(&holder_id)
            .is_some_and(|h| h.keys.keys().collect::<HashSet<_>>() == keys.keys().collect());
        if !unchanged {
            self.set_holder(
                holder_id,
                Holder::new(
                    &ctx.client_id,
                    Some(&ctx.session_key),
                    HolderKind::Channel,
                    keys,
                ),
            );
        }
        let start = {
            let Some(mut session) = self.sessions.get_mut(&ctx.session_key) else {
                return;
            };
            if session.channel.is_some() {
                None
            } else {
                let cancel = CancellationToken::new();
                session.channel = Some(cancel.clone());
                Some(cancel)
            }
        };
        if let Some(cancel) = start {
            let relay = self.this();
            let ctx = ctx.clone();
            tokio::spawn(async move { relay.channel_pump(ctx, cancel).await });
        }
    }

    fn send_channel(&self, session_key: &str, content: String, meta: Value) {
        self.gateway.send_session_notification(
            session_key,
            notification(
                CLAUDE_CHANNEL_NOTIFICATION,
                json!({ "content": content, "meta": meta }),
            ),
        );
    }

    async fn channel_pump(&self, ctx: PushRelaySessionContext, cancel: CancellationToken) {
        let journal = self.journal(&ctx.client_id);
        let mut changed = journal.lock().subscribe();
        let mut position = journal.lock().now();
        let mut sent: VecDeque<Instant> = VecDeque::new();
        let mut coalesced = 0usize;
        let mut recent: VecDeque<String> = VecDeque::new();
        loop {
            changed.borrow_and_update();
            let scope = ReadScope {
                sessions: Some(self.session_reader(&ctx.client_id, &ctx.session_key)),
                ..ReadScope::default()
            };
            let batch = journal.lock().read(position, &scope, 100);
            let (rate, max_content) = {
                let limits = self.limits.read();
                (
                    limits.channel_rate_per_minute.max(1) as usize,
                    limits.channel_max_content_bytes.max(64),
                )
            };
            for entry in &batch.entries {
                let (claimed, test_opted_in) = self
                    .sessions
                    .get(&ctx.session_key)
                    .map(|s| {
                        (
                            s.claimed.contains(&entry.occurrence.name),
                            s.ctx.push_test_source,
                        )
                    })
                    .unwrap_or((false, false));
                // The test source reaches only sessions that opted into it
                let foreign_test = entry.occurrence.ingress == IngressMode::Test && !test_opted_in;
                let revoked = entry.occurrence.ingress == IngressMode::Local
                    && (!crate::gateway::types::is_localrouter_session(&ctx.session_key)
                        || !self.can_receive_admin_intercept(&ctx.client_id));
                if claimed || foreign_test || revoked || recent.contains(&entry.occurrence.event_id)
                {
                    continue;
                }
                recent.push_back(entry.occurrence.event_id.clone());
                if recent.len() > CHANNEL_DEDUPE_WINDOW {
                    recent.pop_front();
                }
                let now = Instant::now();
                while sent
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60))
                {
                    sent.pop_front();
                }
                if sent.len() >= rate {
                    coalesced += 1;
                    continue;
                }
                sent.push_back(now);
                self.send_channel(
                    &ctx.session_key,
                    render::channel_content(entry, max_content),
                    json!({
                        "source": entry.occurrence.server_slug,
                        "event": entry.occurrence.name,
                        "event_id": entry.occurrence.event_id,
                    }),
                );
            }
            position = batch.position;
            if batch.has_more {
                continue;
            }
            if coalesced > 0 {
                let now = Instant::now();
                while sent
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60))
                {
                    sent.pop_front();
                }
                if sent.len() < rate {
                    sent.push_back(now);
                    self.send_channel(
                        &ctx.session_key,
                        render::coalesced_content(coalesced),
                        json!({"source": "localrouter", "event": "events.coalesced"}),
                    );
                    coalesced = 0;
                }
            }
            let wait = if coalesced > 0 {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(3600)
            };
            tokio::select! {
                _ = cancel.cancelled() => return,
                result = changed.changed() => if result.is_err() { return },
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    // ---------------------------------------------------------------
    // Claude Channels permission relay
    // ---------------------------------------------------------------

    /// Upstream channel servers a bridge session's permission prompts go to:
    /// visible servers that opted into the relay
    /// (`experimental["claude/channel/permission"]`) and whose
    /// `channel.permission` type is not Off for the client. Empty for any
    /// session that is not a STDIO bridge session push can reach.
    fn permission_targets(&self, ctx: &PushRelaySessionContext) -> Vec<(String, String)> {
        if !ctx.is_stdio_bridge {
            return Vec::new();
        }
        let Some(client) = self.client(&ctx.client_id) else {
            return Vec::new();
        };
        if !self.push_possible(&client) {
            return Vec::new();
        }
        self.gateway
            .remembered_push_sources(&ctx.visible_servers, false)
            .into_iter()
            .filter(|source| offers_permission_relay(&source.snapshot))
            .filter(|source| {
                self.permission(&client, &source.server_id, PERMISSION_EVENT_NAME)
                    != PushPermission::Off
            })
            .map(|source| {
                let slug = crate::gateway::types::slugify(&source.server_name);
                (source.server_id, slug)
            })
            .collect()
    }

    /// Permission prompts a session has open (awaiting a verdict).
    pub fn pending_permission_requests(&self, session_key: &str) -> usize {
        self.permissions.lock().len_for_session(session_key)
    }

    /// One Monitor record of a prompt forwarded (or not) to one server.
    fn monitor_permission_request(
        &self,
        ctx: &PushRelaySessionContext,
        client: &lr_config::Client,
        server_id: &str,
        slug: &str,
        payload: &Value,
        error: Option<String>,
    ) {
        let keep_payload = !client.security.privacy.redact_payloads();
        let failed = error.is_some();
        self.gateway.emit_monitor_event(
            lr_monitor::MonitorEventType::McpPushEvent,
            Some(client.id.clone()),
            Some(client.name.clone()),
            self.gateway.monitor_session_id(&ctx.session_key),
            lr_monitor::MonitorEventData::McpPushEvent {
                server_id: server_id.to_string(),
                server_name: Some(slug.to_string()),
                event_name: format!("{slug}__{PERMISSION_REQUEST_EVENT_NAME}"),
                event_id: format!(
                    "{slug}__{}",
                    payload
                        .get("request_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                ),
                ingress_mode: "client".to_string(),
                egress_modes: vec!["channel".to_string()],
                decision: if failed { "denied" } else { "allowed" }.to_string(),
                original_payload: keep_payload.then(|| payload.clone()),
                delivered_payload: (keep_payload && !failed).then(|| payload.clone()),
                held_ms: None,
                error,
            },
            if failed {
                lr_monitor::EventStatus::Error
            } else {
                lr_monitor::EventStatus::Complete
            },
            None,
        );
    }

    /// A Claude Code permission prompt from a bridge session: remember it
    /// and forward its four documented fields to every upstream that opted
    /// in, on the session's own connection. Prompts are not held under Ask
    /// (the local dialog is open at the same time); the verdict is.
    fn relay_permission_request(&self, ctx: &PushRelaySessionContext, params: Option<&Value>) {
        self.observe(ctx);
        let targets = self.permission_targets(ctx);
        if targets.is_empty() {
            return;
        }
        let Some(client) = self.client(&ctx.client_id) else {
            return;
        };
        let request = match PermissionRequest::parse(params) {
            Ok(request) => request,
            Err(e) => {
                tracing::debug!("Push Relay: ignoring a malformed permission prompt: {e}");
                return;
            }
        };
        let payload = request.params();
        let (max_bytes, cap) = {
            let limits = self.limits.read();
            (limits.max_event_bytes, limits.permission_pending_cap)
        };
        if Occurrence::data_bytes(&payload) as u64 > max_bytes {
            for (server_id, slug) in &targets {
                self.monitor_permission_request(
                    ctx,
                    &client,
                    server_id,
                    slug,
                    &json!({"request_id": request.request_id, "tool_name": request.tool_name}),
                    Some(format!("Permission prompt exceeds {max_bytes} bytes")),
                );
            }
            return;
        }
        let server_ids: HashSet<String> = targets.iter().map(|(id, _)| id.clone()).collect();
        if !self
            .permissions
            .lock()
            .open(&ctx.session_key, request, server_ids, cap)
        {
            tracing::warn!(
                "Push Relay: a permission prompt reused a request id; it is not relayed"
            );
            return;
        }
        let relay = self.this();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            for (server_id, slug) in targets {
                let sent = relay
                    .gateway
                    .upstream_notify(
                        &ctx.session_key,
                        &server_id,
                        CLAUDE_CHANNEL_PERMISSION_REQUEST_NOTIFICATION,
                        Some(payload.clone()),
                    )
                    .await;
                relay.monitor_permission_request(
                    &ctx,
                    &client,
                    &server_id,
                    &slug,
                    &payload,
                    sent.err()
                        .map(|e| format!("Could not reach the server: {e}")),
                );
            }
        });
    }

    /// A permission verdict from an upstream channel server on a session's
    /// own connection. Accepted only for a prompt that session has open,
    /// from a server the prompt went to, and only once; then it is an
    /// occurrence of `<server>__channel.permission` under the client's
    /// permission (Allow / Ask / Off), delivered to that session alone.
    fn ingest_verdict(&self, n: &UpstreamPushNotification) {
        let Some(client) = self.client(&n.client_id) else {
            return;
        };
        self.record_received(&n.server_id, PERMISSION_EVENT_NAME);
        let verdict = match Verdict::parse(n.notification.params.as_ref()) {
            Ok(verdict) => verdict,
            Err(e) => {
                tracing::debug!(
                    "Push Relay: ignoring a malformed permission verdict from {}: {e}",
                    n.server_id
                );
                return;
            }
        };
        let accepted =
            self.permissions
                .lock()
                .accept(&n.session_key, &verdict.request_id, &n.server_id);
        let mut data = Verdict::params(&verdict.request_id, verdict.behavior);
        if let Ok(request) = &accepted {
            data["tool_name"] = json!(request.tool_name);
            data["description"] = json!(request.description);
            data["input_preview"] = json!(request.input_preview);
        }
        let Some(occurrence) = self.occurrence(
            &n.server_id,
            PERMISSION_EVENT_NAME,
            &json!({ "data": data }),
            IngressMode::Channel,
            String::new(),
            Some(n.session_key.clone()),
            Some(DirectDelivery::PermissionVerdict {
                session_key: n.session_key.clone(),
                request_id: verdict.request_id.clone(),
            }),
        ) else {
            return;
        };
        match accepted {
            Ok(_) => self.admit(&client.id, occurrence),
            Err(refusal) => {
                self.monitor(
                    &client,
                    &occurrence,
                    "denied",
                    None,
                    lr_monitor::EventStatus::Error,
                    None,
                    Some(refusal.message().to_string()),
                );
            }
        }
    }

    // ---------------------------------------------------------------
    // Fallback tools (D5) and /events/watch
    // ---------------------------------------------------------------

    fn tools_view_for_ctx(&self, ctx: &PushRelaySessionContext) -> ToolsView {
        self.tools_view(&PushToolsState {
            client_id: ctx.client_id.clone(),
            session_key: Some(ctx.session_key.clone()),
            is_stdio_bridge: ctx.is_stdio_bridge,
            declares_events: ctx.client_declares_events(),
            visible_servers: ctx.visible_servers.clone(),
            push_test_source: ctx.push_test_source,
        })
    }

    /// Which fallback tools a session sees ("When the fallback tools are shown").
    pub fn tools_view(&self, state: &PushToolsState) -> ToolsView {
        let gate = self.client(&state.client_id).is_some_and(|client| {
            !self
                .catalogue_for(
                    &client,
                    &state.visible_servers,
                    state.push_test_source,
                    state.localrouter_only(),
                )
                .is_empty()
        });
        if !gate {
            return ToolsView::default();
        }
        // A client that declared MCP Events has a native mechanism. Nothing
        // tells a server whether Claude Code was launched with channels, so
        // STDIO bridge sessions keep the tools like every other client.
        let show = !state.declares_events;
        ToolsView {
            gate,
            list: show,
            poll: show,
            wait: show && !state.localrouter_only(),
        }
    }

    /// The `<events>` instructions for a session, or `None` when the gate fails.
    pub fn tools_instructions(&self, state: &PushToolsState) -> Option<String> {
        let view = self.tools_view(state);
        if !view.gate {
            return None;
        }
        let client = self.client(&state.client_id)?;
        let names = self
            .catalogue_for(
                &client,
                &state.visible_servers,
                state.push_test_source,
                state.localrouter_only(),
            )
            .into_iter()
            .map(|e| e.qualified_name)
            .collect();
        Some(render::instructions(&render::InstructionsInput {
            show_poll: view.poll,
            show_wait: view.wait,
            channels: state.is_stdio_bridge,
            event_names: names,
        }))
    }

    /// `EventList`.
    pub fn tool_list(&self, state: &PushToolsState) -> String {
        let Some(client) = self.client(&state.client_id) else {
            return "No events are available.".into();
        };
        let catalogue = self.catalogue_for(
            &client,
            &state.visible_servers,
            state.push_test_source,
            state.localrouter_only(),
        );
        if catalogue.is_empty() {
            return "No events are available.".into();
        }
        let native = "events/stream, events/poll, events/subscribe (webhook)";
        let mut out = format!("{} event type(s):\n", catalogue.len());
        for entry in &catalogue {
            let description = entry
                .descriptor
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or(if entry.is_channel {
                    "Claude Code channel messages from this server"
                } else {
                    ""
                });
            out.push_str(&format!(
                "\n- {} (server: {}){}{}",
                entry.qualified_name,
                entry.server_name,
                if description.is_empty() { "" } else { " — " },
                description
            ));
            if let Some(schema) = entry
                .descriptor
                .get("inputSchema")
                .and_then(|s| s.get("properties"))
                .filter(|p| p.as_object().is_some_and(|o| !o.is_empty()))
            {
                out.push_str(&format!("\n  filter: {}", schema));
            }
            if entry.permission == PushPermission::Ask {
                out.push_str("\n  (each event is approved by the user before delivery)");
            }
        }
        out.push_str(&format!(
            "\n\nRead with {}. Native MCP Events methods also available: {native}.",
            render::EVENT_POLL_TOOL
        ));
        out
    }

    fn tool_scope(
        &self,
        state: &PushToolsState,
        arguments: &Value,
    ) -> Result<(Vec<CatalogueEntry>, Map<String, Value>), String> {
        let client = self
            .client(&state.client_id)
            .ok_or("No events are available.")?;
        let catalogue = self.catalogue_for(
            &client,
            &state.visible_servers,
            state.push_test_source,
            state.localrouter_only(),
        );
        let requested: Option<Vec<String>> = match arguments.get("events") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(vec![s.clone()]),
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .map(|v| v.as_str().map(str::to_string).ok_or("events must be names"))
                    .collect::<Result<_, _>>()?,
            ),
            Some(_) => return Err("events must be an array of event names".into()),
        };
        let filter = match arguments.get("filter") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => return Err("filter must be an object".into()),
        };
        let entries: Vec<CatalogueEntry> = match requested {
            // Reading every type: a filter written for some of them leaves
            // out the types that cannot take it
            None => catalogue
                .into_iter()
                .filter(|e| e.check_arguments(&filter).is_ok())
                .collect(),
            Some(names) => {
                let mut out = Vec::new();
                for name in names {
                    let entry = catalogue
                        .iter()
                        .find(|e| e.qualified_name == name)
                        .ok_or_else(|| {
                            format!(
                                "Unknown event type: {name}. Call {} to see them.",
                                render::EVENT_LIST_TOOL
                            )
                        })?;
                    out.push(entry.clone());
                }
                out
            }
        };
        if entries.is_empty() {
            return Err("No events are available.".into());
        }
        for entry in &entries {
            entry.check_arguments(&filter)?;
        }
        Ok((entries, filter))
    }

    /// `EventPoll`.
    pub async fn tool_poll(
        &self,
        state: &PushToolsState,
        arguments: &Value,
    ) -> Result<String, String> {
        let (entries, filter) = self.tool_scope(state, arguments)?;
        let limits = self.limits.read().clone();
        let max = TOOL_POLL_MAX.min(limits.poll_max_events.max(1));
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(TOOL_POLL_DEFAULT)
            .clamp(1, max);
        let wait = Duration::from_secs(
            arguments
                .get("wait_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(limits.poll_max_wait_secs),
        );
        let cursor = arguments.get("cursor").and_then(Value::as_str);
        self.hold_poll_demand(
            &state.client_id,
            state.session_key.as_deref(),
            HolderKind::Tools,
            &entries,
            &filter,
        );
        let names: Vec<String> = entries.iter().map(|e| e.qualified_name.clone()).collect();
        let scope = CursorScope::new(&names, &filter);
        let (position, reset) = self
            .position(&state.client_id, &scope, cursor)
            .map_err(|e| e.message().to_string())?;
        let read = || {
            let reader = state
                .session_key
                .as_deref()
                .map(|key| self.session_reader(&state.client_id, key));
            let read_scope = Self::read_scope(&names, &filter, reader);
            self.journal(&state.client_id)
                .lock()
                .read(position, &read_scope, limit)
        };
        let mut batch = read();
        if batch.entries.is_empty() && !wait.is_zero() {
            let deadline = Instant::now() + wait;
            while batch.entries.is_empty() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                self.wait_for_entries(&state.client_id, batch.position, remaining)
                    .await;
                batch = read();
            }
        }
        let view = self.tools_view(state);
        let mut out = String::new();
        if reset || batch.truncated {
            out.push_str("(some earlier events were dropped before they were read)\n\n");
        }
        if batch.entries.is_empty() {
            out.push_str(if cursor.is_none() {
                "No events yet; reading starts now.\n"
            } else {
                "No new events.\n"
            });
        }
        for entry in &batch.entries {
            out.push_str(&render::event_block(entry));
            out.push('\n');
        }
        out.push_str(&format!(
            "\nnext_cursor: {}\n",
            self.cursor_key
                .issue(&state.client_id, &scope, batch.position)
        ));
        if !batch.has_more {
            out.push_str("(no more events)\n");
        }
        out.push('\n');
        out.push_str(&render::poll_trailer(view.wait));
        Ok(out)
    }

    /// Refers to a session in a watch token without revealing its key.
    fn session_ref(&self, session_key: &str) -> String {
        self.cursor_key.sign("watch-session", session_key)
    }

    fn watch_token(
        &self,
        state: &PushToolsState,
        names: &[String],
        filter: &Map<String, Value>,
    ) -> String {
        use base64::Engine;
        let expires =
            chrono::Utc::now().timestamp() + self.limits.read().watch_max_lifetime_secs as i64;
        let payload = json!({
            "c": state.client_id,
            "n": names,
            "f": filter,
            "e": expires,
            "t": state.push_test_source,
            "s": state.session_key.as_deref().map(|key| self.session_ref(key)),
        })
        .to_string();
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
        let signature = self.cursor_key.sign("watch", &payload);
        format!("{payload}.{signature}")
    }

    /// `EventWait`: a ready-to-run watcher command against `/events/watch`.
    pub fn tool_wait(&self, state: &PushToolsState, arguments: &Value) -> Result<String, String> {
        let (entries, filter) = self.tool_scope(state, arguments)?;
        let base = self.local_base_url.read().clone().ok_or(
            "LocalRouter's server address is not known yet; use EventPoll with wait_seconds.",
        )?;
        let names: Vec<String> = entries.iter().map(|e| e.qualified_name.clone()).collect();
        let scope = CursorScope::new(&names, &filter);
        let cursor = match arguments.get("cursor").and_then(Value::as_str) {
            Some(cursor) => {
                self.position(&state.client_id, &scope, Some(cursor))
                    .map_err(|e| e.message().to_string())?;
                cursor.to_string()
            }
            None => {
                let now = self.journal(&state.client_id).lock().now();
                self.cursor_key.issue(&state.client_id, &scope, now)
            }
        };
        self.hold_poll_demand(
            &state.client_id,
            state.session_key.as_deref(),
            HolderKind::Tools,
            &entries,
            &filter,
        );
        let token = self.watch_token(state, &names, &filter);
        let url = format!(
            "{}/events/watch?token={}&cursor={}",
            base.trim_end_matches('/'),
            urlencoding::encode(&token),
            urlencoding::encode(&cursor)
        );
        let scope_text = if names.len() == 1 {
            names[0].clone()
        } else {
            format!("{} event types", names.len())
        };
        Ok(render::wait_commands(
            &url,
            &scope_text,
            self.limits.read().watch_max_lifetime_secs,
            &cursor,
        ))
    }

    /// Open `/events/watch`: verify the token minted by `EventWait`, then
    /// stream one JSON object per event (with its cursor) until the
    /// lifetime ends. The stream holds the upstream subscriptions open.
    pub fn open_watch(
        &self,
        token: &str,
        cursor: Option<&str>,
    ) -> Result<BoxStream<'static, Value>, WatchError> {
        use base64::Engine;
        let (payload_b64, signature) = token.split_once('.').ok_or(WatchError::Unauthorized)?;
        if !self.cursor_key.verify("watch", payload_b64, signature) {
            return Err(WatchError::Unauthorized);
        }
        let payload: Value = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or(WatchError::Unauthorized)?;
        if payload.get("e").and_then(Value::as_i64).unwrap_or(0) < chrono::Utc::now().timestamp() {
            return Err(WatchError::Expired);
        }
        let client_id = payload
            .get("c")
            .and_then(Value::as_str)
            .ok_or(WatchError::Unauthorized)?
            .to_string();
        let names: Vec<String> = payload
            .get("n")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let filter = payload
            .get("f")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let push_test_source = payload.get("t").and_then(Value::as_bool).unwrap_or(false);
        let client = self.client(&client_id).ok_or(WatchError::Forbidden)?;
        let visible = self.visible_servers(&client);
        let entries: Vec<CatalogueEntry> = self
            .catalogue_for(&client, &visible, push_test_source, false)
            .into_iter()
            .filter(|e| names.contains(&e.qualified_name))
            .collect();
        if entries.is_empty() {
            return Err(WatchError::Forbidden);
        }
        let scope = CursorScope::new(&names, &filter);
        let (position, reset) = self
            .position(&client_id, &scope, cursor)
            .map_err(|e| WatchError::BadCursor(e.message().to_string()))?;
        let preferred = payload.get("s").and_then(Value::as_str).and_then(|s| {
            self.sessions
                .iter()
                .find(|session| {
                    session.ctx.client_id == client_id && self.session_ref(session.key()) == s
                })
                .map(|session| session.key().clone())
        });
        let holder = Holder {
            unattached: Some(Arc::new(Unattached {
                entries: entries.clone(),
                arguments: filter.clone(),
                preferred,
            })),
            ..Holder::new(&client_id, None, HolderKind::Watch, HashMap::new())
        };
        let holder_id = format!("watch:{}", uuid::Uuid::new_v4());
        let max_watches = self.limits.read().max_watches_per_client;
        {
            let mut holders = self.holders.lock();
            let open = holders
                .values()
                .filter(|h| h.kind == HolderKind::Watch && h.client_id == client_id)
                .count();
            if open >= max_watches {
                return Err(WatchError::TooMany(max_watches));
            }
            holders.insert(holder_id.clone(), holder);
        }
        let guard = HolderGuard {
            relay: self.this(),
            id: holder_id.clone(),
            lease_id: Self::lease_id(HolderKind::Tools, &client_id, None, &entries, &filter),
            lease_kind: HolderKind::Tools,
        };
        self.reconcile();
        let relay = self.this();
        let lifetime = self.limits.read().watch_max_lifetime();
        let stream = async_stream::stream! {
            let _guard = guard;
            let mut settings = relay.settings_changed.subscribe();
            let mut sessions = HashSet::new();
            let deadline = tokio::time::Instant::now() + lifetime;
            let journal = relay.journal(&client_id);
            let mut changed = journal.lock().subscribe();
            let mut position = position;
            if reset {
                yield json!({"type": "gap", "truncated": true,
                    "cursor": relay.cursor_key.issue(&client_id, &scope, position)});
            }
            loop {
                changed.borrow_and_update();
                settings.borrow_and_update();
                let permitted: Vec<String> = entries
                    .iter()
                    .filter(|e| relay.receives(&client_id, &e.server_id, &e.upstream_name))
                    .map(|e| e.qualified_name.clone())
                    .collect();
                if permitted.is_empty() {
                    yield json!({"type": "terminated", "reason": "off"});
                    break;
                }
                let moved = relay.follow_sessions(&holder_id, &mut sessions);
                let reader = relay.reader_sessions(&client_id, sessions.clone());
                let read_scope = Self::read_scope(&permitted, &filter, Some(reader));
                let batch = journal.lock().read(position, &read_scope, 100);
                if batch.truncated || moved {
                    yield json!({"type": "gap", "truncated": true,
                        "cursor": relay.cursor_key.issue(&client_id, &scope, batch.start)});
                }
                for entry in &batch.entries {
                    let mut value = entry.wire();
                    value["cursor"] = json!(relay.cursor_key.issue(&client_id, &scope, entry.seq));
                    yield value;
                }
                position = batch.position;
                if batch.has_more {
                    continue;
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => break,
                    result = changed.changed() => if result.is_err() { break },
                    result = settings.changed() => if result.is_err() { break },
                }
            }
        };
        Ok(Box::pin(stream))
    }

    /// Dispatch a fallback tool call.
    pub async fn handle_tool(
        &self,
        state: &PushToolsState,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<String, String> {
        match tool_name {
            render::EVENT_LIST_TOOL => Ok(self.tool_list(state)),
            render::EVENT_POLL_TOOL => self.tool_poll(state, arguments).await,
            render::EVENT_WAIT_TOOL => self.tool_wait(state, arguments),
            other => Err(format!("Unknown tool {other}")),
        }
    }
}

/// Why `/events/watch` refused a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchError {
    Unauthorized,
    Expired,
    Forbidden,
    BadCursor(String),
    /// The client has this many watches open, the most it may.
    TooMany(usize),
}

impl WatchError {
    pub fn message(&self) -> String {
        match self {
            Self::Unauthorized => "Invalid watch token".into(),
            Self::Expired => "Watch token expired; call EventWait again".into(),
            Self::Forbidden => "These events are no longer available to this client".into(),
            Self::BadCursor(m) => m.clone(),
            Self::TooMany(max) => {
                format!("This client already has {max} watches open; end one first")
            }
        }
    }
}

/// Gives a session its `events/stream` slot back.
struct StreamSlotGuard {
    relay: Arc<PushRelay>,
    session_key: String,
}

impl Drop for StreamSlotGuard {
    fn drop(&mut self) {
        if let Some(mut session) = self.relay.sessions.get_mut(&self.session_key) {
            session.streams = session.streams.saturating_sub(1);
        }
    }
}

/// Forgets a downstream stream's cancellation handle.
struct StreamRegistrationGuard {
    relay: Arc<PushRelay>,
    stream_key: String,
}

impl Drop for StreamRegistrationGuard {
    fn drop(&mut self) {
        self.relay.streams.remove(&self.stream_key);
    }
}

/// Turns the demand of a stream or watch into a lease when it ends, so that
/// a client that continues from its last cursor misses nothing.
struct HolderGuard {
    relay: Arc<PushRelay>,
    id: String,
    lease_id: String,
    lease_kind: HolderKind,
}

impl Drop for HolderGuard {
    fn drop(&mut self) {
        self.relay.holder_to_lease(
            &self.id,
            std::mem::take(&mut self.lease_id),
            self.lease_kind,
        );
    }
}

#[async_trait]
impl PushRelayService for PushRelay {
    fn advertisement(&self, ctx: &PushRelaySessionContext) -> PushAdvertisement {
        self.observe(ctx);
        let mut ad = PushAdvertisement::default();
        if self.session_catalogue(ctx).is_empty() {
            return ad;
        }
        ad.extensions.insert(
            EVENTS_EXTENSION_ID.to_string(),
            json!({"listChanged": true}),
        );
        ad.capabilities
            .insert(EVENTS_TOP_LEVEL_CAPABILITY.to_string(), json!({}));
        if ctx.is_stdio_bridge {
            ad.experimental
                .insert(CLAUDE_CHANNEL_CAPABILITY.to_string(), json!({}));
            if !self.permission_targets(ctx).is_empty() {
                ad.experimental
                    .insert(CLAUDE_CHANNEL_PERMISSION_CAPABILITY.to_string(), json!({}));
            }
        }
        ad
    }

    fn listen_opt_ins(&self, client_id: &str, session_key: &str) -> Vec<super::ListenOptIn> {
        let gate = self
            .sessions
            .get(session_key)
            .map(|s| s.ctx.clone())
            .map(|ctx| !self.session_catalogue(&ctx).is_empty())
            .unwrap_or_else(|| {
                self.client(client_id).is_some_and(|client| {
                    let visible = self.visible_servers(&client);
                    let push_test = self.gateway.push_test_sessions.contains(session_key);
                    !self
                        .catalogue_for(
                            &client,
                            &visible,
                            push_test,
                            crate::gateway::types::is_localrouter_session(session_key),
                        )
                        .is_empty()
                })
            });
        if !gate {
            return Vec::new();
        }
        vec![
            // SEP-3415's own key for the catalogue-changed notification
            super::ListenOptIn {
                opt_in: "eventsListChanged".to_string(),
                method_prefix: EVENTS_LIST_CHANGED_NOTIFICATION.to_string(),
            },
            super::ListenOptIn {
                opt_in: "events".to_string(),
                method_prefix: EVENTS_NOTIFICATION_PREFIX.to_string(),
            },
            super::ListenOptIn {
                opt_in: "claudeChannel".to_string(),
                method_prefix: CLAUDE_CHANNEL_NOTIFICATION.to_string(),
            },
        ]
    }

    fn push_possible_for(&self, client_id: &str) -> bool {
        self.client(client_id)
            .is_some_and(|client| self.push_possible(&client))
    }

    fn on_upstream_notification(&self, n: UpstreamPushNotification) -> bool {
        // A client push cannot reach gets what it got before the relay
        // existed: the notification as the upstream sent it.
        if !self.push_possible_for(&n.client_id) {
            return false;
        }
        match n.notification.method.as_str() {
            CLAUDE_CHANNEL_NOTIFICATION => {
                self.record_received(&n.server_id, CHANNEL_EVENT_NAME);
                if let Some(occurrence) = self.channel_occurrence(
                    &n.server_id,
                    &n.notification,
                    Some(n.session_key.clone()),
                ) {
                    self.admit(&n.client_id, occurrence);
                }
                true
            }
            CLAUDE_CHANNEL_PERMISSION_NOTIFICATION => {
                self.ingest_verdict(&n);
                true
            }
            RESOURCE_UPDATED_NOTIFICATION => self.ingest_session_resource(&n),
            // Uncorrelated `notifications/events/*` belong to no stream the
            // relay opened; nothing is forwarded raw.
            _ => true,
        }
    }

    fn on_client_notification(
        &self,
        ctx: &PushRelaySessionContext,
        method: &str,
        params: Option<&Value>,
    ) {
        if method == CLAUDE_CHANNEL_PERMISSION_REQUEST_NOTIFICATION {
            self.relay_permission_request(ctx, params);
        }
    }

    fn on_session_ended(&self, session_key: &str) {
        self.forget_session(session_key);
        self.reconcile();
    }

    fn on_client_cancelled(&self, session_key: &str, request_id: &Value) {
        if let Some(cancel) = self
            .streams
            .get(&session_stream_key(session_key, request_id))
        {
            cancel.cancel();
        }
    }

    async fn events_list(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        self.observe(ctx);
        Ok(self.handle_list(ctx, &request))
    }

    async fn events_poll(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        self.observe(ctx);
        Ok(self.handle_poll(ctx, request).await)
    }

    async fn events_stream(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        self.observe(ctx);
        Ok(self.handle_stream(ctx, request).await)
    }

    async fn events_subscribe(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        self.observe(ctx);
        Ok(self.handle_subscribe(ctx, request).await)
    }

    async fn events_unsubscribe(
        &self,
        ctx: &PushRelaySessionContext,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        self.observe(ctx);
        Ok(self.handle_unsubscribe(ctx, &request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(
        capabilities: Value,
        channels: bool,
        resource_subscribe: bool,
        catalogue: Vec<Value>,
    ) -> lr_config::UpstreamCapabilitySnapshot {
        lr_config::UpstreamCapabilitySnapshot {
            fingerprint: "sha256:test".to_string(),
            protocol_version: "2025-11-25".to_string(),
            capabilities,
            push: lr_config::UpstreamPushSummary {
                events_modes: Default::default(),
                channels,
                resource_subscribe,
            },
            event_catalogue: catalogue,
            observed_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn permission_relay_needs_a_channel_server_that_declares_an_object() {
        let declared =
            json!({"experimental": {"claude/channel": {}, "claude/channel/permission": {}}});
        assert!(offers_permission_relay(&snapshot(
            declared.clone(),
            true,
            false,
            vec![]
        )));
        // Not a channel server: the capability alone means nothing
        assert!(!offers_permission_relay(&snapshot(
            declared,
            false,
            false,
            vec![]
        )));
        // `false` opts out, as does leaving it out
        for capabilities in [
            json!({"experimental": {"claude/channel": {}, "claude/channel/permission": false}}),
            json!({"experimental": {"claude/channel": {}}}),
            json!({}),
        ] {
            assert!(!offers_permission_relay(&snapshot(
                capabilities,
                true,
                false,
                vec![]
            )));
        }
    }

    #[test]
    fn resource_event_needs_subscriptions_and_yields_to_an_upstream_event_of_that_name() {
        assert!(offers_resource_updates(&snapshot(
            json!({}),
            false,
            true,
            vec![]
        )));
        assert!(!offers_resource_updates(&snapshot(
            json!({}),
            false,
            false,
            vec![]
        )));
        assert!(offers_resource_updates(&snapshot(
            json!({}),
            false,
            true,
            vec![json!({"name": "message.received"})]
        )));
        assert!(!offers_resource_updates(&snapshot(
            json!({}),
            false,
            true,
            vec![json!({"name": RESOURCE_EVENT_NAME, "delivery": ["poll"]})]
        )));
    }

    fn entry(is_resource: bool) -> CatalogueEntry {
        CatalogueEntry {
            qualified_name: "srv__x".to_string(),
            server_id: "srv".to_string(),
            server_slug: "srv".to_string(),
            server_name: "Srv".to_string(),
            upstream_name: "x".to_string(),
            descriptor: Value::Null,
            modes: Vec::new(),
            is_channel: false,
            is_resource,
            permission: PushPermission::Allow,
        }
    }

    #[test]
    fn resource_arguments_are_nothing_or_one_uri() {
        let args = |value: Value| value.as_object().unwrap().clone();
        let resource = entry(true);
        assert!(resource.check_arguments(&Map::new()).is_ok());
        assert!(resource
            .check_arguments(&args(json!({"uri": "file:///a"})))
            .is_ok());
        for bad in [
            json!({"uri": 5}),
            json!({"path": "file:///a"}),
            json!({"uri": "file:///a", "extra": true}),
        ] {
            assert!(
                resource.check_arguments(&args(bad.clone())).is_err(),
                "{bad}"
            );
        }
        // Other event types keep whatever arguments their server defines
        assert!(entry(false)
            .check_arguments(&args(json!({"anything": [1, 2]})))
            .is_ok());
        // but not without those it requires
        let mut needy = entry(false);
        needy.descriptor = json!({"inputSchema": {"type": "object", "required": ["repo"]}});
        assert!(needy.check_arguments(&Map::new()).is_err());
        assert!(needy.check_arguments(&args(json!({"repo": "a/b"}))).is_ok());

        let descriptor = resource_descriptor();
        assert_eq!(descriptor["name"], RESOURCE_EVENT_NAME);
        assert_eq!(
            descriptor["inputSchema"]["properties"]["uri"]["type"],
            "string"
        );
        assert_eq!(
            canonical_json(&Value::Object(resource_arguments("file:///a"))),
            r#"{"uri":"file:///a"}"#
        );
    }
}
