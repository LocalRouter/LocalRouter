//! The lifecycle of a running core.

use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};

use crate::api::{self, ControlApi, ControlOptions};
use crate::host::AppHandle;
use crate::lock::{self, DirLock};
use crate::{control, launcher, startup};

/// How long a start waits for a previous core on the same config directory
/// to finish shutting down.
const LOCK_PATIENCE: Duration = Duration::from_secs(8);
/// How long stopping one service may take before shutdown moves on.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How long running tasks get to finish once every service has stopped.
const RUNTIME_WAIT: Duration = Duration::from_secs(3);

/// Why a core did not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(
        "Another LocalRouter is already running with this configuration folder ({0}). \
         Quit it first, or connect to it as a remote server."
    )]
    AlreadyRunning(String),
    #[error("{0:#}")]
    Failed(#[from] anyhow::Error),
}

/// A running LocalRouter. It owns the runtime its services run on, so
/// stopping it leaves nothing behind and another one can start in the same
/// process.
pub struct Core {
    app: AppHandle,
    runtime: Option<tokio::runtime::Runtime>,
    _lock: DirLock,
}

impl Core {
    /// Start everything and return once the gateway serves (or, when its
    /// port is taken, keeps retrying in the background).
    ///
    /// Blocks; must not be called from async code.
    pub fn start(control: ControlOptions) -> Result<Self, StartError> {
        let dir = lr_utils::paths::config_dir().map_err(anyhow::Error::from)?;
        info!(
            "Starting LocalRouter {} in {}",
            crate::VERSION,
            dir.display()
        );
        let lock = DirLock::acquire(&dir, lock::CORE, LOCK_PATIENCE)
            .map_err(|_| StartError::AlreadyRunning(dir.display().to_string()))?;
        // The background service may have run since this process last read them.
        lr_api_keys::keychain_trait::redacted_secret_storage().forget_clean();
        lr_providers::key_storage::reload();
        lr_providers::oauth::notify_tokens_updated(lr_providers::oauth::openai_codex::PROVIDER_ID);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("core")
            .build()
            .map_err(anyhow::Error::from)?;
        let app = AppHandle::new(runtime.handle().clone());
        let core = Self {
            app: app.clone(),
            runtime: Some(runtime),
            _lock: lock,
        };
        // On failure `core` drops here and stops what already started.
        core.block_on(async {
            startup::bring_up(&app).await?;
            serve_control_api(&app, control).await
        })?;
        Ok(core)
    }

    pub fn handle(&self) -> &AppHandle {
        &self.app
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime
            .as_ref()
            .expect("the runtime lives until shutdown")
            .block_on(future)
    }

    /// Stop every service, write unsaved state and free the config
    /// directory. Blocks; must not be called from async code.
    pub fn shutdown(self) {
        drop(self);
    }

    fn stop(&mut self) {
        info!("Stopping LocalRouter services");
        let app = self.app.clone();
        self.block_on(stop_services(&app));
        if let Some(runtime) = self.runtime.take() {
            let handle = runtime.handle().clone();
            runtime.shutdown_timeout(RUNTIME_WAIT);
            // Only now, when no task can miss it. Destructors may spawn,
            // which needs a runtime in scope even though it has stopped.
            let _entered = handle.enter();
            app.clear();
        }
        info!("LocalRouter services stopped");
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Let UIs in, now that everything they may ask for is up.
async fn serve_control_api(app: &AppHandle, options: ControlOptions) -> anyhow::Result<()> {
    let config = app.state::<lr_config::ConfigManager>().inner().clone();
    let required = options.required;
    let api = ControlApi::new(app.clone(), config, options)?;
    app.manage(api.clone());
    if let Some(server) = app.try_state::<Arc<lr_server::ServerManager>>() {
        server.share_port(api.clone()).await;
    }
    api::follow_config(&api);
    match api.sync().await {
        Err(e) if required => Err(anyhow::anyhow!("Remote control is unavailable: {e}")),
        Err(e) => {
            warn!("Remote control is unavailable: {e}");
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

async fn stop_services(app: &AppHandle) {
    let within =
        |what: &'static str,
         stop: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>| async move {
            if tokio::time::timeout(STOP_WAIT, stop).await.is_err() {
                warn!("Stopping {what} took longer than {STOP_WAIT:?}");
            }
        };

    if let Some(control) = app.try_state::<Arc<ControlApi>>() {
        control.stop().await;
    }

    // Traffic first, so nothing new reaches what stops next. Tool configs are
    // left as they are: they are meant to still be in place when the app
    // starts again.
    if let Some(server) = app.try_state::<Arc<lr_server::ServerManager>>() {
        let server = Arc::clone(&server);
        within("the gateway", Box::pin(async move { server.stop().await })).await;
    }
    if let Some(proxy) = app.try_state::<Arc<launcher::proxy::ProxyService>>() {
        let proxy = Arc::clone(&proxy);
        within(
            "the inspection proxy",
            Box::pin(async move { proxy.shutdown().await }),
        )
        .await;
    }
    if let Some(reverse) = app.try_state::<Arc<launcher::reverse_proxy::ReverseProxyService>>() {
        reverse.stop_all();
    }

    // Child processes.
    if let Some(agents) = app.try_state::<Arc<lr_coding_agents::manager::CodingAgentManager>>() {
        let agents = Arc::clone(&agents);
        within(
            "coding agents",
            Box::pin(async move {
                for session in agents.list_all_sessions().await {
                    let _ = agents.end_session(&session.session_id).await;
                }
            }),
        )
        .await;
    }
    if let Some(state) = app
        .try_state::<Arc<lr_server::ServerManager>>()
        .and_then(|server| server.get_built_state())
    {
        within(
            "MCP servers of sessions",
            Box::pin(async move { state.mcp_gateway.close_all_transports().await }),
        )
        .await;
    }
    if let Some(mcp) = app.try_state::<Arc<lr_mcp::McpServerManager>>() {
        let mcp = Arc::clone(&mcp);
        within(
            "MCP servers",
            Box::pin(async move {
                let running = mcp.list_configs().into_iter().map(|c| c.id);
                let stops = running.filter(|id| mcp.is_running(id)).map(|id| {
                    let mcp = mcp.clone();
                    async move {
                        if let Err(e) = mcp.stop_server(&id).await {
                            warn!("Failed to stop MCP server {id}: {e}");
                        }
                    }
                });
                futures::future::join_all(stops).await;
            }),
        )
        .await;
    }
    if let Some(engines) = app.try_state::<Arc<lr_engines::Supervisor>>() {
        let engines = Arc::clone(&engines);
        // Terminates, waits its own grace period, then kills.
        let _ = tokio::task::spawn_blocking(move || engines.stop_all_blocking()).await;
    }

    // State whose saves are otherwise spaced out.
    if let Some(poller) = app.try_state::<Arc<control::usage_poller::UsagePoller>>() {
        poller.shutdown();
    }
    if let Some(usage) = app.try_state::<Arc<lr_usage::UsageTracker>>() {
        usage.shutdown();
    }
    if let Some(free_tier) = app.try_state::<Arc<lr_router::FreeTierManager>>() {
        if let Err(e) = free_tier.persist() {
            warn!("Failed to save free tier usage: {e}");
        }
    }
}
