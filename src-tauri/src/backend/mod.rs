//! The server this app controls: one running inside the app, or one it
//! reaches through the control API.
//!
//! Everything else in the app talks to the server through [`Backend`]:
//! commands go to [`Backend::invoke`], and its events arrive in
//! [`Backend::deliver`]. Neither side can tell the two kinds apart.
//!
//! The built-in server serves this machine whichever server is controlled.
//! It only makes way for another one on the same configuration directory.

#[cfg(target_os = "android")]
pub mod phone;
mod relay;
pub mod service;
pub mod store;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use lr_config::ConfigManager;
use lr_control::{
    Client, ClientError, EndpointFile, EventOptions, Grant, InvokeError, ServerInfo, Target,
};
#[cfg(not(target_os = "android"))]
use lr_core::api::ControlOptions;
use lr_core::control::approvals::{
    ApprovalClosed, ApprovalKind, ApprovalRequest, APPROVAL_CLOSED, APPROVAL_REQUESTED,
    FIREWALL_APPROVAL_ENDED,
};
use lr_core::control::tray::{TrayPlatformInfo, TRAY_MENU_CHANGED, TRAY_PRESENTATION_CHANGED};
use lr_core::host::{AppHandle as CoreHandle, TrayWatch};
use lr_core::Core;
#[cfg(not(target_os = "android"))]
use lr_events::EventSink;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{watch, Notify};
use tracing::{error, info, warn};

use crate::ui::{popups, tray};
pub use store::{ServerEntry, ServerKind, ServerStore};

pub const STATUS_CHANGED: &str = "connection-status-changed";
pub const SERVERS_CHANGED: &str = "servers-changed";

/// Pause before reconnecting, doubled up to the second value.
const RETRY: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));

/// What the user calls the device this app runs on.
pub const DEVICE: &str = if cfg!(mobile) { "phone" } else { "computer" };

/// Whether the built-in server runs in a process of its own; see `phone`.
const BUILTIN_IS_APART: bool = cfg!(target_os = "android");

/// Events that make every view load its data again.
const RELOAD_EVENTS: [&str; 18] = [
    // For what is built from single events, such as the list of requests.
    "events-missed",
    "config-changed",
    "clients-changed",
    "strategies-changed",
    "providers-changed",
    "models-changed",
    "mcp-servers-changed",
    "skills-changed",
    "coding-agents-changed",
    "routing-profiles-changed",
    "secret-store-changed",
    "password-managers-changed",
    "usage-limits-changed",
    "health-status-changed",
    "server-status-changed",
    "metrics-updated",
    "local-models-library-changed",
    "control-settings-changed",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Connected,
    Connecting,
    /// Not reachable; the app keeps trying.
    Disconnected,
    Unauthorized,
    Incompatible,
    /// The built-in server did not start.
    Failed,
    /// The user turned the server off.
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionStatus {
    pub server_id: String,
    pub server_name: String,
    pub kind: ServerKind,
    pub state: ConnectionState,
    pub error: Option<String>,
    pub version: Option<String>,
    pub os: Option<String>,
    /// Paths and folders of the server are also this app's.
    pub same_machine: bool,
    /// What the app may do there; `None` means everything.
    pub grants: Option<Vec<Grant>>,
}

impl ConnectionStatus {
    fn new(entry: &ServerEntry, state: ConnectionState) -> Self {
        Self {
            server_id: entry.id.clone(),
            server_name: entry.name.clone(),
            kind: entry.kind,
            state,
            error: None,
            version: None,
            os: None,
            same_machine: entry.kind != ServerKind::Remote,
            grants: None,
        }
    }

    fn connected(entry: &ServerEntry, info: &ServerInfo) -> Self {
        let everything = Grant::ALL.iter().all(|grant| info.grants.contains(grant));
        Self {
            version: Some(info.version.clone()),
            os: Some(info.os.clone()),
            // A loopback address may be a tunnel, and a container may have
            // been given this machine's identity.
            same_machine: entry.kind != ServerKind::Remote
                || (info.name == lr_core::host_name()
                    && info.machine.is_some()
                    && info.machine == lr_utils::machine::id()),
            grants: (!everything).then(|| info.grants.clone()),
            ..Self::new(entry, ConnectionState::Connected)
        }
    }

    pub fn lost(entry: &ServerEntry, error: &ClientError) -> Self {
        let state = match error {
            ClientError::Unauthorized => ConnectionState::Unauthorized,
            ClientError::Incompatible { .. } => ConnectionState::Incompatible,
            _ => ConnectionState::Disconnected,
        };
        Self {
            error: Some(error.to_string()),
            ..Self::new(entry, state)
        }
    }
}

/// Where commands go.
#[derive(Clone)]
enum Route {
    /// The server is starting; commands wait.
    Starting,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    Builtin(CoreHandle),
    Remote(Client),
    Unavailable(String),
}

/// The built-in server while it runs in this process.
struct Builtin {
    core: Core,
    /// While the tray shows this server.
    tray: Option<TrayWatch>,
}

/// Follows a server outside this process.
struct Connection {
    task: tokio::task::JoinHandle<()>,
    /// Ends the pause before the next attempt.
    retry: Arc<Notify>,
    /// Replaces a connection that seems fine.
    #[cfg_attr(desktop, expect(dead_code))]
    renew: Arc<Notify>,
}

/// Where an event or an approval request comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The built-in server in this process, controlled or not.
    Builtin,
    /// The server the app is connected to.
    Connection,
}

pub struct Backend {
    app: AppHandle,
    pub store: ServerStore,
    route: watch::Sender<Route>,
    status: Mutex<ConnectionStatus>,
    builtin: Mutex<Option<Builtin>>,
    connection: Mutex<Option<Connection>>,
    /// Held while the server changes.
    switching: tokio::sync::Mutex<()>,
    started_at: DateTime<Utc>,
    /// Where this machine reaches the gateway of a remote server.
    gateway: tokio::sync::Mutex<Option<relay::GatewayRelay>>,
    /// Waits for the browser to return from a sign-in.
    sign_in: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// How to enter a server, as saved.
pub fn target(store: &ServerStore, entry: &ServerEntry) -> Result<Target, ClientError> {
    let unreachable = |message: String| ClientError::Unreachable(message);
    match entry.kind {
        ServerKind::Builtin if !BUILTIN_IS_APART => {
            Err(unreachable("the built-in server has no address".into()))
        }
        ServerKind::Builtin | ServerKind::Local => local_target(),
        ServerKind::Remote => Ok(Target {
            url: entry.url.clone().unwrap_or_default(),
            token: store
                .token(&entry.id)
                .map_err(unreachable)?
                .ok_or(ClientError::Unauthorized)?,
            fingerprint: entry.fingerprint.clone(),
        }),
    }
}

/// How to enter the server that runs on this machine in another process.
pub fn local_target() -> Result<Target, ClientError> {
    let endpoint = local_endpoint().ok_or_else(|| {
        ClientError::Unreachable(format!("no LocalRouter server runs on this {DEVICE}"))
    })?;
    Ok(Target {
        url: endpoint.url,
        token: endpoint.token,
        fingerprint: endpoint.fingerprint,
    })
}

/// The endpoint of another LocalRouter process of this user.
pub fn local_endpoint() -> Option<EndpointFile> {
    let endpoint = EndpointFile::read(&lr_utils::paths::config_dir().ok()?)?;
    (endpoint.pid != std::process::id()).then_some(endpoint)
}

async fn enter(
    store: &ServerStore,
    entry: &ServerEntry,
) -> Result<(Client, ServerInfo), ClientError> {
    let client = Client::new(&target(store, entry)?)?;
    let info = client.info().await?;
    Ok((client, info))
}

impl Backend {
    pub fn new(app: AppHandle, store: ServerStore) -> Arc<Self> {
        let status = ConnectionStatus::new(&store.active(), ConnectionState::Connecting);
        Arc::new(Self {
            app,
            store,
            route: watch::Sender::new(Route::Starting),
            status: Mutex::new(status),
            builtin: Mutex::new(None),
            connection: Mutex::new(None),
            switching: tokio::sync::Mutex::new(()),
            started_at: Utc::now(),
            gateway: Default::default(),
            sign_in: Mutex::new(None),
        })
    }

    /// Bring up the server used last.
    pub async fn start(self: &Arc<Self>) {
        let _switching = self.switching.lock().await;
        let mut entry = self.store.active();
        if entry.kind == ServerKind::Builtin && Self::has_service() {
            // Both cannot run. An install or removal was cut short.
            match self.store.add_local(service::NAME) {
                Ok(local) => {
                    if let Err(e) = self.store.set_active(&local.id) {
                        warn!("The next start will look for the service again: {e}");
                    }
                    entry = local;
                }
                Err(e) => warn!("The background service is not in the list of servers: {e}"),
            }
        }
        if !entry.enabled {
            self.turned_off(&entry);
        } else if entry.kind == ServerKind::Builtin {
            if let Err(e) = self.start_builtin(&entry).await {
                error!("The built-in server did not start: {e}");
                self.failed(&entry, e);
            }
        } else {
            self.follow(entry.clone(), None);
        }
        let elsewhere = entry.kind == ServerKind::Remote && !Self::has_service();
        if elsewhere && self.store.builtin().enabled {
            if let Err(e) = self.resume_builtin().await {
                warn!("The built-in server did not start: {e}");
            }
        }
    }

    /// Control another server. On failure the current one stays in use.
    /// Asking for the current one reconnects to it.
    pub async fn switch(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let _switching = self.switching.lock().await;
        let entry = self.store.find(id).ok_or("There is no such server")?;
        if entry.kind == ServerKind::Builtin && Self::has_service() {
            return Err(
                "The background service runs instead of the built-in server. \
                 Remove it first, under Settings > Servers."
                    .into(),
            );
        }
        self.switch_to(&entry).await
    }

    /// [`Self::switch`] while the server may change.
    async fn switch_to(self: &Arc<Self>, entry: &ServerEntry) -> Result<(), String> {
        info!("Switching to {:?} server {}", entry.kind, entry.name);
        let current = self.status();
        let same = current.server_id == entry.id;
        if entry.kind == ServerKind::Builtin {
            let runs = self.builtin.lock().is_some()
                || BUILTIN_IS_APART && current.state == ConnectionState::Connected;
            if same && runs {
                return Ok(());
            }
            // The current server is only left once this one runs.
            if let Err(e) = self.start_builtin(entry).await {
                if same {
                    self.failed(entry, e.clone());
                }
                return Err(e);
            }
        } else {
            if same {
                self.retry();
            }
            let entered = enter(&self.store, entry).await.map_err(|e| e.to_string())?;
            if same && current.state == ConnectionState::Connected {
                return Ok(());
            }
            if !entry.enabled {
                self.store.set_enabled(&entry.id, true)?;
            }
            self.follow(entry.clone(), Some(entered));
        }
        self.switched(entry);
        Ok(())
    }

    /// Show the server that is in use now, and remember it.
    fn switched(self: &Arc<Self>, entry: &ServerEntry) {
        if let Err(e) = self.store.set_active(&entry.id) {
            warn!("The next start will use the previous server: {e}");
        }
        popups::close_all(&self.app, Origin::Connection);
        self.emit(SERVERS_CHANGED, ());
        #[cfg(target_os = "android")]
        crate::mobile::watch_servers(&self.app);
        // Everything on screen is about the previous server.
        if let Some(window) = self.app.get_webview_window(tray::MAIN_WINDOW) {
            if let Err(e) = window.reload() {
                error!("Failed to reload the window: {e}");
            }
        }
        // Approvals may have been announced before their popups were closed.
        self.show_pending_approvals();
    }

    /// Use the changed settings of the server in use.
    pub async fn reconnect(self: &Arc<Self>) {
        let _switching = self.switching.lock().await;
        let entry = self.store.active();
        if entry.enabled && entry.kind != ServerKind::Builtin && entry.id == self.status().server_id
        {
            self.follow(entry, None);
        }
    }

    /// Start the built-in server unless it runs, and control it.
    #[cfg(not(target_os = "android"))]
    async fn start_builtin(self: &Arc<Self>, entry: &ServerEntry) -> Result<(), String> {
        let handle = self.run_builtin().await?;
        self.disconnect();
        if let Some(builtin) = &mut *self.builtin.lock() {
            builtin.tray =
                tray::tray_present(&self.app).then(|| lr_core::control::tray::watch_tray(&handle));
        }
        self.set_route(Route::Builtin(handle));
        self.set_status(ConnectionStatus {
            version: Some(lr_core::VERSION.into()),
            os: Some(std::env::consts::OS.into()),
            ..ConnectionStatus::new(entry, ConnectionState::Connected)
        });
        self.show_pending_approvals();
        Ok(())
    }

    /// Start the built-in server unless it runs, whichever is controlled.
    #[cfg(not(target_os = "android"))]
    async fn run_builtin(self: &Arc<Self>) -> Result<CoreHandle, String> {
        if let Some(core) = self.builtin_core() {
            return Ok(core);
        }
        let options = ControlOptions {
            ui: Some(Arc::new(WindowAssets(self.app.clone()))),
            ..ControlOptions::default()
        };
        let started = tokio::task::spawn_blocking(move || Core::start(options)).await;
        let core = started
            .map_err(|e| format!("The built-in server crashed while starting: {e}"))?
            .map_err(|e| e.to_string())?;
        let handle = core.handle().clone();
        *self.builtin.lock() = Some(Builtin { core, tray: None });
        handle.attach_sink(Arc::new(CoreEvents(self.clone())));
        Ok(handle)
    }

    /// Start the built-in server while the app controls another.
    #[cfg(not(target_os = "android"))]
    async fn resume_builtin(self: &Arc<Self>) -> Result<(), String> {
        self.run_builtin().await.map(drop)
    }

    /// The built-in server, if it runs in this process.
    fn builtin_core(&self) -> Option<CoreHandle> {
        let builtin = self.builtin.lock();
        builtin
            .as_ref()
            .map(|builtin| builtin.core.handle().clone())
    }

    /// Stop the built-in server. Returns whether it ran in this process.
    async fn stop_builtin(&self) -> bool {
        let Some(Builtin { core, tray }) = self.builtin.lock().take() else {
            return false;
        };
        drop(tray);
        popups::close_all(&self.app, Origin::Builtin);
        if let Err(e) = tokio::task::spawn_blocking(move || core.shutdown()).await {
            error!("The built-in server crashed while stopping: {e}");
        }
        true
    }

    fn failed(&self, entry: &ServerEntry, error: String) {
        self.set_route(Route::Unavailable(format!(
            "The built-in server is not running: {error}"
        )));
        self.set_status(ConnectionStatus {
            error: Some(error),
            ..ConnectionStatus::new(entry, ConnectionState::Failed)
        });
    }

    fn disconnect(&self) {
        if let Some(connection) = self.connection.lock().take() {
            connection.task.abort();
        }
    }

    /// The server the app controls is off, and stays so.
    fn turned_off(&self, entry: &ServerEntry) {
        self.disconnect();
        self.set_route(Route::Unavailable(format!("{} is turned off", entry.name)));
        self.set_status(ConnectionStatus::new(entry, ConnectionState::Off));
        for request in popups::shown(&self.app, Origin::Connection) {
            popups::close(&self.app, &request);
        }
    }

    /// Reconnect now rather than after the pause.
    fn retry(&self) {
        if let Some(connection) = &*self.connection.lock() {
            connection.retry.notify_one();
        }
    }

    /// Connect anew and catch up. The connection may be dead although nothing
    /// says so: the phone was asleep, or changed its network.
    #[cfg(mobile)]
    pub fn renew(&self) {
        if let Some(connection) = &*self.connection.lock() {
            connection.renew.notify_waiters();
            connection.retry.notify_one();
        }
    }

    /// Control a server outside this process and stay connected to it.
    fn follow(self: &Arc<Self>, entry: ServerEntry, entered: Option<(Client, ServerInfo)>) {
        self.disconnect();
        if let Some(builtin) = &mut *self.builtin.lock() {
            builtin.tray = None;
        }
        match &entered {
            Some((client, info)) => {
                self.set_route(Route::Remote(client.clone()));
                self.set_status(ConnectionStatus::connected(&entry, info));
            }
            None => {
                self.set_route(Route::Starting);
                self.set_status(ConnectionStatus::new(&entry, ConnectionState::Connecting));
            }
        }
        let (retry, renew) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let task = stay_connected(self.clone(), entry, entered, retry.clone(), renew.clone());
        *self.connection.lock() = Some(Connection {
            task: tokio::spawn(task),
            retry,
            renew,
        });
    }

    fn lost(&self, entry: &ServerEntry, error: &ClientError) {
        let status = ConnectionStatus::lost(entry, error);
        if self.status().state != status.state {
            warn!("Not connected to {}: {error}", entry.name);
        }
        self.set_route(Route::Unavailable(format!(
            "Not connected to {}: {error}",
            entry.name
        )));
        self.set_status(status);
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status.lock().clone()
    }

    fn set_status(&self, status: ConnectionStatus) {
        let changed = {
            let mut current = self.status.lock();
            let changed = *current != status;
            *current = status.clone();
            changed
        };
        if changed {
            self.emit(STATUS_CHANGED, status);
        }
    }

    fn set_route(&self, route: Route) {
        self.route.send_replace(route);
        tray::refresh(&self.app);
    }

    fn emit(&self, event: &str, payload: impl Serialize + Clone) {
        if let Err(e) = self.app.emit(event, payload) {
            warn!("Failed to emit {event}: {e}");
        }
    }

    async fn route(&self) -> Route {
        let mut route = self.route.subscribe();
        let settled = route
            .wait_for(|route| !matches!(route, Route::Starting))
            .await;
        settled.map_or_else(
            |_| Route::Unavailable("LocalRouter is quitting".into()),
            |route| route.clone(),
        )
    }

    /// Run a command of the window `label`. The popups of the built-in server
    /// are answered there, also while the app controls another one.
    pub async fn invoke_from(
        &self,
        label: &str,
        command: &str,
        args: Value,
    ) -> Result<String, Value> {
        match self.builtin_core() {
            Some(core) if popups::origin(label) == Origin::Builtin => {
                Self::run(Route::Builtin(core), command, args).await
            }
            _ => self.invoke(command, args).await,
        }
    }

    /// Run a command on the server. Returns its result as JSON, or the
    /// error to reject the frontend's promise with.
    pub async fn invoke(&self, command: &str, args: Value) -> Result<String, Value> {
        Self::run(self.route().await, command, args).await
    }

    async fn run(route: Route, command: &str, mut args: Value) -> Result<String, Value> {
        if ["get_tray_stats_settings", "render_tray_stats_preview"].contains(&command) {
            // The tray is this machine's, wherever the server is.
            if let (Value::Object(args), Ok(platform)) =
                (&mut args, serde_json::to_value(TrayPlatformInfo::current()))
            {
                args.insert("platform".into(), platform);
            }
        }
        let error = |json: String| serde_json::from_str(&json).unwrap_or(Value::String(json));
        match route {
            Route::Builtin(core) => lr_core::dispatch::dispatch(&core, command, args)
                .await
                .map_err(|e| error(e.into_json())),
            Route::Remote(client) => client.invoke(command, &args).await.map_err(|e| match e {
                InvokeError::Rejected(json) => error(json),
                InvokeError::Client(e) => e.to_string().into(),
            }),
            Route::Unavailable(message) => Err(message.into()),
            Route::Starting => Err("The server is still starting".into()),
        }
    }

    /// [`Self::invoke`] with typed values.
    pub async fn call<T: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        args: Value,
    ) -> Result<T, String> {
        typed(command, self.invoke(command, args).await)
    }

    /// Base URL at which this machine reaches the server's gateway, without
    /// a trailing slash. `None` for the built-in one, which has its own.
    pub async fn gateway_url(&self) -> Result<Option<String>, String> {
        if !matches!(self.route().await, Route::Remote(_)) {
            return Ok(None);
        }
        let mut gateway = self.gateway.lock().await;
        if gateway.is_none() {
            let relay = relay::GatewayRelay::start(self.route.subscribe()).await;
            *gateway =
                Some(relay.map_err(|e| format!("No free port to reach the gateway through: {e}"))?);
        }
        Ok(gateway.as_ref().map(relay::GatewayRelay::url))
    }

    /// Prepare for the browser's return from the sign-in at `auth_url`,
    /// which leads to this machine although the server that waits for it is
    /// on another. Returns whether the sign-in can complete by itself.
    pub async fn await_sign_in(self: &Arc<Self>, auth_url: &str) -> bool {
        let previous = self.sign_in.lock().take();
        if let Some(previous) = previous {
            previous.abort();
            // Frees its port, which the next sign-in may use again.
            let _ = previous.await;
        }
        if self.status().same_machine {
            return true;
        }
        match relay::await_sign_in(self.clone(), auth_url).await {
            None => true,
            Some(Ok(waiting)) => {
                *self.sign_in.lock() = Some(waiting);
                #[cfg(target_os = "android")]
                crate::mobile::hold_app(&self.app);
                true
            }
            Some(Err(e)) => {
                warn!("The browser cannot return from the sign-in: {e}");
                false
            }
        }
    }

    /// Whether commands are answered right now.
    pub fn is_available(&self) -> bool {
        matches!(*self.route.borrow(), Route::Builtin(_) | Route::Remote(_))
    }

    /// The user came back to the app on a phone, which cuts the connections of
    /// an app that is not on screen.
    #[cfg(mobile)]
    pub async fn returned(self: &Arc<Self>) {
        self.renew();
        #[cfg(target_os = "android")]
        {
            self.servers_changed_outside().await;
            crate::mobile::watch_servers(&self.app);
        }
        #[cfg(target_os = "ios")]
        {
            if let Some(relay) = self.gateway.lock().await.as_mut() {
                if let Err(e) = relay.revive(self.route.subscribe()).await {
                    warn!("The way to the server's gateway did not reopen: {e}");
                }
            }
            if let Some(core) = self.builtin_core() {
                ios::revive_gateway(&core).await;
            }
        }
    }

    /// The client of a server outside this app.
    pub async fn remote(&self) -> Option<Client> {
        match self.route().await {
            Route::Remote(client) => Some(client),
            _ => None,
        }
    }

    /// The settings of this app: start at login, updates. They are part of
    /// the configuration in this machine's config directory, whether the
    /// built-in server is using it or not.
    pub async fn settings(&self) -> Result<ConfigManager, String> {
        if let Some(core) = self.builtin_core() {
            if let Some(config) = core.try_state::<ConfigManager>() {
                return Ok(config.inner().clone());
            }
        }
        // Another process may own the configuration.
        ConfigManager::open().await.map_err(|e| e.to_string())
    }

    /// When a client last used the gateway that an update of the app
    /// interrupts, and how many requests are in progress. That is the
    /// built-in one or the background service, which restarts with the app.
    pub async fn activity(&self) -> (DateTime<Utc>, usize) {
        if Self::has_service() {
            let activity = self.service_activity().await;
            return activity.map_or((self.started_at, 0), |activity| {
                (activity.last_request_at, activity.pending_requests)
            });
        }
        let store = self.builtin_core().and_then(|core| {
            let server = core.try_state::<Arc<lr_server::ServerManager>>()?;
            server.monitor_store()
        });
        store.map_or((self.started_at, 0), |store| {
            (store.last_request_at(), store.pending_requests())
        })
    }

    /// Where the server the app controls is.
    pub fn origin(&self) -> Origin {
        match *self.route.borrow() {
            Route::Builtin(_) => Origin::Builtin,
            _ => Origin::Connection,
        }
    }

    /// An event from the server, or from the built-in one while the app
    /// controls another. Of that one only approvals are shown, on computers.
    fn deliver(self: &Arc<Self>, origin: Origin, event: &str, payload: String) {
        let controlled = origin == Origin::Connection || self.origin() == Origin::Builtin;
        if !controlled
            && (cfg!(mobile) || [TRAY_MENU_CHANGED, TRAY_PRESENTATION_CHANGED].contains(&event))
        {
            return;
        }
        if event == FIREWALL_APPROVAL_ENDED {
            match serde_json::from_str::<String>(&payload) {
                Ok(request_id) => popups::ended(&self.app, &request_id),
                Err(e) => error!("Unreadable approval: {e}"),
            }
        }
        match event {
            TRAY_MENU_CHANGED => tray::refresh_menu(&self.app),
            TRAY_PRESENTATION_CHANGED => tray::refresh_icon(&self.app),
            APPROVAL_REQUESTED => match serde_json::from_str::<ApprovalRequest>(&payload) {
                Ok(request) => popups::open(&self.app, &request, origin),
                Err(e) => error!("Unreadable approval request: {e}"),
            },
            APPROVAL_CLOSED => match serde_json::from_str::<ApprovalClosed>(&payload) {
                Ok(closed) => popups::close(&self.app, &closed),
                Err(e) => error!("Unreadable approval: {e}"),
            },
            lr_control::HEARTBEAT_EVENT => {}
            lr_control::RESYNC_EVENT => self.resync(),
            _ if !controlled => popups::tell_builtin(&self.app, event, &payload),
            _ => {
                if let Err(e) = self.app.emit_str(event, payload) {
                    warn!("Failed to emit {event}: {e}");
                }
            }
        }
    }

    /// Catch up after events were missed.
    fn resync(self: &Arc<Self>) {
        for event in RELOAD_EVENTS {
            self.emit(event, ());
        }
        tray::refresh(&self.app);
        self.show_pending_approvals();
    }

    fn show_pending_approvals(self: &Arc<Self>) {
        let backend = self.clone();
        tauri::async_runtime::spawn(async move {
            let route = backend.route().await;
            let origin = match route {
                Route::Builtin(_) => Origin::Builtin,
                _ => Origin::Connection,
            };
            // Before asking: a popup opened meanwhile may be missing from the
            // answer although its request is waiting.
            let shown = popups::shown(&backend.app, origin);
            let pending: Result<Vec<ApprovalRequest>, String> = typed(
                "list_pending_approvals",
                Self::run(route, "list_pending_approvals", Value::Null).await,
            );
            match pending {
                Ok(pending) => {
                    for request in &pending {
                        popups::open(&backend.app, request, origin);
                    }
                    for ended in ended(shown, &pending) {
                        match ended.kind {
                            // Stays, for information, until dismissed.
                            ApprovalKind::Firewall => {
                                popups::ended(&backend.app, &ended.request_id);
                                backend.emit(FIREWALL_APPROVAL_ENDED, ended.request_id)
                            }
                            _ => popups::close(&backend.app, &ended),
                        }
                    }
                }
                // Also when the token does not include approvals.
                Err(e) => info!("Pending approvals are not shown: {e}"),
            }
        });
    }

    /// Stop the built-in server before the app exits. Blocks.
    pub fn shutdown(&self) {
        let builtin = tauri::async_runtime::block_on(async {
            // Let a start in progress finish, so it can be stopped properly.
            let patience = Duration::from_secs(10);
            let _switching = tokio::time::timeout(patience, self.switching.lock()).await;
            self.builtin.lock().take()
        });
        if let Some(Builtin { core, tray }) = builtin {
            drop(tray);
            core.shutdown();
        }
    }
}

/// The answer to `command` as a typed value.
fn typed<T: serde::de::DeserializeOwned>(
    command: &str,
    answer: Result<String, Value>,
) -> Result<T, String> {
    let json = answer.map_err(|e| match e {
        Value::String(message) => message,
        other => other.to_string(),
    })?;
    serde_json::from_str(&json).map_err(|e| format!("Unexpected answer to {command}: {e}"))
}

/// The requests in `shown` that no longer wait for an answer.
fn ended(shown: Vec<ApprovalClosed>, pending: &[ApprovalRequest]) -> Vec<ApprovalClosed> {
    let waits = |shown: &ApprovalClosed| {
        pending
            .iter()
            .any(|p| p.kind == shown.kind && p.request_id == shown.request_id)
    };
    shown.into_iter().filter(|shown| !waits(shown)).collect()
}

async fn stay_connected(
    backend: Arc<Backend>,
    entry: ServerEntry,
    mut entered: Option<(Client, ServerInfo)>,
    retry: Arc<Notify>,
    renew: Arc<Notify>,
) {
    let mut pause = RETRY.0;
    loop {
        let entering = match entered.take() {
            Some(entered) => Ok(entered),
            None => enter(&backend.store, &entry).await,
        };
        let error = match entering {
            Ok((client, info)) => {
                let mut attached = false;
                let options = EventOptions {
                    tray: tray::tray_present(&backend.app),
                    ..Default::default()
                };
                let events = client.events(options, |event| {
                    if !attached {
                        // From here on nothing is missed.
                        attached = true;
                        info!("Connected to {} ({})", entry.name, info.version);
                        backend.set_route(Route::Remote(client.clone()));
                        backend.set_status(ConnectionStatus::connected(&entry, &info));
                        backend.resync();
                    }
                    let payload = event.payload.get().to_string();
                    backend.deliver(Origin::Connection, &event.event, payload);
                });
                let error = tokio::select! {
                    error = events => error,
                    // Not shown as lost unless the next connection fails.
                    () = renew.notified() => continue,
                };
                if attached {
                    pause = RETRY.0;
                }
                error
            }
            Err(error) => error,
        };
        backend.lost(&entry, &error);
        tokio::select! {
            () = tokio::time::sleep(pause) => pause = (pause * 2).min(RETRY.1),
            () = retry.notified() => pause = RETRY.0,
        }
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use std::sync::Arc;
    use std::time::Duration;

    use lr_core::host::AppHandle as CoreHandle;
    use serde_json::{json, Value};
    use tracing::{info, warn};

    /// iOS takes the ports of an app it suspends. Open the gateway's again.
    pub async fn revive_gateway(core: &CoreHandle) {
        let Some(server) = core.try_state::<Arc<lr_server::ServerManager>>() else {
            return;
        };
        if server.get_status() != lr_server::ServerStatus::Running {
            // The user stopped it.
            return;
        }
        let Some(port) = server.get_actual_port() else {
            return;
        };
        let health = format!("http://127.0.0.1:{port}/health");
        let answer = reqwest::Client::new()
            .get(health)
            .timeout(Duration::from_secs(2))
            .send();
        if answer.await.is_ok() {
            return;
        }
        info!("The gateway lost its port while the app was away and restarts");
        if let Err(e) = lr_core::dispatch::dispatch(core, "restart_server", json!({})).await {
            let e: Value = serde_json::from_str(&e.into_json()).unwrap_or_default();
            warn!("The gateway did not restart: {e}");
        }
    }
}

/// Events of the built-in server.
#[cfg(not(target_os = "android"))]
struct CoreEvents(Arc<Backend>);

#[cfg(not(target_os = "android"))]
impl EventSink for CoreEvents {
    fn emit_json(&self, event: &str, payload_json: String) {
        self.0.deliver(Origin::Builtin, event, payload_json);
    }
}

/// The app's own frontend, for browsers.
#[cfg(not(target_os = "android"))]
struct WindowAssets(AppHandle);

#[cfg(not(target_os = "android"))]
impl lr_core::api::UiAssets for WindowAssets {
    fn get(&self, path: &str) -> Option<lr_core::api::UiFile> {
        let asset = self.0.asset_resolver().get(path.to_string())?;
        Some(lr_core::api::UiFile {
            bytes: asset.bytes.into(),
            mime: asset.mime_type,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote() -> ServerEntry {
        ServerEntry {
            id: "1".into(),
            name: "Home".into(),
            kind: ServerKind::Remote,
            url: Some("https://home".into()),
            fingerprint: None,
            active: true,
            enabled: true,
        }
    }

    #[test]
    fn requests_the_server_no_longer_has_have_ended() {
        let shown = |kind, id: &str| ApprovalClosed {
            kind,
            request_id: id.into(),
        };
        let pending = [ApprovalRequest {
            kind: ApprovalKind::Firewall,
            request_id: "1".into(),
            notify_only: false,
        }];
        let kept = shown(ApprovalKind::Firewall, "1");
        let gone = vec![
            shown(ApprovalKind::Sampling, "1"),
            shown(ApprovalKind::Firewall, "2"),
        ];
        let all = [vec![kept], gone.clone()].concat();
        assert_eq!(ended(all, &pending), gone);
    }

    #[test]
    fn a_loopback_address_does_not_make_a_server_local() {
        let mut info = ServerInfo {
            api_version: 1,
            version: "1".into(),
            name: "some-container".into(),
            os: "linux".into(),
            machine: lr_utils::machine::id(),
            grants: vec![Grant::Read],
        };
        let status = ConnectionStatus::connected(&remote(), &info);
        assert!(!status.same_machine);
        assert_eq!(status.grants, Some(vec![Grant::Read]));
        info.name = lr_core::host_name();
        info.grants = Grant::ALL.to_vec();
        let status = ConnectionStatus::connected(&remote(), &info);
        assert_eq!(status.same_machine, info.machine.is_some());
        assert_eq!(status.grants, None);
        // Another machine may have the same name.
        for machine in [None, Some("other".to_string())] {
            info.machine = machine;
            assert!(!ConnectionStatus::connected(&remote(), &info).same_machine);
        }
    }

    #[test]
    fn a_lost_connection_says_what_would_fix_it() {
        let state = |error| ConnectionStatus::lost(&remote(), &error).state;
        assert_eq!(
            state(ClientError::Unauthorized),
            ConnectionState::Unauthorized
        );
        assert_eq!(
            state(ClientError::Incompatible { server: 9 }),
            ConnectionState::Incompatible
        );
        assert_eq!(
            state(ClientError::Unreachable("x".into())),
            ConnectionState::Disconnected
        );
    }
}
