//! Servers that do not run once per client session.
//!
//! Two settings of an MCP server lead here: *share one connection*
//! ([`McpServerConfig::share_connection`]) and *sleep until used*
//! ([`McpServerConfig::sleep_after_minutes`]).
//!
//! A session still gets a [`Transport`] of its own. It is a [`Lease`] on an
//! [`Upstream`], which has at most one process or connection and starts it on
//! demand. The upstream does the MCP handshake itself. What a server answered
//! to it, and the lists of what it offers, are in the server's [`Catalog`]:
//! sessions read them while the server sleeps.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use dashmap::DashMap;
use futures_util::stream::{Stream, StreamExt};
use lr_config::{McpServerConfig, McpTransportType};
use lr_types::{AppError, AppResult};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{NotificationCallback, RequestCallback, RpcStream, Transport, WireIds};
use crate::protocol::{
    meta_keys, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    ProtocolRevision, StreamingChunk, MCP_PROTOCOL_VERSION, MCP_PROTOCOL_VERSION_STATELESS,
    METHOD_NOT_FOUND,
};

/// A server that ignores `server/discover` is taken for a legacy one after
/// this long, as in the gateway.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);

/// A shared server that does not sleep stops this long after the last client
/// left, so clients that come and go do not start it again each time.
const LINGER: Duration = Duration::from_secs(5 * 60);

/// The lists are read again after this long even if the server was not used:
/// it may have been updated.
const CATALOG_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Pages of one list. A server that never ends one must not keep us reading.
const MAX_PAGES: usize = 100;

/// Lists answered while the server sleeps, the capability that says the
/// server has them, and what announces a change.
const LISTS: [(&str, &str, &str); 5] = [
    ("tools/list", "tools", "notifications/tools/list_changed"),
    (
        "resources/list",
        "resources",
        "notifications/resources/list_changed",
    ),
    (
        "resources/templates/list",
        "resources",
        "notifications/resources/list_changed",
    ),
    (
        "prompts/list",
        "prompts",
        "notifications/prompts/list_changed",
    ),
    ("events/list", "events", "notifications/events/list_changed"),
];

type Connecting = Pin<Box<dyn Future<Output = AppResult<Arc<dyn Transport>>> + Send>>;

/// Starts the server's process or opens its connection.
pub(crate) type Connector = Arc<dyn Fn() -> Connecting + Send + Sync>;

/// How a server answered the handshake.
#[derive(Debug, Clone)]
struct Handshake {
    revision: ProtocolRevision,
    /// The result of `server/discover` or `initialize`, by revision.
    result: Value,
}

impl Handshake {
    fn offers(&self, capability: &str) -> bool {
        let Some(all) = self.result.get("capabilities") else {
            return false;
        };
        if capability == "events" {
            // Said in more than one place.
            return serde_json::from_value::<crate::gateway::types::ServerCapabilities>(
                all.clone(),
            )
            .is_ok_and(|all| all.has_events());
        }
        all.get(capability).is_some_and(|value| !value.is_null())
    }
}

/// One page of a list, or that the server has no such list.
type Page = Result<Value, JsonRpcError>;

#[derive(Debug, Default, Clone)]
struct CachedList {
    /// Each page under the cursor it is asked for with.
    pages: Vec<(Option<String>, Page)>,
    /// The server said that it changed.
    outdated: bool,
}

/// What a server offers, as it last said.
#[derive(Default)]
struct Catalog {
    handshake: RwLock<Option<Arc<Handshake>>>,
    lists: RwLock<HashMap<&'static str, CachedList>>,
    /// When all lists were last read.
    read_at: RwLock<Option<Instant>>,
    /// Why the last start failed.
    failed: RwLock<Option<String>>,
    /// Everyone to tell about changes.
    upstreams: Mutex<Vec<Weak<Upstream>>>,
}

impl Catalog {
    fn handshake(&self) -> Option<Arc<Handshake>> {
        self.handshake.read().clone()
    }

    fn page(&self, method: &str, cursor: &Option<String>, outdated_too: bool) -> Option<Page> {
        let lists = self.lists.read();
        let list = lists
            .get(method)
            .filter(|list| outdated_too || !list.outdated)?;
        let page = list.pages.iter().find(|(at, _)| at == cursor)?;
        Some(page.1.clone())
    }

    /// Returns whether a list known before is different now.
    fn store(&self, method: &'static str, pages: Vec<(Option<String>, Page)>) -> bool {
        let list = CachedList {
            pages,
            outdated: false,
        };
        let before = self.lists.write().insert(method, list.clone());
        before.is_some_and(|before| !same_pages(&before.pages, &list.pages))
    }

    fn outdate(&self, notification: &str) {
        let mut lists = self.lists.write();
        for (method, _, changed) in LISTS {
            if changed == notification {
                if let Some(list) = lists.get_mut(method) {
                    list.outdated = true;
                }
            }
        }
    }

    fn has_outdated(&self) -> bool {
        self.lists.read().values().any(|list| list.outdated)
    }

    /// Whether clients can be served from it while the server sleeps.
    fn is_ready(&self) -> bool {
        let Some(handshake) = self.handshake() else {
            return false;
        };
        self.failed.read().is_none()
            && self
                .read_at
                .read()
                .is_some_and(|at| at.elapsed() < CATALOG_AGE)
            && (!handshake.offers("tools") || self.page("tools/list", &None, true).is_some())
    }

    fn announce(&self, notification: &str, except: Option<&Arc<Upstream>>) {
        let upstreams: Vec<Arc<Upstream>> = {
            let mut upstreams = self.upstreams.lock();
            upstreams.retain(|upstream| upstream.strong_count() > 0);
            upstreams.iter().filter_map(Weak::upgrade).collect()
        };
        for upstream in upstreams {
            if except.is_some_and(|except| Arc::ptr_eq(except, &upstream)) {
                continue;
            }
            upstream.broadcast(JsonRpcNotification::new(notification.to_string(), None));
        }
    }
}

fn same_pages(a: &[(Option<String>, Page)], b: &[(Option<String>, Page)]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| match (&a.1, &b.1) {
            // Cursors and metadata can differ each time.
            (Ok(a), Ok(b)) => entries(a) == entries(b),
            (Err(_), Err(_)) => true,
            _ => false,
        })
}

/// The entries of one page, whatever the list calls them.
fn entries(page: &Value) -> Vec<&Value> {
    [
        "tools",
        "resources",
        "resourceTemplates",
        "prompts",
        "events",
    ]
    .iter()
    .filter_map(|name| page.get(name))
    .collect()
}

/// The running process or connection of an upstream.
struct Live {
    transport: Arc<dyn Transport>,
    handshake: Arc<Handshake>,
    /// The capabilities it was told the client has.
    declared: Value,
    uses: AtomicUsize,
    tool_calls: AtomicUsize,
    last_used: Mutex<Instant>,
    /// Replaced, stopped or broken: it ends when nothing uses it.
    retired: AtomicBool,
    closed: AtomicBool,
    /// Its lists were read since it started.
    reviewed: AtomicBool,
    changed: Notify,
}

impl Live {
    /// Call it only once nothing can find this any more.
    fn retire(self: &Arc<Self>) {
        self.retired.store(true, Ordering::SeqCst);
        self.changed.notify_one();
        if self.uses.load(Ordering::SeqCst) == 0 {
            self.close();
        }
    }

    fn is_retired(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
    }

    fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // Without a runtime, dropping it ends it.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let transport = self.transport.clone();
            runtime.spawn(async move {
                if let Err(e) = transport.close().await {
                    tracing::debug!("Closing an MCP connection failed: {e}");
                }
            });
        }
    }
}

/// Keeps a [`Live`] running.
struct InUse {
    live: Arc<Live>,
    /// Our own upkeep does not put off the next sleep.
    counts: bool,
}

impl InUse {
    fn new(live: &Arc<Live>, counts: bool) -> Self {
        live.uses.fetch_add(1, Ordering::SeqCst);
        Self {
            live: live.clone(),
            counts,
        }
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        if self.counts {
            *self.live.last_used.lock() = Instant::now();
        }
        if self.live.uses.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.live.changed.notify_one();
            if self.live.is_retired() {
                self.live.close();
            }
        }
    }
}

struct RunningToolCall<'a>(&'a AtomicUsize);

impl<'a> RunningToolCall<'a> {
    fn start(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for RunningToolCall<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a session wants to hear from the server.
#[derive(Default)]
struct Listener {
    notification: Option<NotificationCallback>,
    request: Option<RequestCallback>,
}

/// A server as one or all sessions use it.
struct Upstream {
    name: String,
    shared: bool,
    /// Stop after this long without use. `None`: run while sessions use it.
    sleep_after: Option<Duration>,
    linger: Duration,
    catalog: Arc<Catalog>,
    current: RwLock<Option<Arc<Live>>>,
    /// Held while starting, so that it is started once.
    starting: tokio::sync::Mutex<()>,
    /// Its settings no longer apply. It does not start again.
    ended: AtomicBool,
    listeners: RwLock<HashMap<u64, Listener>>,
    next_id: AtomicU64,
    /// Whose request a progress token belongs to, and what it is called there.
    progress: Mutex<HashMap<String, (u64, Value)>>,
    /// Who subscribed to a resource.
    subscribers: Mutex<HashMap<String, HashSet<u64>>>,
    log_level: Mutex<Option<Value>>,
}

impl Upstream {
    fn new(
        config: &McpServerConfig,
        catalog: Arc<Catalog>,
        sleep_after: Option<Duration>,
        linger: Duration,
    ) -> Arc<Self> {
        let upstream = Arc::new(Self {
            name: config.name.clone(),
            shared: config.share_connection,
            sleep_after,
            linger,
            catalog: catalog.clone(),
            current: RwLock::new(None),
            starting: tokio::sync::Mutex::new(()),
            ended: AtomicBool::new(false),
            listeners: RwLock::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            progress: Mutex::new(HashMap::new()),
            subscribers: Mutex::new(HashMap::new()),
            log_level: Mutex::new(None),
        });
        catalog.upstreams.lock().push(Arc::downgrade(&upstream));
        upstream
    }

    fn sleeps(&self) -> bool {
        self.sleep_after.is_some()
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Use the running server, if it runs.
    fn running(&self, counts: bool) -> Option<InUse> {
        // Counted before the lock is released: see `stop_if_unused`.
        let current = self.current.read();
        current.as_ref().map(|live| InUse::new(live, counts))
    }

    async fn healthy(&self) -> Option<InUse> {
        let used = self.running(true)?;
        if used.live.transport.is_healthy().await {
            return Some(used);
        }
        self.retire(&used.live);
        None
    }

    /// Use the server, starting it first if it does not run.
    async fn acquire(
        self: &Arc<Self>,
        connector: &Connector,
        initialize: &Value,
    ) -> AppResult<InUse> {
        if let Some(used) = self.healthy().await {
            return Ok(used);
        }
        // Aside: a client that stops waiting must not waste a slow start.
        let upstream = self.clone();
        let connector = connector.clone();
        let initialize = initialize.clone();
        tokio::spawn(async move { upstream.start(connector, initialize).await })
            .await
            .map_err(|e| AppError::Mcp(format!("Starting the MCP server was interrupted: {e}")))?
    }

    async fn start(self: Arc<Self>, connector: Connector, initialize: Value) -> AppResult<InUse> {
        let _starting = self.starting.lock().await;
        // Someone else may have started it meanwhile.
        if let Some(used) = self.healthy().await {
            return Ok(used);
        }
        if self.ended.load(Ordering::SeqCst) {
            return Err(AppError::McpSessionExpired);
        }
        let started = Instant::now();
        let result = self.connect(&connector, &initialize).await;
        *self.catalog.failed.write() = result.as_ref().err().map(ToString::to_string);
        let live = result?;
        tracing::info!(
            "MCP server {} started in {:?}",
            self.name,
            started.elapsed()
        );
        let used = InUse::new(&live, true);
        {
            let mut current = self.current.write();
            if !self.ended.load(Ordering::SeqCst) {
                *current = Some(live.clone());
                drop(current);
                tokio::spawn(Self::watch(Arc::downgrade(&self), live));
                return Ok(used);
            }
        }
        live.retire();
        Err(AppError::McpSessionExpired)
    }

    async fn connect(
        self: &Arc<Self>,
        connector: &Connector,
        initialize: &Value,
    ) -> AppResult<Arc<Live>> {
        let transport = connector().await?;
        let upstream = Arc::downgrade(self);
        transport.set_notification_callback(Arc::new(move |notification| {
            if let Some(upstream) = upstream.upgrade() {
                upstream.dispatch(notification);
            }
        }));
        let upstream = Arc::downgrade(self);
        transport.set_request_callback(Arc::new(move |request| {
            let callback = upstream.upgrade().and_then(|up| up.request_callback());
            match callback {
                Some(callback) => callback(request),
                None => Box::pin(async move { answer_without_client(request) }),
            }
        }));

        let known = self.catalog.handshake().map(|known| known.revision);
        let handshake = match shake_hands(transport.as_ref(), known, initialize).await {
            Ok(handshake) => Arc::new(handshake),
            Err(e) => {
                let _ = transport.close().await;
                return Err(e);
            }
        };
        transport.set_protocol_revision(handshake.revision);
        let level = self.log_level.lock().clone();
        if let Some(level) = level.filter(|_| handshake.offers("logging")) {
            let request = JsonRpcRequest::new(
                Some(json!("_level")),
                "logging/setLevel".into(),
                Some(level),
            );
            if let Err(e) = transport.send_request(request).await {
                tracing::debug!("{} did not take the log level: {e}", self.name);
            }
        }
        *self.catalog.handshake.write() = Some(handshake.clone());
        Ok(Arc::new(Live {
            transport,
            handshake,
            declared: initialize.get("capabilities").cloned().unwrap_or_default(),
            uses: AtomicUsize::new(0),
            tool_calls: AtomicUsize::new(0),
            last_used: Mutex::new(Instant::now()),
            retired: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            reviewed: AtomicBool::new(false),
            changed: Notify::new(),
        }))
    }

    /// Requests from now on get a new one. Those running on it may finish.
    fn retire(&self, live: &Arc<Live>) {
        {
            let mut current = self.current.write();
            if !current.as_ref().is_some_and(|now| Arc::ptr_eq(now, live)) {
                return;
            }
            *current = None;
        }
        live.retire();
    }

    fn stop_if_unused(&self, live: &Arc<Live>) -> bool {
        {
            let mut current = self.current.write();
            if !current.as_ref().is_some_and(|now| Arc::ptr_eq(now, live)) {
                return true;
            }
            if live.uses.load(Ordering::SeqCst) > 0 {
                return false;
            }
            *current = None;
        }
        tracing::info!("MCP server {} is not used and stops", self.name);
        live.retire();
        true
    }

    /// Never start again, and stop once nothing uses it.
    fn end(&self) {
        let live = {
            let mut current = self.current.write();
            self.ended.store(true, Ordering::SeqCst);
            current.take()
        };
        if let Some(live) = live {
            live.retire();
        }
    }

    /// Stop the server once it is not used.
    async fn watch(upstream: Weak<Self>, live: Arc<Live>) {
        while !live.is_retired() {
            let Some(up) = upstream.upgrade() else {
                live.retire();
                return;
            };
            let used = live.uses.load(Ordering::SeqCst) > 0;
            let reviewed = live.reviewed.load(Ordering::SeqCst);
            if !used && up.sleeps() && (!reviewed || up.catalog.has_outdated()) {
                up.review(&live).await;
                continue;
            }
            let wanted = !up.sleeps() && !up.listeners.read().is_empty();
            if used || wanted {
                drop(up);
                live.changed.notified().await;
                continue;
            }
            let at = *live.last_used.lock() + up.sleep_after.unwrap_or(up.linger);
            if Instant::now() >= at {
                if up.stop_if_unused(&live) {
                    return;
                }
                continue;
            }
            drop(up);
            tokio::select! {
                _ = tokio::time::sleep_until(at) => {}
                _ = live.changed.notified() => {}
            }
        }
    }

    /// Read the lists again, and tell clients which changed.
    async fn review(self: &Arc<Self>, live: &Arc<Live>) {
        let _used = InUse::new(live, false);
        live.reviewed.store(true, Ordering::SeqCst);
        let mut complete = true;
        for (method, capability, changed) in LISTS {
            let known = {
                let mut lists = self.catalog.lists.write();
                let list = lists.get_mut(method);
                // Once: one that cannot be read must not be read for ever.
                list.map(|list| list.outdated = false).is_some()
            };
            if !known && !live.handshake.offers(capability) {
                continue;
            }
            match read_list(live, method, None).await {
                Ok(Ok(pages)) => {
                    if self.catalog.store(method, pages) {
                        tracing::info!("MCP server {}: {method} changed", self.name);
                        self.catalog.announce(changed, None);
                    }
                }
                Ok(Err(e)) => tracing::warn!("{}: {method} refused: {}", self.name, e.message),
                Err(e) => {
                    complete = false;
                    tracing::warn!("{}: {method} failed: {e}", self.name);
                }
            }
        }
        if complete {
            *self.catalog.read_at.write() = Some(Instant::now());
        }
    }

    fn broadcast(&self, notification: JsonRpcNotification) {
        let callbacks: Vec<NotificationCallback> = {
            let listeners = self.listeners.read();
            let callbacks = listeners.values().filter_map(|l| l.notification.clone());
            callbacks.collect()
        };
        for callback in callbacks {
            callback(notification.clone());
        }
    }

    /// A notification from the server.
    fn dispatch(&self, mut notification: JsonRpcNotification) {
        if notification.method == "notifications/progress" {
            let params = notification.params.as_mut().and_then(Value::as_object_mut);
            let Some(token) = params.and_then(|params| params.get_mut("progressToken")) else {
                return;
            };
            let owner = self.progress.lock().get(&token.to_string()).cloned();
            let Some((lease, original)) = owner else {
                return;
            };
            *token = original;
            let callback = self
                .listeners
                .read()
                .get(&lease)
                .and_then(|listener| listener.notification.clone());
            if let Some(callback) = callback {
                callback(notification);
            }
            return;
        }
        self.catalog.outdate(&notification.method);
        self.broadcast(notification);
    }

    /// Who answers the server's requests. With several clients nobody does.
    fn request_callback(&self) -> Option<RequestCallback> {
        if self.shared {
            return None;
        }
        let listeners = self.listeners.read();
        listeners.values().find_map(|l| l.request.clone())
    }

    /// Give the progress of a request a name of its own: two clients may use
    /// the same.
    fn route_progress(
        self: &Arc<Self>,
        lease: u64,
        request: &mut JsonRpcRequest,
    ) -> Option<ProgressRoute> {
        let token = request
            .params
            .as_mut()?
            .get_mut("_meta")?
            .get_mut("progressToken")?;
        let wire = json!(format!("lr-{}", self.next_id()));
        let key = wire.to_string();
        let original = std::mem::replace(token, wire);
        self.progress.lock().insert(key.clone(), (lease, original));
        Some(ProgressRoute {
            upstream: self.clone(),
            key,
        })
    }

    /// Returns whether nobody else is subscribed.
    fn unsubscribe(&self, lease: u64, uri: &str) -> bool {
        let mut subscribers = self.subscribers.lock();
        let Some(leases) = subscribers.get_mut(uri) else {
            return true;
        };
        leases.remove(&lease);
        let last = leases.is_empty();
        if last {
            subscribers.remove(uri);
        }
        last
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        if let Some(live) = self.current.write().take() {
            live.retire();
        }
    }
}

struct ProgressRoute {
    upstream: Arc<Upstream>,
    key: String,
}

impl Drop for ProgressRoute {
    fn drop(&mut self) {
        self.upstream.progress.lock().remove(&self.key);
    }
}

/// The answer to a request of the server that no client can be asked for.
fn answer_without_client(request: JsonRpcRequest) -> JsonRpcResponse {
    let id = request.id.unwrap_or(Value::Null);
    if request.method == "ping" {
        return JsonRpcResponse::success(id, json!({}));
    }
    JsonRpcResponse::error(id, JsonRpcError::method_not_found(request.method))
}

fn stateless_meta() -> Value {
    json!({
        meta_keys::PROTOCOL_VERSION: MCP_PROTOCOL_VERSION_STATELESS,
        meta_keys::CLIENT_CAPABILITIES: {},
        meta_keys::CLIENT_INFO: client_info(),
    })
}

fn client_info() -> Value {
    json!({ "name": "LocalRouter MCP Gateway", "version": env!("CARGO_PKG_VERSION") })
}

/// What an upstream says to `initialize` when no client asked yet.
fn default_initialize() -> Value {
    let mut capabilities = json!({});
    crate::protocol::declare_events_extension(&mut capabilities);
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": capabilities,
        "clientInfo": client_info(),
    })
}

/// The revision of 2026-07-28 if the server has it, else `initialize`. What
/// it did last time is tried first.
async fn shake_hands(
    transport: &dyn Transport,
    known: Option<ProtocolRevision>,
    params: &Value,
) -> AppResult<Handshake> {
    let legacy_first = known.is_some_and(|revision| !revision.is_stateless());
    if !legacy_first {
        if let Some(handshake) = discover(transport).await {
            return Ok(handshake);
        }
    }
    let request = JsonRpcRequest::new(
        Some(json!("_initialize")),
        "initialize".into(),
        Some(params.clone()),
    );
    let response = transport.send_request(request).await?;
    if let Some(error) = response.error {
        if legacy_first {
            if let Some(handshake) = discover(transport).await {
                return Ok(handshake);
            }
        }
        return Err(AppError::Mcp(format!(
            "initialize rejected: {}",
            serde_json::to_string(&error).unwrap_or_default()
        )));
    }
    let initialized =
        JsonRpcRequest::new(None, "notifications/initialized".into(), Some(json!({})));
    transport.send_request(initialized).await?;
    Ok(Handshake {
        revision: ProtocolRevision::V2025_11_25,
        result: response.result.unwrap_or_default(),
    })
}

async fn discover(transport: &dyn Transport) -> Option<Handshake> {
    let request = JsonRpcRequest::new(
        Some(json!("_discover")),
        "server/discover".into(),
        Some(json!({ "_meta": stateless_meta() })),
    );
    let answer = tokio::time::timeout(DISCOVER_TIMEOUT, transport.send_request(request));
    let result = answer.await.ok()?.ok()?.result?;
    let versions = result
        .get("protocolVersions")
        .or_else(|| result.get("supportedVersions"))?
        .as_array()?;
    versions
        .iter()
        .any(|version| version.as_str() == Some(MCP_PROTOCOL_VERSION_STATELESS))
        .then_some(Handshake {
            revision: ProtocolRevision::V2026_07_28,
            result,
        })
}

/// All pages of a list. The inner error is the server's refusal.
async fn read_list(
    live: &Live,
    method: &'static str,
    meta: Option<Value>,
) -> AppResult<Result<Vec<(Option<String>, Page)>, JsonRpcError>> {
    let meta = meta.or_else(|| live.handshake.revision.is_stateless().then(stateless_meta));
    let mut pages: Vec<(Option<String>, Page)> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut params = serde_json::Map::new();
        if let Some(cursor) = &cursor {
            params.insert("cursor".into(), json!(cursor));
        }
        if let Some(meta) = &meta {
            params.insert("_meta".into(), meta.clone());
        }
        let params = (!params.is_empty()).then_some(Value::Object(params));
        let mut request = JsonRpcRequest::new(Some(json!("_list")), method.into(), params);
        crate::protocol::declare_events_on_request(&mut request);
        let response = live.transport.send_request(request).await?;
        if let Some(error) = response.error {
            if error.code != METHOD_NOT_FOUND || !pages.is_empty() {
                return Ok(Err(error));
            }
            return Ok(Ok(vec![(None, Err(error))]));
        }
        let result = response.result.unwrap_or_default();
        let next = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        pages.push((cursor, Ok(result)));
        let repeats = pages.iter().any(|(at, _)| *at == next);
        if next.is_none() || repeats || pages.len() >= MAX_PAGES {
            return Ok(Ok(pages));
        }
        cursor = next;
    }
}

/// A session's use of a server.
pub(crate) struct Lease {
    id: u64,
    upstream: Arc<Upstream>,
    connector: Connector,
    transport: McpTransportType,
    /// What this session says to `initialize`.
    initialize: Mutex<Value>,
    /// What the session was told. Its requests are written for it.
    revision: Mutex<Option<ProtocolRevision>>,
    /// The server must run while the lease exists: it is expected to speak up
    /// by itself.
    awake: bool,
    /// What keeps the server running between requests: subscribed resources
    /// by URI, and the whole lease (the empty name) if it is `awake`.
    held: Mutex<HashMap<String, InUse>>,
    calls: WireIds,
    closing: CancellationToken,
}

impl Lease {
    fn new(
        upstream: Arc<Upstream>,
        connector: Connector,
        transport: McpTransportType,
        awake: bool,
    ) -> Self {
        let id = upstream.next_id();
        upstream.listeners.write().insert(id, Listener::default());
        Self {
            id,
            upstream,
            connector,
            transport,
            initialize: Mutex::new(default_initialize()),
            revision: Mutex::new(None),
            awake,
            held: Mutex::new(HashMap::new()),
            calls: WireIds::default(),
            closing: CancellationToken::new(),
        }
    }

    async fn acquire(&self) -> AppResult<InUse> {
        let initialize = self.initialize.lock().clone();
        let used = self.upstream.acquire(&self.connector, &initialize).await?;
        let expected = *self.revision.lock();
        if expected.is_some_and(|revision| revision != used.live.handshake.revision) {
            // It was updated while it slept. The gateway connects again.
            return Err(AppError::McpSessionExpired);
        }
        if self.awake && !self.closing.is_cancelled() {
            let mut held = self.held.lock();
            held.entry(String::new())
                .or_insert_with(|| InUse::new(&used.live, true));
        }
        Ok(used)
    }

    async fn handshake(&self) -> AppResult<Arc<Handshake>> {
        if self.upstream.sleeps() && !self.awake {
            if let Some(handshake) = self.upstream.catalog.handshake() {
                return Ok(handshake);
            }
        }
        Ok(self.acquire().await?.live.handshake.clone())
    }

    async fn answer_discover(&self, id: Value) -> AppResult<JsonRpcResponse> {
        let handshake = self.handshake().await?;
        if !handshake.revision.is_stateless() {
            let error = JsonRpcError::method_not_found("server/discover");
            return Ok(JsonRpcResponse::error(id, error));
        }
        *self.revision.lock() = Some(handshake.revision);
        Ok(JsonRpcResponse::success(id, handshake.result.clone()))
    }

    async fn answer_initialize(&self, request: JsonRpcRequest) -> AppResult<JsonRpcResponse> {
        let mut params = request.params.unwrap_or_else(default_initialize);
        if self.upstream.shared {
            // Which client would it ask?
            if let Some(all) = params
                .get_mut("capabilities")
                .and_then(Value::as_object_mut)
            {
                all.retain(|name, _| name == "extensions" || name == "experimental");
            }
            if let Some(params) = params.as_object_mut() {
                params.insert("clientInfo".into(), client_info());
            }
        } else if let Some(running) = self.upstream.running(false) {
            // Started before the client said what it can do.
            let declared = params.get("capabilities").cloned().unwrap_or_default();
            if running.live.declared != declared {
                self.upstream.retire(&running.live);
            }
        }
        *self.initialize.lock() = params;
        let id = request.id.unwrap_or(Value::Null);
        let handshake = self.handshake().await?;
        if handshake.revision.is_stateless() {
            let error = JsonRpcError::method_not_found("initialize");
            return Ok(JsonRpcResponse::error(id, error));
        }
        *self.revision.lock() = Some(handshake.revision);
        Ok(JsonRpcResponse::success(id, handshake.result.clone()))
    }

    /// A list of a server that sleeps. `None` when the request is not one
    /// the catalog can answer.
    async fn answer_list(&self, request: &JsonRpcRequest) -> Option<AppResult<JsonRpcResponse>> {
        if !self.upstream.sleeps() {
            return None;
        }
        let (method, _, changed) = LISTS
            .into_iter()
            .find(|(method, _, _)| *method == request.method)?;
        let params = request.params.as_ref().and_then(Value::as_object);
        let only_known = params.is_none_or(|params| {
            params
                .iter()
                .all(|(key, value)| key == "_meta" || (key == "cursor" && value.is_string()))
        });
        if !only_known {
            return None;
        }
        let cursor = params
            .and_then(|params| params.get("cursor"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let id = request.id.clone().unwrap_or(Value::Null);
        let answer = |page: Page| match page {
            Ok(result) => JsonRpcResponse::success(id.clone(), result),
            Err(error) => JsonRpcResponse::error(id.clone(), error),
        };
        let catalog = &self.upstream.catalog;
        // An outdated list is no reason to wake it: it is read before the
        // server sleeps.
        let asleep = self.upstream.running(false).is_none();
        if let Some(page) = catalog.page(method, &cursor, asleep) {
            return Some(Ok(answer(page)));
        }
        let used = match self.acquire().await {
            Ok(used) => used,
            Err(e) => return Some(Err(e)),
        };
        let meta = params.and_then(|params| params.get("_meta")).cloned();
        match read_list(&used.live, method, meta).await {
            Err(e) => {
                self.failed(&used.live, &e);
                Some(Err(e))
            }
            Ok(Err(error)) => Some(Ok(answer(Err(error)))),
            Ok(Ok(pages)) => {
                if catalog.store(method, pages) {
                    catalog.announce(changed, Some(&self.upstream));
                }
                // A cursor of before the list changed is for the server.
                catalog
                    .page(method, &cursor, true)
                    .map(|page| Ok(answer(page)))
            }
        }
    }

    /// Stop using a server that failed. One that works on a tool call may
    /// answer nothing else meanwhile, which is no reason to end that call.
    fn failed(&self, live: &Arc<Live>, error: &AppError) {
        let busy = matches!(error, AppError::McpRequestTimeout(_))
            && live.tool_calls.load(Ordering::SeqCst) > 0;
        if !busy {
            self.upstream.retire(live);
        }
    }

    async fn forward(
        &self,
        mut request: JsonRpcRequest,
        used: &InUse,
    ) -> AppResult<JsonRpcResponse> {
        let original = request.id.take().unwrap_or(Value::Null);
        // Two clients may use the same id.
        let wire = json!(format!("lr-{}-{}", self.id, self.upstream.next_id()));
        request.id = Some(wire.clone());
        let live = &used.live;
        let result = {
            let _call = self.calls.register(&original, wire.clone());
            let _progress = self.upstream.route_progress(self.id, &mut request);
            let _running =
                (request.method == "tools/call").then(|| RunningToolCall::start(&live.tool_calls));
            tokio::select! {
                result = live.transport.send_request(request) => result,
                _ = self.closing.cancelled() => {
                    let cancel = JsonRpcRequest::new(
                        None,
                        "notifications/cancelled".into(),
                        Some(json!({ "requestId": wire, "reason": "The client left" })),
                    );
                    let _ = live.transport.send_request(cancel).await;
                    return Err(closed());
                }
            }
        };
        match result {
            Ok(mut response) => {
                response.id = original;
                Ok(response)
            }
            Err(e) => {
                self.failed(live, &e);
                Err(e)
            }
        }
    }

    async fn notify(&self, mut request: JsonRpcRequest) -> AppResult<JsonRpcResponse> {
        let sent = JsonRpcResponse::success(Value::Null, Value::Null);
        match request.method.as_str() {
            // The upstream did this itself.
            "notifications/initialized" => return Ok(sent),
            "notifications/roots/list_changed" if self.upstream.shared => return Ok(sent),
            _ => {}
        }
        let Some(used) = self.upstream.running(false) else {
            return Ok(sent);
        };
        if request.method == "notifications/cancelled" {
            let before = request.params.clone();
            self.calls.translate_cancel(&mut request);
            // Not one of ours that runs: it could name another client's.
            if request.params == before {
                return Ok(sent);
            }
        }
        used.live.transport.send_request(request).await
    }

    fn uri(request: &JsonRpcRequest) -> Option<String> {
        let uri = request.params.as_ref()?.get("uri")?.as_str()?;
        Some(uri.to_string())
    }

    fn release(&self) {
        if self.closing.is_cancelled() {
            return;
        }
        self.closing.cancel();
        let held = std::mem::take(&mut *self.held.lock());
        self.upstream.listeners.write().remove(&self.id);
        if !self.upstream.shared {
            drop(held);
            self.upstream.end();
            return;
        }
        for (uri, used) in held {
            if uri.is_empty() || !self.upstream.unsubscribe(self.id, &uri) {
                continue;
            }
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                continue;
            };
            runtime.spawn(async move {
                let request = JsonRpcRequest::new(
                    Some(json!("_unsubscribe")),
                    "resources/unsubscribe".into(),
                    Some(json!({ "uri": uri })),
                );
                let _ = used.live.transport.send_request(request).await;
            });
        }
        // The last one starts the time until it stops.
        drop(self.upstream.running(true));
    }
}

fn closed() -> AppError {
    AppError::Mcp("Transport is closed".to_string())
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.release();
    }
}

#[async_trait]
impl Transport for Lease {
    async fn send_request(&self, request: JsonRpcRequest) -> AppResult<JsonRpcResponse> {
        if self.closing.is_cancelled() {
            return Err(closed());
        }
        let Some(id) = request.id.clone() else {
            return self.notify(request).await;
        };
        match request.method.as_str() {
            "server/discover" => return self.answer_discover(id).await,
            "initialize" => return self.answer_initialize(request).await,
            "ping" if self.upstream.running(false).is_none() => {
                return Ok(JsonRpcResponse::success(id, json!({})));
            }
            "logging/setLevel" => {
                *self.upstream.log_level.lock() = request.params.clone();
                let Some(used) = self.upstream.running(false) else {
                    return Ok(JsonRpcResponse::success(id, json!({})));
                };
                return self.forward(request, &used).await;
            }
            "resources/subscribe" => {
                let uri = Self::uri(&request);
                let used = self.acquire().await?;
                let response = self.forward(request, &used).await?;
                if let Some(uri) = uri.filter(|_| response.error.is_none()) {
                    let mut subscribers = self.upstream.subscribers.lock();
                    subscribers.entry(uri.clone()).or_default().insert(self.id);
                    self.held.lock().insert(uri, used);
                }
                return Ok(response);
            }
            "resources/unsubscribe" => {
                let uri = Self::uri(&request).unwrap_or_default();
                let held = self.held.lock().remove(&uri);
                let last = self.upstream.unsubscribe(self.id, &uri);
                let Some(used) = held.filter(|used| last && !used.live.is_retired()) else {
                    return Ok(JsonRpcResponse::success(id, json!({})));
                };
                return self.forward(request, &used).await;
            }
            _ => {}
        }
        if let Some(answer) = self.answer_list(&request).await {
            return answer;
        }
        let used = self.acquire().await?;
        self.forward(request, &used).await
    }

    async fn stream_request(
        &self,
        mut request: JsonRpcRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<StreamingChunk>> + Send>>> {
        if self.closing.is_cancelled() {
            return Err(closed());
        }
        let used = self.acquire().await?;
        let progress = self.upstream.route_progress(self.id, &mut request);
        let stream = match used.live.transport.stream_request(request).await {
            Ok(stream) => stream,
            Err(e) => {
                self.failed(&used.live, &e);
                return Err(e);
            }
        };
        let upstream = self.upstream.clone();
        Ok(Box::pin(stream.inspect(move |chunk| {
            let _ = &progress;
            if chunk.is_err() {
                upstream.retire(&used.live);
            }
        })))
    }

    fn supports_streaming(&self) -> bool {
        #[allow(deprecated)]
        let http = matches!(
            self.transport,
            McpTransportType::HttpSse | McpTransportType::Sse
        );
        http
    }

    async fn open_rpc_stream(
        &self,
        mut request: JsonRpcRequest,
        buffer: usize,
    ) -> AppResult<RpcStream> {
        if self.closing.is_cancelled() {
            return Err(closed());
        }
        let used = self.acquire().await?;
        let progress = self.upstream.route_progress(self.id, &mut request);
        match used.live.transport.open_rpc_stream(request, buffer).await {
            Ok(mut stream) => {
                stream.hold(Box::new((used, progress)));
                Ok(stream)
            }
            Err(e) => {
                self.failed(&used.live, &e);
                Err(e)
            }
        }
    }

    fn supports_rpc_streams(&self) -> bool {
        self.transport != McpTransportType::WebSocket
    }

    /// The session is written for the revision it was told.
    fn set_protocol_revision(&self, revision: ProtocolRevision) {
        *self.revision.lock() = Some(revision);
    }

    /// Whether the session can go on. A server that sleeps or has to be
    /// started again is no problem, unless the session had told it something.
    async fn is_healthy(&self) -> bool {
        if self.closing.is_cancelled() || self.upstream.ended.load(Ordering::SeqCst) {
            return false;
        }
        let expected = *self.revision.lock();
        let known = self.upstream.catalog.handshake().map(|h| h.revision);
        if expected.is_some() && known.is_some() && expected != known {
            return false;
        }
        let held: Vec<Arc<Live>> = {
            let held = self.held.lock();
            held.values().map(|used| used.live.clone()).collect()
        };
        for live in held {
            if live.is_retired() || !live.transport.is_healthy().await {
                return false;
            }
        }
        true
    }

    async fn close(&self) -> AppResult<()> {
        let live = match self.upstream.shared {
            true => None,
            false => self.upstream.running(false),
        };
        self.release();
        match live {
            // Requests still running fail, as on a connection of their own.
            Some(used) if !used.live.closed.swap(true, Ordering::SeqCst) => {
                used.live.transport.close().await
            }
            _ => Ok(()),
        }
    }

    fn set_notification_callback(&self, callback: NotificationCallback) {
        if let Some(listener) = self.upstream.listeners.write().get_mut(&self.id) {
            listener.notification = Some(callback);
        }
    }

    fn set_request_callback(&self, callback: RequestCallback) {
        if let Some(listener) = self.upstream.listeners.write().get_mut(&self.id) {
            listener.request = Some(callback);
        }
    }
}

struct Entry {
    config: McpServerConfig,
    sign_in: u64,
    catalog: Arc<Catalog>,
    shared: Option<Arc<Upstream>>,
}

impl Entry {
    fn is_for(&self, config: &McpServerConfig, sign_in: u64) -> bool {
        self.sign_in == sign_in && self.config.same_connection(config)
    }

    fn end(self) {
        if let Some(upstream) = self.shared {
            upstream.end();
        }
    }
}

/// The servers that share a connection or sleep.
#[derive(Default)]
pub(crate) struct ServerPool {
    entries: DashMap<String, Entry>,
    /// Stands in for the configured minutes, and for [`LINGER`], in tests.
    #[cfg(test)]
    idle: Mutex<Option<Duration>>,
}

impl ServerPool {
    /// Whether the settings of a server bring it here.
    pub(crate) fn handles(config: &McpServerConfig) -> bool {
        config.share_connection || config.sleep_after_minutes.is_some()
    }

    fn times(&self, config: &McpServerConfig) -> (Option<Duration>, Duration) {
        #[cfg(test)]
        if let Some(idle) = *self.idle.lock() {
            return (config.sleep_after().map(|_| idle), idle);
        }
        (config.sleep_after(), LINGER)
    }

    /// A session's use of the server. `awake` keeps it running for as long
    /// as the lease exists. `sign_in` numbers the sign-ins to the server: a
    /// connection is not used beyond its own.
    pub(crate) fn lease(
        &self,
        config: &McpServerConfig,
        sign_in: u64,
        connector: Connector,
        awake: bool,
    ) -> Arc<Lease> {
        let (sleep_after, linger) = self.times(config);
        let new_entry = || {
            let catalog = Arc::new(Catalog::default());
            let shared = config
                .share_connection
                .then(|| Upstream::new(config, catalog.clone(), sleep_after, linger));
            Entry {
                config: config.clone(),
                sign_in,
                catalog,
                shared,
            }
        };
        let mut entry = self
            .entries
            .entry(config.id.clone())
            .or_insert_with(new_entry);
        if !entry.is_for(config, sign_in) {
            std::mem::replace(entry.value_mut(), new_entry()).end();
        }
        let upstream = entry
            .shared
            .clone()
            .unwrap_or_else(|| Upstream::new(config, entry.catalog.clone(), sleep_after, linger));
        drop(entry);
        Arc::new(Lease::new(upstream, connector, config.transport, awake))
    }

    /// The server's settings, credentials or sign-in changed, or it is gone.
    pub(crate) fn forget(&self, server_id: &str) {
        if let Some((_, entry)) = self.entries.remove(server_id) {
            entry.end();
        }
    }

    /// Whether the server sleeps and is known to start, so a health check
    /// has no reason to wake it.
    pub(crate) fn may_sleep_on(&self, config: &McpServerConfig, sign_in: u64) -> bool {
        config.sleep_after_minutes.is_some()
            && self
                .entries
                .get(&config.id)
                .is_some_and(|entry| entry.is_for(config, sign_in) && entry.catalog.is_ready())
    }

    /// Start the server, if it does not run, and read what it offers.
    /// Returns its answer to `tools/list` if it has tools.
    pub(crate) async fn check(lease: &Lease) -> AppResult<Option<JsonRpcResponse>> {
        let used = lease.acquire().await?;
        let mut answer = None;
        if used.live.handshake.offers("tools") {
            let params = used
                .live
                .handshake
                .revision
                .is_stateless()
                .then(|| json!({ "_meta": stateless_meta() }));
            let request = JsonRpcRequest::new(Some(json!("_check")), "tools/list".into(), params);
            answer = Some(lease.forward(request, &used).await?);
        }
        if lease.upstream.sleeps() {
            lease.upstream.review(&used.live).await;
        }
        Ok(answer)
    }
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
