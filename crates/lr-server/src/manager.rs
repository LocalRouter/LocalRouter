//! Server manager for controlling the web server lifecycle

use parking_lot::RwLock;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::info;

use super::{serve_state, state::AppState, ServerConfig};
use lr_mcp::McpServerManager;
use lr_providers::registry::ProviderRegistry;
use lr_router::{RateLimiterManager, Router};

/// Dependencies needed to start the server. Only the first start builds the
/// server state from them; later starts serve that same state again.
pub struct ServerDependencies {
    pub router: Arc<Router>,
    pub mcp_server_manager: Arc<McpServerManager>,
    pub rate_limiter: Arc<RateLimiterManager>,
    pub provider_registry: Arc<ProviderRegistry>,
    pub config_manager: Arc<lr_config::ConfigManager>,
    pub client_manager: Arc<lr_clients::ClientManager>,
    pub token_store: Arc<lr_clients::TokenStore>,
    pub metrics_collector: Arc<lr_monitoring::metrics::MetricsCollector>,
    pub health_cache: Option<Arc<lr_providers::health_cache::HealthCacheManager>>,
}

/// Server status
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerStatus {
    Stopped,
    Running,
}

/// Manages the web server task
pub struct ServerManager {
    app_state: Arc<RwLock<Option<AppState>>>,
    server_handle: Arc<RwLock<Option<JoinHandle<()>>>>,
    status: Arc<RwLock<ServerStatus>>,
    actual_port: Arc<RwLock<Option<u16>>>,
    /// Cancels the running server: stops accepting connections and kills any
    /// in-flight requests/streams via the kill-switch middleware.
    shutdown_token: Arc<RwLock<Option<CancellationToken>>>,
    /// State built by the first start and served by every later one, so a
    /// restart keeps everything wired into it (virtual servers, guardrails,
    /// secret scanner, app handle, monitor events) and stays the state the
    /// proxies and UI commands hold.
    built_state: Arc<RwLock<Option<AppState>>>,
    /// Why the last start failed, cleared by a successful start or a stop.
    start_error: Arc<RwLock<Option<String>>>,
    /// Serializes starts so overlapping restarts cannot race for the port.
    start_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ServerManager {
    pub fn new() -> Self {
        Self {
            app_state: Arc::new(RwLock::new(None)),
            built_state: Arc::new(RwLock::new(None)),
            server_handle: Arc::new(RwLock::new(None)),
            status: Arc::new(RwLock::new(ServerStatus::Stopped)),
            actual_port: Arc::new(RwLock::new(None)),
            shutdown_token: Arc::new(RwLock::new(None)),
            start_error: Arc::new(RwLock::new(None)),
            start_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Get the actual port the server is running on
    pub fn get_actual_port(&self) -> Option<u16> {
        *self.actual_port.read()
    }

    /// Why the last start failed (for example, the port is in use), if it did.
    pub fn get_start_error(&self) -> Option<String> {
        self.start_error.read().clone()
    }

    /// Get a reference to the MCP gateway (if server is running)
    pub fn get_mcp_gateway(&self) -> Option<std::sync::Arc<lr_mcp::gateway::McpGateway>> {
        self.app_state
            .read()
            .as_ref()
            .map(|state| state.mcp_gateway.clone())
    }

    /// Start the web server
    pub async fn start(
        &self,
        config: ServerConfig,
        deps: ServerDependencies,
    ) -> anyhow::Result<()> {
        let _starting = self.start_lock.lock().await;
        // Stop any existing server first
        if *self.status.read() == ServerStatus::Running {
            info!("Stopping existing server before restart");
            self.stop_locked().await;

            // Give the OS time to release the port
            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        }

        let state = self.built_state.read().clone();
        let state = match state {
            Some(state) => state,
            None => {
                let state = AppState::new(
                    deps.router,
                    deps.rate_limiter,
                    deps.provider_registry,
                    deps.config_manager,
                    deps.client_manager,
                    deps.token_store,
                    deps.metrics_collector,
                    deps.health_cache,
                )
                .with_mcp(deps.mcp_server_manager);
                *self.built_state.write() = Some(state.clone());
                state
            }
        };

        let (handle, actual_port, shutdown_token) = match serve_state(config, state.clone()).await {
            Ok(served) => served,
            Err(e) => {
                *self.start_error.write() = Some(format!("{e:#}"));
                return Err(e);
            }
        };
        *self.start_error.write() = None;

        // Update to the new server
        *self.app_state.write() = Some(state);
        *self.server_handle.write() = Some(handle);
        *self.actual_port.write() = Some(actual_port);
        *self.shutdown_token.write() = Some(shutdown_token);
        *self.status.write() = ServerStatus::Running;

        Ok(())
    }

    /// Stop the web server
    pub async fn stop(&self) {
        let _stopping = self.start_lock.lock().await;
        self.stop_locked().await;
    }

    async fn stop_locked(&self) {
        if *self.status.read() == ServerStatus::Stopped {
            info!("Server is already stopped");
            return;
        }

        *self.start_error.write() = None;
        info!("Stopping server...");

        // Cancel first: this kills in-flight requests/streams (via the
        // kill-switch middleware) and triggers graceful shutdown of the accept
        // loop. Without this, aborting the handle below would leave detached
        // per-connection tasks (and their in-flight requests) running.
        if let Some(token) = self.shutdown_token.write().take() {
            token.cancel();
        }

        // Abort the server task as a backstop (in case it's wedged).
        let handle = self.server_handle.write().take();
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }

        // Hide the state from `get_state` while stopped; `built_state` keeps
        // it for the next start.
        *self.app_state.write() = None;
        *self.actual_port.write() = None;
        *self.status.write() = ServerStatus::Stopped;

        info!("Server stopped");
    }

    /// Get the server status
    pub fn get_status(&self) -> ServerStatus {
        *self.status.read()
    }

    /// The monitor event store, available whether or not the server is running
    /// once it has started for the first time.
    pub fn monitor_store(&self) -> Option<Arc<lr_monitor::MonitorEventStore>> {
        self.built_state
            .read()
            .as_ref()
            .map(|state| state.monitor_store.clone())
    }

    /// Get the app state while the server is running
    pub fn get_state(&self) -> Option<AppState> {
        self.app_state.read().clone()
    }

    /// The state built by the first start, available even when that start
    /// failed to bind, so the app can wire into it and serve it on a later
    /// start.
    pub fn get_built_state(&self) -> Option<AppState> {
        self.built_state.read().clone()
    }
}

impl Default for ServerManager {
    fn default() -> Self {
        Self::new()
    }
}
