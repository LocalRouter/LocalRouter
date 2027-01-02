//! MCP server lifecycle management
//!
//! Manages MCP server instances, their lifecycle, and health checks.

use crate::oauth::McpOAuthManager;
use crate::protocol::{JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, StreamingChunk};
use crate::transport::pool::{Connector, Lease, ServerPool};
use crate::transport::{SseTransport, StdioTransport, Transport, WebSocketTransport};
use dashmap::DashMap;
use futures_util::stream::Stream;
use lr_api_keys::keychain_trait::KeychainStorage;
use lr_config::{McpServerConfig, McpTransportConfig, McpTransportType};
use lr_types::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

/// Notification callback type
///
/// Called when a notification is received from an MCP server.
/// Receives the server_id and the notification.
pub type NotificationCallback = Arc<dyn Fn(String, JsonRpcNotification) + Send + Sync>;

/// Callback type for emitting monitor events from the MCP server manager.
/// Returns the assigned event ID.
pub type MonitorEmitFn = Arc<
    dyn Fn(
            lr_monitor::MonitorEventType,
            Option<String>, // client_id
            Option<String>, // client_name
            Option<String>, // session_id
            lr_monitor::MonitorEventData,
            lr_monitor::EventStatus,
            Option<u64>, // duration_ms
        ) -> String
        + Send
        + Sync,
>;

/// Callback type for updating an existing monitor event.
pub type MonitorUpdateFn =
    Arc<dyn Fn(&str, Box<dyn FnOnce(&mut lr_monitor::MonitorEvent) + Send>) + Send + Sync>;

/// Get a clone of the cached shell environment (PATH resolution for subprocess spawning).
///
/// Re-exported from [`lr_utils::binary`], which owns the login-shell PATH
/// probe. It lives there rather than here so `lr-coding-agents` can use it
/// too — this crate depends on that one, so the helper cannot live here
/// without creating a dependency cycle.
pub fn shell_env() -> HashMap<String, String> {
    lr_utils::binary::shell_env()
}

/// [`shell_env`] for async callers. The first call (and a retry after a
/// fallback) waits on the login-shell probe, which can take seconds; running
/// it on the blocking pool keeps that wait off the runtime's worker threads,
/// which every server starting at launch would otherwise tie up together.
pub async fn shell_env_async() -> HashMap<String, String> {
    tokio::task::spawn_blocking(shell_env)
        .await
        .unwrap_or_else(|_| shell_env())
}

/// Notification handler with unique ID for removal
#[derive(Clone)]
pub struct NotificationHandler {
    /// Unique handler ID
    pub id: u64,
    /// The callback function
    pub callback: NotificationCallback,
}

/// Handler ID for tracking and removal
pub type HandlerId = u64;

/// MCP server manager
///
/// Manages the lifecycle of MCP server instances.
/// Supports STDIO and HTTP-SSE transports.
/// Handles OAuth authentication for servers that require it.
#[derive(Clone)]
pub struct McpServerManager {
    /// Active STDIO transports (server_id -> transport)
    stdio_transports: Arc<DashMap<String, Arc<StdioTransport>>>,

    /// Active SSE transports (server_id -> transport)
    sse_transports: Arc<DashMap<String, Arc<SseTransport>>>,

    /// Active WebSocket transports (server_id -> transport)
    websocket_transports: Arc<DashMap<String, Arc<WebSocketTransport>>>,

    /// Server configurations (server_id -> config)
    configs: Arc<DashMap<String, McpServerConfig>>,

    /// OAuth manager for MCP servers
    oauth_manager: Arc<McpOAuthManager>,

    /// Notification handlers (server_id -> list of handlers with IDs)
    notification_handlers: Arc<DashMap<String, Vec<NotificationHandler>>>,

    /// Next handler ID (atomic counter)
    next_handler_id: Arc<std::sync::atomic::AtomicU64>,

    /// Weak references follow client session lifetime; a separate successful
    /// probe cannot erase a failure on a client's still-broken connection.
    session_failures: Arc<
        DashMap<String, std::sync::Weak<crate::transport::session_transport_set::SessionFailures>>,
    >,
    health_cache:
        Arc<parking_lot::RwLock<Option<Arc<lr_providers::health_cache::HealthCacheManager>>>>,

    /// Optional monitor event callback
    monitor_emit: Arc<parking_lot::RwLock<Option<MonitorEmitFn>>>,

    /// Servers that share a connection or sleep until they are used.
    pool: Arc<ServerPool>,
}

/// Health status for an MCP server
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerHealth {
    /// Server ID
    pub server_id: String,

    /// Server name
    pub server_name: String,

    /// Health status
    pub status: HealthStatus,

    /// Latency in milliseconds (for running servers)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,

    /// Error message (if unhealthy)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    /// Last health check timestamp
    pub last_check: chrono::DateTime<chrono::Utc>,
}

/// Health status enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    /// Server is running and responding
    Healthy,
    /// An isolated authenticated MCP handshake/discovery succeeded; no global transport is running.
    Ready,
    /// Server is unhealthy or cannot start
    Unhealthy,
    /// Status unknown
    Unknown,
}

impl McpServerManager {
    /// Create a new MCP server manager
    pub fn new() -> Self {
        Self::new_with_oauth_manager(Arc::new(McpOAuthManager::new()))
    }

    /// Login, health probes and client transports share credential caches and
    /// refresh locks, including providers with rotating refresh tokens.
    pub fn new_with_oauth_manager(oauth_manager: Arc<McpOAuthManager>) -> Self {
        Self {
            stdio_transports: Arc::new(DashMap::new()),
            sse_transports: Arc::new(DashMap::new()),
            websocket_transports: Arc::new(DashMap::new()),
            configs: Arc::new(DashMap::new()),
            oauth_manager,
            notification_handlers: Arc::new(DashMap::new()),
            next_handler_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            monitor_emit: Arc::new(parking_lot::RwLock::new(None)),
            session_failures: Arc::new(DashMap::new()),
            health_cache: Arc::new(parking_lot::RwLock::new(None)),
            pool: Arc::default(),
        }
    }

    /// Create a new MCP server manager for testing
    ///
    /// Uses in-memory storage (MockKeychain) instead of file/system keychain.
    /// This ensures tests are idempotent and don't depend on disk state.
    pub fn new_for_test() -> Self {
        let mock_keychain = lr_api_keys::MockKeychain::new();
        let cached_keychain = lr_api_keys::CachedKeychain::new(std::sync::Arc::new(mock_keychain));
        let oauth_manager = McpOAuthManager::new_with_keychain(cached_keychain);

        Self {
            stdio_transports: Arc::new(DashMap::new()),
            sse_transports: Arc::new(DashMap::new()),
            websocket_transports: Arc::new(DashMap::new()),
            configs: Arc::new(DashMap::new()),
            oauth_manager: Arc::new(oauth_manager),
            notification_handlers: Arc::new(DashMap::new()),
            next_handler_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            monitor_emit: Arc::new(parking_lot::RwLock::new(None)),
            session_failures: Arc::new(DashMap::new()),
            health_cache: Arc::new(parking_lot::RwLock::new(None)),
            pool: Arc::default(),
        }
    }

    pub fn set_health_cache(&self, cache: Arc<lr_providers::health_cache::HealthCacheManager>) {
        *self.health_cache.write() = Some(cache);
    }

    pub(crate) fn report_startup_phase(
        &self,
        server_id: &str,
        phase: &str,
        elapsed_ms: u64,
        succeeded: bool,
    ) {
        let name = self
            .get_config(server_id)
            .map(|c| c.name)
            .unwrap_or_else(|| server_id.to_string());
        let outcome = if succeeded { "completed" } else { "failed" };
        self.emit_monitor_event(
            lr_monitor::MonitorEventType::McpServerEvent,
            None,
            None,
            None,
            lr_monitor::MonitorEventData::McpServerEvent {
                server_id: server_id.into(),
                server_name: Some(name.clone()),
                action: format!("{phase}_{outcome}"),
                message: format!("{name}: MCP {phase} {outcome} after {elapsed_ms}ms"),
            },
            if succeeded {
                lr_monitor::EventStatus::Complete
            } else {
                lr_monitor::EventStatus::Error
            },
            Some(elapsed_ms),
        );
    }

    /// Set the monitor event callback.
    pub fn set_monitor_emit(&self, emit: MonitorEmitFn) {
        *self.monitor_emit.write() = Some(emit);
    }

    /// Emit a monitor event if the callback is set. Returns the event ID.
    fn emit_monitor_event(
        &self,
        event_type: lr_monitor::MonitorEventType,
        client_id: Option<String>,
        client_name: Option<String>,
        session_id: Option<String>,
        data: lr_monitor::MonitorEventData,
        status: lr_monitor::EventStatus,
        duration_ms: Option<u64>,
    ) -> String {
        if let Some(cb) = self.monitor_emit.read().as_ref() {
            cb(
                event_type,
                client_id,
                client_name,
                session_id,
                data,
                status,
                duration_ms,
            )
        } else {
            String::new()
        }
    }

    /// Set a request callback for a STDIO server
    ///
    /// This allows the server to send requests (like sampling/createMessage) to the client.
    /// The callback should process the request and return a response.
    ///
    /// # Arguments
    /// * `server_id` - The server ID to set the callback for
    /// * `callback` - The callback to invoke when requests are received from the server
    ///
    /// # Returns
    /// * `true` if the callback was set, `false` if the server is not a STDIO server
    pub fn set_request_callback(
        &self,
        server_id: &str,
        callback: crate::transport::StdioRequestCallback,
    ) -> bool {
        if let Some(transport) = self.stdio_transports.get(server_id) {
            transport.set_request_callback(callback);
            tracing::info!("Set request callback for STDIO server: {}", server_id);
            true
        } else if let Some(transport) = self.sse_transports.get(server_id) {
            transport.set_request_callback(callback);
            tracing::info!("Set request callback for SSE server: {}", server_id);
            true
        } else {
            tracing::debug!(
                "Skipping request callback - server {} has no active transport",
                server_id
            );
            false
        }
    }

    /// Register a notification handler for a specific server
    ///
    /// # Arguments
    /// * `server_id` - The server ID to register the handler for
    /// * `callback` - The callback to invoke when notifications are received
    ///
    /// # Returns
    /// * `HandlerId` - A unique ID that can be used to remove this handler later
    ///
    /// Note: Multiple handlers can be registered for the same server.
    pub fn on_notification(&self, server_id: &str, callback: NotificationCallback) -> HandlerId {
        let id = self
            .next_handler_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let handler = NotificationHandler { id, callback };

        self.notification_handlers
            .entry(server_id.to_string())
            .or_default()
            .push(handler);

        id
    }

    /// Dispatch a notification to all registered handlers
    ///
    /// # Arguments
    /// * `server_id` - The server ID that sent the notification
    /// * `notification` - The notification to dispatch
    pub(crate) fn dispatch_notification(&self, server_id: &str, notification: JsonRpcNotification) {
        if let Some(handlers) = self.notification_handlers.get(server_id) {
            for handler in handlers.iter() {
                (handler.callback)(server_id.to_string(), notification.clone());
            }
        }
    }

    /// Get the OAuth manager
    pub fn oauth_manager(&self) -> Arc<McpOAuthManager> {
        self.oauth_manager.clone()
    }

    /// Load server configurations from config
    pub fn load_configs(&self, configs: Vec<McpServerConfig>) {
        for config in configs {
            self.configs.insert(config.id.clone(), config);
        }
    }

    /// Add a server configuration
    ///
    /// A configuration carrying no capability snapshot keeps the one already
    /// remembered here when it still describes the server: the copy may have
    /// been read before a recent snapshot was persisted.
    pub fn add_config(&self, mut config: McpServerConfig) {
        if self
            .configs
            .get(&config.id)
            .is_some_and(|existing| !existing.same_connection(&config))
        {
            self.pool.forget(&config.id);
        }
        if config.capability_snapshot.is_none() {
            if let Some(existing) = self.configs.get(&config.id) {
                config.capability_snapshot = existing
                    .capability_snapshot
                    .clone()
                    .filter(|snapshot| snapshot.is_current_for(&config));
            }
        }
        self.configs.insert(config.id.clone(), config);
    }

    /// Remember what a server offered when it last initialised (in memory;
    /// persisting to the config file is the gateway's snapshot recorder's job).
    /// Returns `false` when the server is unknown.
    pub fn set_capability_snapshot(
        &self,
        server_id: &str,
        snapshot: Option<lr_config::UpstreamCapabilitySnapshot>,
    ) -> bool {
        if let Some(mut config) = self.configs.get_mut(server_id) {
            config.capability_snapshot = snapshot;
            true
        } else {
            false
        }
    }

    /// Remove a server configuration
    pub fn remove_config(&self, server_id: &str) {
        self.pool.forget(server_id);
        self.configs.remove(server_id);
    }

    /// Update a specific field in a server configuration
    pub fn set_config_enabled(&self, server_id: &str, enabled: bool) -> bool {
        if !enabled {
            self.pool.forget(server_id);
        }
        if let Some(mut config) = self.configs.get_mut(server_id) {
            config.enabled = enabled;
            true
        } else {
            false
        }
    }

    /// Get a server configuration
    pub fn get_config(&self, server_id: &str) -> Option<McpServerConfig> {
        self.configs.get(server_id).map(|c| c.clone())
    }

    /// List enabled server IDs without cloning transport and auth settings.
    pub(crate) fn enabled_server_ids(&self) -> Vec<String> {
        self.configs
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// List all server configurations.
    pub fn list_configs(&self) -> Vec<McpServerConfig> {
        self.configs
            .iter()
            .map(|entry| entry.value().clone())
            .collect()
    }

    /// Start an MCP server
    ///
    /// # Arguments
    /// * `server_id` - The server ID to start
    ///
    /// # Returns
    /// * Ok(()) if the server started successfully
    /// * Err if the server is not configured or failed to start
    pub async fn start_server(&self, server_id: &str) -> AppResult<()> {
        // Get server config
        let config = self
            .configs
            .get(server_id)
            .ok_or_else(|| AppError::Mcp(format!("Server not found: {}", server_id)))?
            .clone();

        if !config.enabled {
            return Err(AppError::Mcp(format!("Server is disabled: {}", server_id)));
        }

        tracing::info!("Starting MCP server: {} ({})", config.name, server_id);

        #[allow(deprecated)]
        let result = match config.transport {
            McpTransportType::Stdio => self.start_stdio_server(server_id, &config).await,
            McpTransportType::Sse | McpTransportType::HttpSse => {
                self.start_sse_server(server_id, &config).await
            }
            McpTransportType::WebSocket => self.start_websocket_server(server_id, &config).await,
        };

        if let Err(ref e) = result {
            self.emit_monitor_event(
                lr_monitor::MonitorEventType::McpServerEvent,
                None,
                None,
                None,
                lr_monitor::MonitorEventData::McpServerEvent {
                    server_id: server_id.to_string(),
                    server_name: Some(config.name.clone()),
                    action: "connection_failed".to_string(),
                    message: format!("{}", e),
                },
                lr_monitor::EventStatus::Error,
                None,
            );
            return result;
        }

        // Starting takes a while. What was disabled, edited or deleted in the
        // meantime does not run on with the settings it had.
        let current = self.get_config(server_id);
        if !current.is_some_and(|now| now.enabled && now.same_connection(&config)) {
            self.stop_if_running(server_id).await;
            return Err(AppError::Mcp(format!(
                "The settings of MCP server '{}' changed while it started",
                config.name
            )));
        }

        tracing::info!("MCP server started: {}", server_id);
        Ok(())
    }

    /// Start a STDIO MCP server
    async fn start_stdio_server(&self, server_id: &str, config: &McpServerConfig) -> AppResult<()> {
        // Parse STDIO command using shell-words (handles both new single-command and legacy formats)
        let (command, args, config_env) = config
            .transport_config
            .parse_stdio_command()
            .map_err(AppError::Mcp)?;

        // Build environment: shell env (PATH) -> config env -> auth env
        // Later entries override earlier ones, so user config takes precedence
        let mut env = shell_env_async().await;

        // Merge config environment variables
        for (key, value) in config_env {
            env.insert(key, value);
        }

        // Merge auth config environment variables (if specified)
        if let Some(lr_config::McpAuthConfig::EnvVars { env_refs }) = &config.auth_config {
            // Resolve env var values from keychain
            let keychain = lr_api_keys::CachedKeychain::auto()
                .unwrap_or_else(|_| lr_api_keys::CachedKeychain::system());
            for (var_name, ref_key) in env_refs {
                match keychain.get(lr_config::MCP_KEYRING_SERVICE, ref_key) {
                    Ok(Some(value)) => {
                        env.insert(var_name.clone(), value);
                    }
                    Ok(None) => {
                        tracing::warn!(
                            "Env var '{}' ref '{}' not found in keychain",
                            var_name,
                            ref_key
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Failed to read env var '{}' from keychain: {}",
                            var_name,
                            e
                        );
                    }
                }
            }
            tracing::debug!("Applied auth env vars for STDIO server: {}", server_id);
        }

        // Spawn the STDIO transport in the configured working directory
        // (defaults to the user's home directory).
        let cwd = config.transport_config.resolve_stdio_cwd();
        let transport = StdioTransport::spawn_in(command, args, env, cwd).await?;

        // Set up notification callback
        let server_id_for_callback = server_id.to_string();
        let manager_for_callback = self.clone();
        transport.set_notification_callback(Arc::new(move |notification| {
            manager_for_callback.dispatch_notification(&server_id_for_callback, notification);
        }));

        // Store the transport
        self.stdio_transports
            .insert(server_id.to_string(), Arc::new(transport));

        Ok(())
    }

    /// Start an SSE MCP server
    async fn start_sse_server(&self, server_id: &str, config: &McpServerConfig) -> AppResult<()> {
        // Extract SSE config
        let (url, mut headers) = match &config.transport_config {
            McpTransportConfig::Sse { url, headers }
            | McpTransportConfig::HttpSse { url, headers } => (url.clone(), headers.clone()),
            _ => {
                return Err(AppError::Mcp(
                    "Invalid transport config for SSE/HttpSse".to_string(),
                ))
            }
        };

        self.apply_auth_headers(server_id, config, &mut headers)
            .await?;

        // Connect to the SSE server
        let refresher = config
            .auth_config
            .as_ref()
            .map(|_| self.auth_refresher(server_id));
        let transport = SseTransport::connect_with_auth(url, headers, refresher).await?;

        // Set up notification callback
        let server_id_for_callback = server_id.to_string();
        let manager_for_callback = self.clone();
        transport.set_notification_callback(Arc::new(move |notification| {
            manager_for_callback.dispatch_notification(&server_id_for_callback, notification);
        }));

        // Store the transport
        self.sse_transports
            .insert(server_id.to_string(), Arc::new(transport));

        Ok(())
    }

    /// Start a WebSocket MCP server
    async fn start_websocket_server(
        &self,
        server_id: &str,
        config: &McpServerConfig,
    ) -> AppResult<()> {
        // Extract WebSocket config
        let (url, mut headers) = match &config.transport_config {
            McpTransportConfig::WebSocket { url, headers } => (url.clone(), headers.clone()),
            _ => {
                return Err(AppError::Mcp(
                    "Invalid transport config for WebSocket".to_string(),
                ))
            }
        };

        self.apply_auth_headers(server_id, config, &mut headers)
            .await?;

        // Connect to the WebSocket server
        let transport = WebSocketTransport::connect(url, headers).await?;

        // Set up notification callback
        let server_id_for_callback = server_id.to_string();
        let manager_for_callback = self.clone();
        transport.set_notification_callback(Arc::new(move |notification| {
            manager_for_callback.dispatch_notification(&server_id_for_callback, notification);
        }));

        // Store the transport
        self.websocket_transports
            .insert(server_id.to_string(), Arc::new(transport));

        Ok(())
    }

    /// Create a transport for a server (does NOT store globally or set callbacks).
    ///
    /// Returns an `Arc<dyn Transport>` suitable for per-session ownership.
    /// Callers are responsible for setting notification/request callbacks and closing
    /// the transport when done.
    pub async fn create_transport(&self, server_id: &str) -> AppResult<Arc<dyn Transport>> {
        self.create_transport_snapshot(server_id)
            .await
            .map(|(transport, _)| transport)
    }

    pub(crate) async fn create_transport_snapshot(
        &self,
        server_id: &str,
    ) -> AppResult<(Arc<dyn Transport>, McpServerConfig)> {
        self.create_transport_snapshot_in(server_id, None).await
    }

    pub(crate) async fn create_transport_snapshot_in(
        &self,
        server_id: &str,
        client_cwd: Option<&std::path::Path>,
    ) -> AppResult<(Arc<dyn Transport>, McpServerConfig)> {
        self.connect(server_id, client_cwd, false).await
    }

    /// A connection on which the server is expected to speak up by itself, so
    /// it must not sleep meanwhile.
    pub(crate) async fn create_listening_transport(
        &self,
        server_id: &str,
    ) -> AppResult<Arc<dyn Transport>> {
        let (transport, _) = self.connect(server_id, None, true).await?;
        Ok(transport)
    }

    async fn connect(
        &self,
        server_id: &str,
        client_cwd: Option<&std::path::Path>,
        awake: bool,
    ) -> AppResult<(Arc<dyn Transport>, McpServerConfig)> {
        let mut config = self
            .configs
            .get(server_id)
            .ok_or_else(|| AppError::Mcp(format!("Server not found: {}", server_id)))?
            .clone();

        if !config.enabled {
            return Err(AppError::Mcp(format!("Server is disabled: {}", server_id)));
        }

        // Keep the saved snapshot for configuration-change detection. The
        // session retains its client directory separately for recovery.
        let saved_config = config.clone();
        // A server for all clients has no place in the directory of one.
        let client_cwd = client_cwd.filter(|_| !config.share_connection);
        if let McpTransportConfig::Stdio { cwd, .. } = &mut config.transport_config {
            if let Some(dir) = client_cwd.filter(|dir| dir.is_absolute() && dir.is_dir()) {
                *cwd = Some(dir.to_string_lossy().into_owned());
            }
        }

        let transport: Arc<dyn Transport> = if ServerPool::handles(&saved_config) {
            self.lease(&saved_config, config, awake)
        } else {
            self.open(&config).await?
        };
        Ok((transport, saved_config))
    }

    /// `started_as` is the configuration with the directory to start it in.
    fn lease(
        &self,
        config: &McpServerConfig,
        started_as: McpServerConfig,
        awake: bool,
    ) -> Arc<Lease> {
        let manager = self.clone();
        let connector: Connector = Arc::new(move || {
            let (manager, config) = (manager.clone(), started_as.clone());
            Box::pin(async move { manager.open(&config).await })
        });
        let sign_in = self.oauth_manager.browser_login_generation(&config.id);
        self.pool.lease(config, sign_in, connector, awake)
    }

    /// Start the process or open the connection.
    async fn open(&self, config: &McpServerConfig) -> AppResult<Arc<dyn Transport>> {
        #[allow(deprecated)]
        match config.transport {
            McpTransportType::Stdio => self.create_stdio_transport_impl(&config.id, config).await,
            McpTransportType::Sse | McpTransportType::HttpSse => {
                self.create_sse_transport_impl(&config.id, config).await
            }
            McpTransportType::WebSocket => {
                self.create_websocket_transport_impl(&config.id, config)
                    .await
            }
        }
    }

    /// Create transports for multiple servers in parallel.
    ///
    /// Returns a `SessionTransportSet` with all successfully created transports,
    /// plus a list of failures.
    pub async fn create_transports(
        &self,
        server_ids: &[String],
        timeout: std::time::Duration,
    ) -> (
        crate::transport::SessionTransportSet,
        Vec<crate::gateway::types::ServerFailure>,
    ) {
        self.create_transports_in(server_ids, timeout, None).await
    }

    pub async fn create_transports_in(
        &self,
        server_ids: &[String],
        timeout: std::time::Duration,
        client_cwd: Option<&std::path::Path>,
    ) -> (
        crate::transport::SessionTransportSet,
        Vec<crate::gateway::types::ServerFailure>,
    ) {
        use crate::gateway::types::ServerFailure;
        use crate::transport::session_transport_set::{SessionTransportSet, CONNECTING};

        let transport_set = SessionTransportSet::new();
        self.session_failures
            .retain(|_, state| state.strong_count() > 0);
        self.session_failures.insert(
            uuid::Uuid::new_v4().to_string(),
            Arc::downgrade(&transport_set.failures),
        );
        let cache = self.health_cache.clone();
        let names: HashMap<String, String> = self
            .list_configs()
            .into_iter()
            .map(|c| (c.id, c.name))
            .collect();
        let sessions = self.session_failures.clone();
        transport_set.set_failure_callback(Arc::new(move |id, error| {
            if let Some(cache) = cache.read().as_ref() {
                let error = error.map(str::to_string).or_else(|| {
                    sessions.iter().find_map(|entry| {
                        entry.value().upgrade().and_then(|state| {
                            let state = state.read();
                            let mut errors = state.get(id)?.values();
                            errors.find(|error| *error != CONNECTING).cloned()
                        })
                    })
                });
                let name = names.get(id).cloned().unwrap_or_else(|| id.to_string());
                let item = match error {
                    Some(error) => lr_providers::health_cache::ItemHealth::unhealthy(name, error),
                    None => lr_providers::health_cache::ItemHealth::healthy(name, None),
                };
                cache.update_mcp_server(id, item);
            }
        }));
        for id in server_ids {
            transport_set.record_connecting(id);
        }
        let mut failures = Vec::new();

        let futures: Vec<_> = server_ids
            .iter()
            .map(|server_id| {
                let server_id = server_id.clone();
                let manager = self.clone();
                let server_name = self
                    .get_config(&server_id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| server_id.clone());
                async move {
                    tracing::info!("Creating transport for MCP server '{}'...", server_name);
                    let start = std::time::Instant::now();
                    let login_generation =
                        manager.oauth_manager.browser_login_generation(&server_id);
                    let result = tokio::time::timeout(
                        timeout,
                        manager.create_transport_snapshot_in(&server_id, client_cwd),
                    )
                    .await;
                    manager.report_startup_phase(
                        &server_id,
                        "transport_connect",
                        start.elapsed().as_millis() as u64,
                        matches!(&result, Ok(Ok(_))),
                    );
                    tracing::info!(
                        "Transport creation for '{}' completed in {:?}: {}",
                        server_name,
                        start.elapsed(),
                        match &result {
                            Ok(Ok(_)) => "success".to_string(),
                            Ok(Err(e)) => format!("error: {}", e),
                            Err(_) => "TIMEOUT".to_string(),
                        }
                    );
                    (server_id, login_generation, result)
                }
            })
            .collect();

        let results = futures::future::join_all(futures).await;

        for (server_id, login_generation, result) in results {
            match result {
                Ok(Ok((transport, config))) => {
                    transport_set.insert_configured(server_id, transport, config, login_generation);
                }
                Ok(Err(e)) => {
                    failures.push(ServerFailure {
                        server_id,
                        error: e.to_string(),
                    });
                }
                Err(_) => {
                    failures.push(ServerFailure {
                        server_id,
                        error: format!("Server startup timed out after {}s", timeout.as_secs()),
                    });
                }
            }
        }

        for failure in &failures {
            transport_set.record_failure(
                &failure.server_id,
                "_connect",
                &format!("MCP connection could not start: {}", failure.error),
            );
        }
        (transport_set, failures)
    }

    /// Internal: create a STDIO transport without storing or setting callbacks.
    async fn create_stdio_transport_impl(
        &self,
        server_id: &str,
        config: &McpServerConfig,
    ) -> AppResult<Arc<dyn Transport>> {
        let (command, args, config_env) = config
            .transport_config
            .parse_stdio_command()
            .map_err(AppError::Mcp)?;

        let mut env = shell_env_async().await;
        for (key, value) in config_env {
            env.insert(key, value);
        }

        if let Some(lr_config::McpAuthConfig::EnvVars { env_refs }) = &config.auth_config {
            let keychain = lr_api_keys::CachedKeychain::auto()
                .unwrap_or_else(|_| lr_api_keys::CachedKeychain::system());
            for (var_name, ref_key) in env_refs {
                match keychain.get(lr_config::MCP_KEYRING_SERVICE, ref_key) {
                    Ok(Some(value)) => {
                        env.insert(var_name.clone(), value);
                    }
                    Ok(None) => {
                        tracing::warn!(
                            "Env var '{}' ref '{}' not found in keychain",
                            var_name,
                            ref_key
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Failed to read env var '{}' from keychain: {}",
                            var_name,
                            e
                        );
                    }
                }
            }
            tracing::debug!("Applied auth env vars for STDIO server: {}", server_id);
        }

        let cwd = config.transport_config.resolve_stdio_cwd();
        let transport = StdioTransport::spawn_in(command, args, env, cwd).await?;
        Ok(Arc::new(transport))
    }

    /// Internal: create an SSE transport without storing or setting callbacks.
    async fn create_sse_transport_impl(
        &self,
        server_id: &str,
        config: &McpServerConfig,
    ) -> AppResult<Arc<dyn Transport>> {
        let (url, mut headers) = match &config.transport_config {
            McpTransportConfig::Sse { url, headers }
            | McpTransportConfig::HttpSse { url, headers } => (url.clone(), headers.clone()),
            _ => {
                return Err(AppError::Mcp(
                    "Invalid transport config for SSE/HttpSse".to_string(),
                ))
            }
        };

        self.apply_auth_headers(server_id, config, &mut headers)
            .await?;

        let refresher = config
            .auth_config
            .as_ref()
            .map(|_| self.auth_refresher(server_id));
        let transport = SseTransport::connect_with_auth(url, headers, refresher).await?;
        Ok(Arc::new(transport))
    }

    /// Internal: create a WebSocket transport without storing or setting callbacks.
    async fn create_websocket_transport_impl(
        &self,
        server_id: &str,
        config: &McpServerConfig,
    ) -> AppResult<Arc<dyn Transport>> {
        let (url, mut headers) = match &config.transport_config {
            McpTransportConfig::WebSocket { url, headers } => (url.clone(), headers.clone()),
            _ => {
                return Err(AppError::Mcp(
                    "Invalid transport config for WebSocket".to_string(),
                ))
            }
        };

        self.apply_auth_headers(server_id, config, &mut headers)
            .await?;

        let transport = WebSocketTransport::connect(url, headers).await?;
        Ok(Arc::new(transport))
    }

    /// Apply auth config to HTTP headers (shared by SSE and WebSocket transports).
    async fn apply_auth_headers(
        &self,
        server_id: &str,
        config: &McpServerConfig,
        headers: &mut HashMap<String, String>,
    ) -> AppResult<()> {
        self.apply_auth_headers_with(server_id, config, headers, None)
            .await
    }

    /// Build a callback that re-resolves a server's auth headers after a
    /// 401, replacing the browser-OAuth token that was rejected even if it
    /// looks unexpired.
    fn auth_refresher(&self, server_id: &str) -> crate::transport::sse::AuthRefresher {
        let manager = self.clone();
        let server_id = server_id.to_string();
        Arc::new(move |rejected: Option<String>| {
            let manager = manager.clone();
            let server_id = server_id.clone();
            Box::pin(async move {
                let config = manager
                    .get_config(&server_id)
                    .ok_or_else(|| AppError::Mcp(format!("Server not found: {}", server_id)))?;
                if rejected.is_none()
                    && !matches!(
                        config.auth_config,
                        Some(lr_config::McpAuthConfig::OAuthBrowser { .. })
                    )
                {
                    return Ok(HashMap::new());
                }
                let mut headers = HashMap::new();
                manager
                    .apply_auth_headers_with(&server_id, &config, &mut headers, rejected.as_deref())
                    .await?;
                Ok(headers)
            })
        })
    }

    /// `rejected` is the `Authorization` header the server refused, if any.
    async fn apply_auth_headers_with(
        &self,
        server_id: &str,
        config: &McpServerConfig,
        headers: &mut HashMap<String, String>,
        rejected: Option<&str>,
    ) -> AppResult<()> {
        let Some(auth_config) = &config.auth_config else {
            return Ok(());
        };

        match auth_config {
            lr_config::McpAuthConfig::BearerToken { token_ref } => {
                let keychain = lr_api_keys::CachedKeychain::auto()
                    .unwrap_or_else(|_| lr_api_keys::CachedKeychain::system());
                let account_name = lr_config::mcp_bearer_token_account(&config.id);
                let mut token = keychain
                    .get(lr_config::MCP_KEYRING_SERVICE, &account_name)
                    .ok()
                    .flatten();
                // Marketplace installs before 0.0.155 stored the token under
                // the bare server id.
                if token.is_none() && token_ref == lr_config::LEGACY_PENDING_BEARER_TOKEN_REF {
                    token = keychain
                        .get(lr_config::MCP_KEYRING_SERVICE, &config.id)
                        .ok()
                        .flatten();
                }
                if let Some(token) = token {
                    headers.insert("Authorization".to_string(), format!("Bearer {}", token));
                    tracing::debug!("Applied bearer token auth for server: {}", server_id);
                } else {
                    tracing::warn!("Bearer token not found in keychain for MCP server");
                }
            }
            lr_config::McpAuthConfig::CustomHeaders { header_refs } => {
                let keychain = lr_api_keys::CachedKeychain::auto()
                    .unwrap_or_else(|_| lr_api_keys::CachedKeychain::system());
                for (header_name, ref_key) in header_refs {
                    match keychain.get(lr_config::MCP_KEYRING_SERVICE, ref_key) {
                        Ok(Some(value)) => {
                            headers.insert(header_name.clone(), value);
                        }
                        Ok(None) => {
                            tracing::warn!(
                                "Header '{}' ref '{}' not found in keychain",
                                header_name,
                                ref_key
                            );
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Failed to read header '{}' from keychain: {}",
                                header_name,
                                e
                            );
                        }
                    }
                }
                tracing::debug!("Applied custom headers auth for server: {}", server_id);
            }
            lr_config::McpAuthConfig::OAuth {
                client_id,
                client_secret_ref,
                token_url,
                scopes,
                ..
            } => {
                let keychain = lr_api_keys::CachedKeychain::auto()
                    .unwrap_or_else(|_| lr_api_keys::CachedKeychain::system());

                let client_secret = match keychain
                    .get(lr_config::MCP_KEYRING_SERVICE, client_secret_ref)
                {
                    Ok(Some(secret)) => secret,
                    Ok(None) => {
                        let msg =
                            format!("OAuth client secret not found for server: {}", server_id);
                        tracing::warn!("OAuth client secret not found in keychain for MCP server");
                        return Err(AppError::Mcp(msg));
                    }
                    Err(e) => {
                        let msg = format!("Failed to retrieve OAuth client secret: {}", e);
                        tracing::error!("{}", msg);
                        return Err(e);
                    }
                };

                let client = reqwest::Client::builder()
                    .connect_timeout(std::time::Duration::from_secs(10))
                    .timeout(std::time::Duration::from_secs(30))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .expect("MCP OAuth token client");
                let mut form_params = vec![
                    ("grant_type", "client_credentials"),
                    ("client_id", client_id.as_str()),
                    ("client_secret", client_secret.as_str()),
                ];
                let scopes_str = scopes.join(" ");
                if !scopes.is_empty() {
                    form_params.push(("scope", scopes_str.as_str()));
                }

                let token_response = client
                    .post(token_url)
                    .form(&form_params)
                    .send()
                    .await
                    .map_err(|e| {
                        AppError::Mcp(format!("OAuth token request failed: {}", e.without_url()))
                    })?;

                if !token_response.status().is_success() {
                    let status = token_response.status();
                    let body = token_response.text().await.unwrap_or_default();
                    return Err(AppError::Mcp(format!(
                        "OAuth token request failed with status {}: {}",
                        status, body
                    )));
                }

                let token_json: serde_json::Value = token_response.json().await.map_err(|e| {
                    AppError::Mcp(format!("Failed to parse OAuth token response: {}", e))
                })?;

                let access_token = token_json
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        AppError::Mcp("OAuth response missing access_token".to_string())
                    })?;

                headers.insert(
                    "Authorization".to_string(),
                    format!("Bearer {}", access_token),
                );
                tracing::info!("Applied OAuth token for server: {}", server_id);
            }
            auth @ lr_config::McpAuthConfig::OAuthBrowser { .. } => {
                let resource_url = match &config.transport_config {
                    McpTransportConfig::Sse { url, .. }
                    | McpTransportConfig::HttpSse { url, .. } => url,
                    _ => {
                        return Err(AppError::Mcp(
                            "Browser OAuth requires HTTP transport".into(),
                        ))
                    }
                };
                let token = if let Some(rejected) = rejected {
                    let rejected = rejected.strip_prefix("Bearer ").unwrap_or(rejected);
                    self.oauth_manager
                        .refresh_browser_token(&config.id, auth, resource_url, rejected)
                        .await?
                } else {
                    self.oauth_manager
                        .get_browser_token(&config.id, auth, resource_url)
                        .await?
                };
                headers.insert("Authorization".to_string(), format!("Bearer {token}"));
            }
            _ => {
                tracing::debug!("No applicable auth config for server: {}", server_id);
            }
        }

        Ok(())
    }

    /// Stop an MCP server
    ///
    /// # Arguments
    /// * `server_id` - The server ID to stop
    ///
    /// # Returns
    /// * Ok(()) if the server stopped successfully
    /// * Err if the server is not running or failed to stop
    pub async fn stop_server(&self, server_id: &str) -> AppResult<()> {
        tracing::info!("Stopping MCP server: {}", server_id);

        // Try to stop STDIO transport
        if let Some((_, transport)) = self.stdio_transports.remove(server_id) {
            transport.close().await?;
            tracing::info!("MCP STDIO server stopped: {}", server_id);
            return Ok(());
        }

        // Try to stop SSE transport
        if let Some((_, transport)) = self.sse_transports.remove(server_id) {
            transport.close().await?;
            tracing::info!("MCP SSE server stopped: {}", server_id);
            return Ok(());
        }

        // Try to stop WebSocket transport
        if let Some((_, transport)) = self.websocket_transports.remove(server_id) {
            transport.close().await?;
            tracing::info!("MCP WebSocket server stopped: {}", server_id);
            return Ok(());
        }

        // Server not running
        Err(AppError::Mcp(format!("Server not running: {}", server_id)))
    }

    /// Stop the connection this manager holds to a server, if there is one, so
    /// that nothing goes on with settings that no longer apply. The one that
    /// clients share ends too. Other sessions have connections of their own.
    pub async fn stop_if_running(&self, server_id: &str) {
        self.pool.forget(server_id);
        if !self.is_running(server_id) {
            return;
        }
        if let Err(e) = self.stop_server(server_id).await {
            tracing::warn!("Failed to stop MCP server {server_id}: {e}");
        }
    }

    /// The connection to a running server. It is taken out of the map, which
    /// stays locked while an entry is borrowed: a request waiting for its
    /// answer would hold up the thread that stops the server.
    fn transport(&self, server_id: &str) -> Option<Arc<dyn Transport>> {
        if let Some(transport) = self.stdio_transports.get(server_id) {
            return Some(transport.clone());
        }
        if let Some(transport) = self.sse_transports.get(server_id) {
            return Some(transport.clone());
        }
        let transport = self.websocket_transports.get(server_id)?;
        Some(transport.clone())
    }

    /// Send a JSON-RPC request to an MCP server
    ///
    /// # Arguments
    /// * `server_id` - The server ID to send the request to
    /// * `request` - The JSON-RPC request
    ///
    /// # Returns
    /// * The JSON-RPC response from the server
    pub async fn send_request(
        &self,
        server_id: &str,
        request: JsonRpcRequest,
    ) -> AppResult<JsonRpcResponse> {
        match self.transport(server_id) {
            Some(transport) => transport.send_request(request).await,
            None => Err(AppError::Mcp(format!("Server not running: {}", server_id))),
        }
    }

    /// Check if a server's transport supports streaming
    ///
    /// # Arguments
    /// * `server_id` - The server ID to check
    ///
    /// # Returns
    /// * `true` if the transport supports streaming, `false` otherwise
    pub fn supports_streaming(&self, server_id: &str) -> bool {
        // Check STDIO transport
        if let Some(transport) = self.stdio_transports.get(server_id) {
            return transport.supports_streaming();
        }

        // Check SSE transport
        if let Some(transport) = self.sse_transports.get(server_id) {
            return transport.supports_streaming();
        }

        // Check WebSocket transport
        if let Some(transport) = self.websocket_transports.get(server_id) {
            return transport.supports_streaming();
        }

        false
    }

    /// Send a streaming request to an MCP server
    ///
    /// # Arguments
    /// * `server_id` - The server ID to send the request to
    /// * `request` - The JSON-RPC request to send
    ///
    /// # Returns
    /// * A stream of chunks representing the response
    pub async fn stream_request(
        &self,
        server_id: &str,
        request: JsonRpcRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<StreamingChunk>> + Send>>> {
        match self.transport(server_id) {
            Some(transport) => transport.stream_request(request).await,
            None => Err(AppError::Mcp(format!("Server not running: {}", server_id))),
        }
    }

    /// Get the health status of an MCP server
    ///
    /// # Arguments
    /// * `server_id` - The server ID to check
    ///
    /// # Returns
    /// * The health status
    pub async fn get_server_health(&self, server_id: &str) -> McpServerHealth {
        let config = self.get_config(server_id);

        // Check if there's a UI-managed global transport still alive
        let has_live_global_transport = self
            .stdio_transports
            .get(server_id)
            .is_some_and(|t| t.is_alive())
            || self
                .sse_transports
                .get(server_id)
                .is_some_and(|t| t.is_healthy())
            || self
                .websocket_transports
                .get(server_id)
                .is_some_and(|t| t.is_healthy());

        // A transport that exists but is no longer alive means a running server
        // went away, as opposed to a server that simply hasn't been started.
        let had_dead_transport = !has_live_global_transport
            && (self.stdio_transports.contains_key(server_id)
                || self.sse_transports.contains_key(server_id)
                || self.websocket_transports.contains_key(server_id));

        // Server health describes current availability, not historical failures
        // on independent client sessions. Always probe the server, even when a
        // client previously failed to initialize. Session diagnostics and their
        // per-operation recovery remain owned by SessionTransportSet.
        // A live process/socket alone does not prove protocol availability.
        let (status, latency_ms, error) = if has_live_global_transport {
            // Global transports are opened without an MCP handshake and may
            // retain an expired upstream session. Probe a fresh initialized
            // connection, independently of UI/client-owned transport state.
            let (status, latency, error) = self.check_protocol_readiness(server_id).await;
            if status == HealthStatus::Ready {
                (HealthStatus::Healthy, latency, None)
            } else {
                (status, latency, error)
            }
        } else {
            // Clean up any dead global transports before the readiness check
            if self
                .stdio_transports
                .get(server_id)
                .is_some_and(|t| !t.is_alive())
            {
                self.stdio_transports.remove(server_id);
            }
            if self
                .sse_transports
                .get(server_id)
                .is_some_and(|t| !t.is_healthy())
            {
                self.sse_transports.remove(server_id);
            }
            if self
                .websocket_transports
                .get(server_id)
                .is_some_and(|t| !t.is_healthy())
            {
                self.websocket_transports.remove(server_id);
            }
            self.check_server_readiness(&config).await
        };

        let server_name = config
            .map(|c| c.name)
            .unwrap_or_else(|| "Unknown".to_string());

        // Emit a monitor event when the server can't be reached or started
        if status == HealthStatus::Unhealthy {
            if let Some(ref err_msg) = error {
                let (action, message) = if had_dead_transport {
                    (
                        "disconnected",
                        format!(
                            "{server_name} was running but stopped responding, and restarting it failed: {err_msg}"
                        ),
                    )
                } else {
                    (
                        "health_check_failed",
                        format!("Health check failed for {server_name}: {err_msg}"),
                    )
                };
                self.emit_monitor_event(
                    lr_monitor::MonitorEventType::McpServerEvent,
                    None,
                    None,
                    None,
                    lr_monitor::MonitorEventData::McpServerEvent {
                        server_id: server_id.to_string(),
                        server_name: Some(server_name.clone()),
                        action: action.to_string(),
                        message,
                    },
                    lr_monitor::EventStatus::Error,
                    None,
                );
            }
        }

        McpServerHealth {
            server_id: server_id.to_string(),
            server_name,
            status,
            latency_ms,
            error,
            last_check: chrono::Utc::now(),
        }
    }

    /// Check a non-running server through an isolated authenticated MCP handshake.
    /// Arbitrary process output or HTTP reachability alone is insufficient.
    async fn check_server_readiness(
        &self,
        config: &Option<McpServerConfig>,
    ) -> (HealthStatus, Option<u64>, Option<String>) {
        let Some(config) = config else {
            return (
                HealthStatus::Unknown,
                None,
                Some("Server not configured".to_string()),
            );
        };

        self.check_protocol_readiness(&config.id).await
    }

    /// Authenticate and perform a real MCP handshake and catalog request.
    /// HEAD (even HTTP 401/500) used to count as Ready without credentials.
    async fn check_protocol_readiness(
        &self,
        server_id: &str,
    ) -> (HealthStatus, Option<u64>, Option<String>) {
        if let Some(config) = self
            .get_config(server_id)
            .filter(|config| config.enabled && ServerPool::handles(config))
        {
            return self.check_pooled(&config).await;
        }
        let start = std::time::Instant::now();
        // Owning the temporary transport in a set guarantees cleanup even
        // when the outer deadline cancels the handshake/discovery future.
        let transports = crate::transport::SessionTransportSet::new();
        let mut operation = "connect";
        let probe = async {
            let transport = self
                .create_transport(server_id)
                .await
                .map_err(|e| AppError::Mcp(format!("connect: {e}")))?;
            transports.insert(server_id.to_string(), transport);
            operation = "initialize";
            let initialize = JsonRpcRequest::with_id(
                0,
                "initialize".into(),
                Some(serde_json::json!({
                    "protocolVersion": crate::protocol::MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "localrouter-health-check", "version": "1"}
                })),
            );
            let response = transports
                .send_request(server_id, initialize)
                .await
                .map_err(|e| AppError::Mcp(format!("initialize: {e}")))?;
            let capabilities = if response.error.is_some() {
                // Stateless backends reject initialize. Negotiate discovery
                // before deciding they are down, as the gateway does.
                operation = "server/discover";
                let discover = JsonRpcRequest::with_id(
                    1,
                    "server/discover".into(),
                    Some(serde_json::json!({
                        "_meta": {crate::protocol::meta_keys::PROTOCOL_VERSION: crate::protocol::MCP_PROTOCOL_VERSION_STATELESS}
                    })),
                );
                let discovered =
                    transports
                        .send_request(server_id, discover)
                        .await
                        .map_err(|e| {
                            AppError::Mcp(format!(
                                "initialize rejected: {}; server/discover: {e}",
                                serde_json::to_string(&response.error).unwrap_or_default()
                            ))
                        })?;
                if let Some(error) = &discovered.error {
                    return Err(AppError::Mcp(format!(
                        "initialize rejected: {}; server/discover rejected: {}",
                        serde_json::to_string(&response.error).unwrap_or_default(),
                        serde_json::to_string(error).unwrap_or_default(),
                    )));
                }
                let value = discovered
                    .result
                    .ok_or_else(|| AppError::Mcp("server/discover: missing result".into()))?;
                if !value
                    .get("protocolVersions")
                    .and_then(|v| v.as_array())
                    .is_some_and(|versions| {
                        versions.iter().any(|v| {
                            v.as_str() == Some(crate::protocol::MCP_PROTOCOL_VERSION_STATELESS)
                        })
                    })
                {
                    return Err(AppError::Mcp(format!(
                        "server/discover: no supported protocol in {value}"
                    )));
                }
                transports.set_revision(server_id, crate::protocol::ProtocolRevision::V2026_07_28);
                serde_json::from_value::<crate::gateway::types::ServerCapabilities>(
                    value.get("capabilities").cloned().unwrap_or_default(),
                )
                .map_err(|e| {
                    AppError::Mcp(format!(
                        "server/discover: invalid capabilities: {e}; result: {value}"
                    ))
                })?
            } else {
                let value = response.result.unwrap_or_default();
                let initialized: crate::gateway::types::InitializeResult =
                    serde_json::from_value(value.clone()).map_err(|e| {
                        AppError::Mcp(format!(
                            "initialize: invalid response: {e}; result: {value}"
                        ))
                    })?;
                operation = "notifications/initialized";
                transports
                    .send_request(
                        server_id,
                        JsonRpcRequest::new(None, "notifications/initialized".into(), None),
                    )
                    .await
                    .map_err(|e| AppError::Mcp(format!("notifications/initialized: {e}")))?;
                initialized.capabilities
            };
            if capabilities.tools.is_some() {
                operation = "tools/list";
                let response = transports
                    .send_request(
                        server_id,
                        JsonRpcRequest::with_id(1, "tools/list".into(), None),
                    )
                    .await
                    .map_err(|e| AppError::Mcp(format!("tools/list: {e}")))?;
                validate_health_tools_response(&response)?;
            }
            Ok::<(), AppError>(())
        };
        let result = tokio::time::timeout(std::time::Duration::from_secs(20), probe).await;
        let elapsed = start.elapsed();
        transports.close_all().await;
        match result {
            Ok(Ok(())) => (
                HealthStatus::Ready,
                Some(elapsed.as_millis() as u64),
                Some("MCP handshake verified; client sessions connect independently".into()),
            ),
            Ok(Err(error)) => (
                HealthStatus::Unhealthy,
                Some(elapsed.as_millis() as u64),
                Some(format!("Authenticated MCP health check failed: {error}")),
            ),
            Err(_) => (
                HealthStatus::Unhealthy,
                None,
                Some(format!(
                    "Authenticated MCP health check timed out after 20s during {operation}"
                )),
            ),
        }
    }

    /// A server that sleeps is left alone if its last start went well. Else
    /// the check is what starts it, which also tells clients its tools.
    async fn check_pooled(
        &self,
        config: &McpServerConfig,
    ) -> (HealthStatus, Option<u64>, Option<String>) {
        let sign_in = self.oauth_manager.browser_login_generation(&config.id);
        if self.pool.may_sleep_on(config, sign_in) {
            let message = "Starts when one of its tools is used";
            return (HealthStatus::Ready, None, Some(message.into()));
        }
        let start = std::time::Instant::now();
        let lease = self.lease(config, config.clone(), false);
        let limit = std::time::Duration::from_secs(60);
        let result = tokio::time::timeout(limit, async {
            match ServerPool::check(&lease).await? {
                Some(tools) => validate_health_tools_response(&tools),
                None => Ok(()),
            }
        })
        .await;
        let elapsed = start.elapsed().as_millis() as u64;
        let _ = lease.close().await;
        match result {
            Ok(Ok(())) => (
                HealthStatus::Ready,
                Some(elapsed),
                Some("MCP handshake verified".into()),
            ),
            Ok(Err(error)) => (
                HealthStatus::Unhealthy,
                Some(elapsed),
                Some(format!("Authenticated MCP health check failed: {error}")),
            ),
            Err(_) => (
                HealthStatus::Unhealthy,
                None,
                Some("Authenticated MCP health check timed out after 60s".into()),
            ),
        }
    }

    /// Get health status for all servers
    pub async fn get_all_health(&self) -> Vec<McpServerHealth> {
        let mut health_statuses = Vec::new();

        for entry in self.configs.iter() {
            let server_id = entry.key();
            let health = self.get_server_health(server_id).await;
            health_statuses.push(health);
        }

        health_statuses
    }

    /// Check if a server is running
    pub fn is_running(&self, server_id: &str) -> bool {
        self.stdio_transports.contains_key(server_id)
            || self.sse_transports.contains_key(server_id)
            || self.websocket_transports.contains_key(server_id)
    }
}

/// Preserve the upstream JSON-RPC error (including code/data) or malformed
/// result so monitoring can explain why catalog discovery failed.
fn validate_health_tools_response(response: &JsonRpcResponse) -> AppResult<()> {
    if let Some(error) = &response.error {
        return Err(AppError::Mcp(format!(
            "tools/list rejected: {}",
            serde_json::to_string(error).unwrap_or_default()
        )));
    }
    if !response
        .result
        .as_ref()
        .is_some_and(|v| v.get("tools").is_some_and(serde_json::Value::is_array))
    {
        return Err(AppError::Mcp(format!(
            "tools/list: expected a tools array; result: {}",
            response.result.as_ref().unwrap_or(&serde_json::Value::Null)
        )));
    }
    Ok(())
}

impl Default for McpServerManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_config::McpServerConfig;
    use std::collections::HashMap;

    async fn health_fixture() -> (
        McpServerManager,
        String,
        Arc<std::sync::atomic::AtomicBool>,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::{
            http::{HeaderMap, StatusCode},
            routing::get,
            Json, Router,
        };
        let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let state = broken.clone();
        let app = Router::new().route("/mcp", get(|| async { StatusCode::METHOD_NOT_ALLOWED }).post(
            move |headers: HeaderMap, Json(request): Json<JsonRpcRequest>| {
                let state = state.clone();
                async move {
                    use axum::response::IntoResponse;
                    if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some("Bearer health-fixture") {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let result = match request.method.as_str() {
                        "initialize" => serde_json::json!({"protocolVersion":"2025-11-25", "capabilities":{"tools":{}}, "serverInfo":{"name":"fixture","version":"1"}}),
                        "tools/list" if state.load(std::sync::atomic::Ordering::Relaxed) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        "tools/list" if !headers.contains_key("mcp-session-id") => {
                            return Json(JsonRpcResponse::error(request.id.unwrap_or_default(), crate::protocol::JsonRpcError::invalid_request("Session not initialized"))).into_response();
                        }
                        "tools/list" => serde_json::json!({"tools":[]}),
                        _ => serde_json::json!({}),
                    };
                    let mut response = Json(JsonRpcResponse::success(request.id.unwrap_or_default(), result)).into_response();
                    response.headers_mut().insert("mcp-session-id", "health-session".parse().unwrap());
                    response
                }
            }
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let manager = McpServerManager::new_for_test();
        let config = McpServerConfig::new(
            "fixture".into(),
            McpTransportType::HttpSse,
            McpTransportConfig::HttpSse {
                url,
                headers: HashMap::from([("Authorization".into(), "Bearer health-fixture".into())]),
            },
        );
        let id = config.id.clone();
        manager.add_config(config);
        (manager, id, broken, task)
    }

    #[tokio::test]
    async fn remote_health_requires_authenticated_mcp_discovery() {
        let (manager, id, broken, task) = health_fixture().await;
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        broken.store(true, std::sync::atomic::Ordering::Relaxed);
        let failed = manager.get_server_health(&id).await;
        assert_eq!(failed.status, HealthStatus::Unhealthy);
        let error = failed.error.unwrap();
        assert!(error.contains("tools/list"), "{error}");
        assert!(error.contains("503"), "{error}");
        assert!(!error.contains("health-fixture"));
        broken.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        let mut config = manager.get_config(&id).unwrap();
        if let McpTransportConfig::HttpSse { headers, .. } = &mut config.transport_config {
            headers.clear();
        }
        manager.add_config(config);
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Unhealthy
        );
        task.abort();
    }

    #[test]
    fn health_tools_errors_preserve_code_message_data_and_malformed_result() {
        let response: JsonRpcResponse = serde_json::from_value(serde_json::json!({
            "jsonrpc":"2.0", "id":1,
            "error":{"code":-32000, "message":"Datadog permission denied", "data":{"reason":"missing ddsql scope"}}
        })).unwrap();
        let error = validate_health_tools_response(&response)
            .unwrap_err()
            .to_string();
        for detail in [
            "tools/list",
            "-32000",
            "Datadog permission denied",
            "missing ddsql scope",
        ] {
            assert!(error.contains(detail), "{error}");
        }
        let response =
            JsonRpcResponse::success(serde_json::json!(1), serde_json::json!({"unexpected":true}));
        let error = validate_health_tools_response(&response)
            .unwrap_err()
            .to_string();
        assert!(error.contains("expected a tools array"));
        assert!(error.contains("unexpected"));
    }

    #[tokio::test]
    async fn health_monitor_preserves_failed_operation_and_transport_error() {
        let (manager, id, broken, task) = health_fixture().await;
        let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let captured = events.clone();
        manager.set_monitor_emit(Arc::new(move |_, _, _, _, data, _, _| {
            captured.lock().push(data);
            "test-event".into()
        }));
        manager.start_server(&id).await.unwrap();
        broken.store(true, std::sync::atomic::Ordering::Relaxed);
        let failed = manager.get_server_health(&id).await;
        assert_eq!(failed.status, HealthStatus::Unhealthy);
        {
            let events = events.lock();
            let lr_monitor::MonitorEventData::McpServerEvent { message, .. } =
                events.last().unwrap()
            else {
                panic!("missing health event")
            };
            assert!(message.contains("tools/list"), "{message}");
            assert!(message.contains("503"), "{message}");
            assert!(message.contains(failed.error.as_ref().unwrap()));
            assert!(!message.contains("could not start"));
        }
        manager.stop_server(&id).await.unwrap();
        task.abort();
    }

    /// A server that takes a while to connect to, and longer to answer a
    /// request. Every arrival adds a permit.
    async fn slow_fixture() -> (
        McpServerManager,
        String,
        Arc<tokio::sync::Semaphore>,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::{http::StatusCode, routing::get, Router};
        let arrived = Arc::new(tokio::sync::Semaphore::new(0));
        let answer = |millis: u64, status: StatusCode| {
            let arrived = arrived.clone();
            move || async move {
                arrived.add_permits(1);
                tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
                status
            }
        };
        let app = Router::new().route(
            "/mcp",
            get(answer(300, StatusCode::METHOD_NOT_ALLOWED))
                .post(answer(5000, StatusCode::SERVICE_UNAVAILABLE)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let manager = McpServerManager::new_for_test();
        let config = McpServerConfig::new(
            "slow".into(),
            McpTransportType::HttpSse,
            McpTransportConfig::HttpSse {
                url,
                headers: HashMap::new(),
            },
        );
        let id = config.id.clone();
        manager.add_config(config);
        (manager, id, arrived, task)
    }

    #[tokio::test]
    async fn a_server_disabled_while_it_starts_does_not_run() {
        let (manager, id, arrived, task) = slow_fixture().await;
        let (start, disable) = tokio::join!(manager.start_server(&id), async {
            arrived.acquire().await.unwrap().forget();
            manager.set_config_enabled(&id, false)
        });
        assert!(disable);
        let error = start.unwrap_err().to_string();
        assert!(error.contains("changed while it started"), "{error}");
        assert!(!manager.is_running(&id));
        task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stopping_does_not_wait_for_an_open_request() {
        let (manager, id, arrived, task) = slow_fixture().await;
        manager.start_server(&id).await.unwrap();
        arrived.acquire().await.unwrap().forget();
        let (asking, server) = (manager.clone(), id.clone());
        let request = tokio::spawn(async move {
            let request = JsonRpcRequest::with_id(1, "tools/list".into(), None);
            asking.send_request(&server, request).await
        });
        arrived.acquire().await.unwrap().forget();
        let start = std::time::Instant::now();
        manager.stop_if_running(&id).await;
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert!(!manager.is_running(&id));
        request.abort();
        task.abort();
    }

    #[tokio::test]
    async fn open_global_socket_does_not_hide_broken_tools() {
        let (manager, id, broken, task) = health_fixture().await;
        manager.start_server(&id).await.unwrap();
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Healthy
        );
        broken.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Unhealthy
        );
        manager.stop_server(&id).await.unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn rejected_handshake_retains_initialize_and_discovery_errors() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        let app = Router::new().route("/mcp", get(|| async { StatusCode::METHOD_NOT_ALLOWED }).post(
            |Json(request): Json<JsonRpcRequest>| async move {
                Json(serde_json::json!({"jsonrpc":"2.0", "id":request.id,
                    "error":{"code":-32001,"message":format!("{} denied", request.method),"data":{"reason":"invalid_grant"}}}))
            }
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let manager = McpServerManager::new_for_test();
        let config = McpServerConfig::new(
            "expired grant".into(),
            McpTransportType::HttpSse,
            McpTransportConfig::HttpSse {
                url,
                headers: HashMap::new(),
            },
        );
        let id = config.id.clone();
        manager.add_config(config);
        let health = manager.get_server_health(&id).await;
        assert_eq!(health.status, HealthStatus::Unhealthy);
        let error = health.error.unwrap();
        for detail in [
            "initialize denied",
            "server/discover denied",
            "-32001",
            "invalid_grant",
        ] {
            assert!(error.contains(detail), "{error}");
        }
        task.abort();
    }

    #[tokio::test]
    async fn protocol_health_accepts_stateless_backends_without_initialize() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        let app = Router::new().route("/mcp", get(|| async { StatusCode::METHOD_NOT_ALLOWED }).post(
            |Json(request): Json<JsonRpcRequest>| async move {
                let id = request.id.clone().unwrap_or_default();
                Json(match request.method.as_str() {
                    "initialize" => JsonRpcResponse::error(id, crate::protocol::JsonRpcError::method_not_found("initialize")),
                    "server/discover" => JsonRpcResponse::success(id, serde_json::json!({"protocolVersions":["2026-07-28"], "capabilities":{"tools":{}}})),
                    "tools/list" => {
                        assert_eq!(request.params.unwrap()["_meta"][crate::protocol::meta_keys::PROTOCOL_VERSION], "2026-07-28");
                        JsonRpcResponse::success(id, serde_json::json!({"tools":[]}))
                    },
                    method => panic!("unexpected method {method}"),
                })
            }
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let manager = McpServerManager::new_for_test();
        let config = McpServerConfig::new(
            "stateless".into(),
            McpTransportType::HttpSse,
            McpTransportConfig::HttpSse {
                url,
                headers: HashMap::new(),
            },
        );
        let id = config.id.clone();
        manager.add_config(config);
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        task.abort();
    }

    #[tokio::test]
    async fn server_health_refresh_does_not_reuse_or_clear_client_failures() {
        use lr_providers::health_cache::{HealthCacheManager, ItemHealthStatus};
        let (manager, id, broken, task) = health_fixture().await;
        let cache = Arc::new(HealthCacheManager::new());
        manager.set_health_cache(cache.clone());
        let (transports, failures) = manager
            .create_transports(std::slice::from_ref(&id), std::time::Duration::from_secs(2))
            .await;
        assert!(failures.is_empty());
        // Creating a socket is not readiness, and no failure either.
        assert!(cache.get().mcp_servers.is_empty());
        assert!(transports.failures.read()[&id].contains_key("_connect"));
        // Nor is another client that still connects.
        let (connecting, _) = manager
            .create_transports(std::slice::from_ref(&id), std::time::Duration::from_secs(2))
            .await;
        transports
            .send_request(&id, JsonRpcRequest::with_id(0, "initialize".into(), None))
            .await
            .unwrap();
        assert_eq!(
            cache.get().mcp_servers[&id].status,
            ItemHealthStatus::Healthy
        );
        connecting.close_all().await;
        broken.store(true, std::sync::atomic::Ordering::Relaxed);
        let request = JsonRpcRequest::with_id(1, "tools/list".into(), None);
        assert!(transports.send_request(&id, request.clone()).await.is_err());
        assert_eq!(
            cache.get().mcp_servers[&id].status,
            ItemHealthStatus::Unhealthy
        );
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Unhealthy
        );
        broken.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            manager.check_protocol_readiness(&id).await.0,
            HealthStatus::Ready
        );
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        transports
            .send_request(&id, JsonRpcRequest::with_id(2, "prompts/list".into(), None))
            .await
            .unwrap();
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        // A successful server probe must not erase this client's discovery failure.
        assert!(transports.failures.read()[&id].contains_key("tools/list"));
        assert_eq!(
            cache.get().mcp_servers[&id].status,
            ItemHealthStatus::Unhealthy
        );
        transports.send_request(&id, request).await.unwrap();
        assert_eq!(
            cache.get().mcp_servers[&id].status,
            ItemHealthStatus::Healthy
        );
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        transports.close_all().await;
        task.abort();
    }

    #[tokio::test]
    async fn failed_client_initialize_cannot_latch_server_health() {
        let (manager, id, broken, task) = health_fixture().await;
        let (transports, failures) = manager
            .create_transports(std::slice::from_ref(&id), std::time::Duration::from_secs(2))
            .await;
        assert!(failures.is_empty());
        // Keep the failed session alive, as happens after partial gateway startup.
        transports.record_failure(
            &id,
            "initialize",
            "MCP connection failed during initialize; check authentication and server availability",
        );
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        assert!(transports.failures.read()[&id].contains_key("initialize"));
        broken.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Unhealthy
        );
        broken.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            manager.get_server_health(&id).await.status,
            HealthStatus::Ready
        );
        transports.close_all().await;
        task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_cwd_overrides_fallback_without_changing_saved_configuration() {
        let root = std::env::temp_dir().join(format!("lr-cwd-{}", uuid::Uuid::new_v4()));
        let client_a = root.join("client a");
        let client_b = root.join("client b");
        let fallback = root.join("fallback");
        for dir in [&client_a, &client_b, &fallback] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let script = r#"while IFS= read -r line; do printf '{"jsonrpc":"2.0","id":1,"result":"%s"}\n' "$PWD"; done"#;
        let manager = McpServerManager::new_for_test();
        let config = McpServerConfig::new(
            "cwd test".into(),
            McpTransportType::Stdio,
            McpTransportConfig::Stdio {
                command: format!("/bin/sh -c {}", shell_words::quote(script)),
                args: vec![],
                env: HashMap::new(),
                cwd: Some(fallback.to_string_lossy().into_owned()),
            },
        );
        let id = config.id.clone();
        manager.add_config(config.clone());
        for (detected, expected) in [
            (Some(client_a.as_path()), &client_a),
            (Some(client_b.as_path()), &client_b),
            (None, &fallback),
            (Some(root.join("missing").as_path()), &fallback),
        ] {
            let (transport, effective) = manager
                .create_transport_snapshot_in(&id, detected)
                .await
                .unwrap();
            // Inferred cwd must not look like a user configuration change:
            // otherwise every request would restart the session's server.
            assert_eq!(effective.transport_config, config.transport_config);
            let response = transport
                .send_request(JsonRpcRequest::with_id(1, "test/cwd".into(), None))
                .await
                .unwrap();
            assert_eq!(
                response.result.unwrap(),
                serde_json::json!(expected.to_string_lossy())
            );
            transport.close().await.unwrap();
            assert_eq!(
                manager.get_config(&id).unwrap().transport_config,
                config.transport_config
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn test_manager_creation() {
        let manager = McpServerManager::new();
        assert_eq!(manager.list_configs().len(), 0);
    }

    #[test]
    fn test_add_remove_config() {
        let manager = McpServerManager::new();

        let config = McpServerConfig::new(
            "Test Server".to_string(),
            McpTransportType::Stdio,
            McpTransportConfig::Stdio {
                command: "echo".to_string(),
                args: vec![],
                env: HashMap::new(),
                cwd: None,
            },
        );

        let server_id = config.id.clone();

        manager.add_config(config.clone());
        assert_eq!(manager.list_configs().len(), 1);
        assert!(manager.get_config(&server_id).is_some());

        manager.remove_config(&server_id);
        assert_eq!(manager.list_configs().len(), 0);
        assert!(manager.get_config(&server_id).is_none());
    }

    #[tokio::test]
    async fn non_mcp_executable_is_not_reported_ready() {
        let manager = McpServerManager::new();

        // echo is a valid command that exits immediately
        let config = McpServerConfig::new(
            "Test Server".to_string(),
            McpTransportType::Stdio,
            McpTransportConfig::Stdio {
                command: "echo".to_string(),
                args: vec!["hello".to_string()],
                env: HashMap::new(),
                cwd: None,
            },
        );

        let server_id = config.id.clone();
        manager.add_config(config);

        let health = manager.get_server_health(&server_id).await;
        // Process output alone is not a successful MCP handshake.
        assert_eq!(health.status, HealthStatus::Unhealthy);
    }

    #[tokio::test]
    async fn test_health_check_invalid_command() {
        let manager = McpServerManager::new();

        // nonexistent command should fail
        let config = McpServerConfig::new(
            "Test Server".to_string(),
            McpTransportType::Stdio,
            McpTransportConfig::Stdio {
                command: "this-command-definitely-does-not-exist-12345".to_string(),
                args: vec![],
                env: HashMap::new(),
                cwd: None,
            },
        );

        let server_id = config.id.clone();
        manager.add_config(config);

        let health = manager.get_server_health(&server_id).await;
        assert_eq!(health.status, HealthStatus::Unhealthy);
        assert!(health.error.is_some());
        let error = health.error.unwrap();
        assert!(error.contains("connect"), "{error}");
        assert!(error.to_lowercase().contains("no such file"), "{error}");
    }

    /// A STDIO server with no configured `cwd` resolves to the home directory
    /// rather than inheriting LocalRouter's own (which is `/` on a GUI launch).
    #[test]
    fn test_stdio_config_defaults_to_home_dir() {
        let config = McpServerConfig::new(
            "Test Server".to_string(),
            McpTransportType::Stdio,
            McpTransportConfig::Stdio {
                command: "echo".to_string(),
                args: vec![],
                env: HashMap::new(),
                cwd: None,
            },
        );

        assert_eq!(
            config.transport_config.resolve_stdio_cwd(),
            lr_config::default_mcp_working_dir()
        );
    }
}
