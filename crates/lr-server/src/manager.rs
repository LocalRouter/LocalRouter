//! Server manager for controlling the web server lifecycle

use parking_lot::RwLock;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use super::port_sharing::{GatewaySockets, PortSharer, PortSharing};
use super::{serve_state, state::AppState, ServerBindError, ServerConfig};
use lr_mcp::McpServerManager;
use lr_providers::registry::ProviderRegistry;
use lr_router::{RateLimiterManager, Router};

const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

fn should_retry(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ServerBindError>()
        .is_some_and(ServerBindError::is_retryable)
}

/// Dependencies needed to start the server. Only the first start builds the
/// server state from them; later starts serve that same state again.
#[derive(Clone)]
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
    /// Serializes starts, stops, and retry attempts.
    start_lock: Arc<tokio::sync::Mutex<()>>,
    retry_cancel: RwLock<Option<CancellationToken>>,
    sharing: PortSharing,
    /// What the sharer was last told.
    sockets: RwLock<Option<GatewaySockets>>,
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
            retry_cancel: RwLock::new(None),
            sharing: PortSharing::default(),
            sockets: RwLock::new(None),
        }
    }

    /// Let `sharer` answer on the gateway's port from now on, and tell it
    /// where that is.
    pub async fn share_port(&self, sharer: Arc<dyn PortSharer>) {
        let _starting = self.start_lock.lock().await;
        self.sharing.set(&sharer);
        sharer.gateway_listens(self.sockets.read().clone());
    }

    fn tell_sharer(&self, sockets: Option<GatewaySockets>) {
        *self.sockets.write() = sockets.clone();
        if let Some(sharer) = self.sharing.get() {
            sharer.gateway_listens(sockets);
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
        self.cancel_retry_locked();
        self.start_locked(&config, deps).await
    }

    /// Attempt startup immediately. A temporary bind failure is returned to
    /// the caller and retried in the background until it clears or is cancelled.
    pub async fn start_with_retry(
        self: &Arc<Self>,
        config: ServerConfig,
        deps: ServerDependencies,
    ) -> anyhow::Result<()> {
        let _starting = self.start_lock.lock().await;
        self.cancel_retry_locked();
        let result = self.start_locked(&config, deps).await;
        if let Err(error) = &result {
            if should_retry(error) {
                self.schedule_retry_locked(config, error);
            }
        }
        result
    }

    fn schedule_retry_locked(self: &Arc<Self>, config: ServerConfig, error: &anyhow::Error) {
        let manager = Arc::downgrade(self);
        let cancel = CancellationToken::new();
        *self.retry_cancel.write() = Some(cancel.clone());
        let mut delay = INITIAL_RETRY_DELAY;
        warn!(?delay, %error, "Gateway bind failed; scheduling retry");
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                let _starting = manager.start_lock.lock().await;
                if cancel.is_cancelled() {
                    return;
                }
                let state = manager
                    .get_built_state()
                    .expect("retry is scheduled only after building server state");
                match manager.serve_locked(&config, state).await {
                    Ok(()) => info!("Gateway recovered after a bind failure"),
                    Err(error) if should_retry(&error) => {
                        delay = (delay * 2).min(MAX_RETRY_DELAY);
                        warn!(?delay, %error, "Gateway bind retry failed");
                        continue;
                    }
                    Err(error) => error!("Gateway retry stopped: {error:#}"),
                }
                manager.retry_cancel.write().take();
                return;
            }
        });
    }

    fn cancel_retry_locked(&self) {
        if let Some(cancel) = self.retry_cancel.write().take() {
            cancel.cancel();
        }
    }

    async fn start_locked(
        &self,
        config: &ServerConfig,
        deps: ServerDependencies,
    ) -> anyhow::Result<()> {
        let was_running = self.get_status() == ServerStatus::Running;
        self.stop_locked().await;
        if was_running {
            // Give the OS time to release the port
            tokio::time::sleep(Duration::from_millis(100)).await;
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

        self.serve_locked(config, state).await
    }

    async fn serve_locked(&self, config: &ServerConfig, state: AppState) -> anyhow::Result<()> {
        if let Some(sharer) = self.sharing.get() {
            sharer.make_room().await;
        }
        let served = serve_state(config.clone(), state.clone(), self.sharing.clone()).await;
        self.tell_sharer(
            served
                .as_ref()
                .ok()
                .map(|(_, port, _)| config.sockets(*port)),
        );
        let (handle, actual_port, shutdown_token) = match served {
            Ok(served) => served,
            Err(e) => {
                let message = format!("{e:#}");
                if self.get_start_error().as_ref() != Some(&message) {
                    *self.start_error.write() = Some(message.clone());
                    state.health_cache.update_server_start_failed(
                        config.host.clone(),
                        config.port,
                        message.clone(),
                    );
                    state.emit_event("server-status-changed", "stopped");
                    state.emit_event("server-restart-failed", &message);
                }
                return Err(e);
            }
        };
        *self.start_error.write() = None;

        // Update to the new server
        *self.app_state.write() = Some(state.clone());
        *self.server_handle.write() = Some(handle);
        *self.actual_port.write() = Some(actual_port);
        *self.shutdown_token.write() = Some(shutdown_token);
        *self.status.write() = ServerStatus::Running;
        state
            .health_cache
            .update_server_status(true, Some(config.host.clone()), Some(actual_port));
        state.emit_event("server-status-changed", "running");
        state.emit_event("server-restart-completed", "");

        Ok(())
    }

    /// Stop the web server
    pub async fn stop(&self) {
        let _stopping = self.start_lock.lock().await;
        self.cancel_retry_locked();
        self.stop_locked().await;
        self.tell_sharer(None);
    }

    async fn stop_locked(&self) {
        let had_error = self.start_error.write().take().is_some();
        if *self.status.read() == ServerStatus::Stopped && !had_error {
            return;
        }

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

        if let Some(state) = self.get_built_state() {
            state.health_cache.update_server_status(false, None, None);
            state.emit_event("server-status-changed", "stopped");
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    #[test]
    fn only_temporary_bind_errors_retry() {
        for kind in [ErrorKind::AddrInUse, ErrorKind::AddrNotAvailable] {
            let error = ServerBindError::new("127.0.0.1", 3625, &kind.into());
            assert!(should_retry(&error.into()));
        }
        let error = ServerBindError::new("127.0.0.1", 3625, &ErrorKind::PermissionDenied.into());
        assert!(!should_retry(&error.into()));
        assert!(!should_retry(&anyhow::anyhow!("Invalid TLS certificate")));
    }
}
