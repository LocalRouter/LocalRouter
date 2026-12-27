//! Web server module
//!
//! Provides OpenAI-compatible HTTP API endpoints using Axum.

pub mod batch_jobs;
pub mod documents;
pub mod manager;
pub mod mcp_request_metrics;
pub mod middleware;
pub mod openapi;
pub mod privacy;
pub mod realtime;
pub mod routes;
pub mod secret_policies;
pub mod state;
pub mod types;
pub mod upstream_tools;
pub mod video_jobs;

// Re-export manager types for convenience
pub use manager::{ServerManager, ServerStatus};

mod body_limits;
mod content_scan;
mod gateway_tls;
mod port_sharing;
mod secret_placeholders;
pub use gateway_tls::{
    certificate_expiry, generate_gateway_certificate, load_gateway_tls, GatewayConnection,
    GatewayListener,
};
pub use port_sharing::{GatewaySockets, PortSharer, PortSharing};
pub use secret_placeholders::attach_monitor as attach_secret_monitor;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{ConnectInfo, Request},
    http::{header, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use futures::StreamExt;
use http_body::Body as HttpBody;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{Any, CorsLayer};
use tracing::{error, info};

/// Interval for periodic session cleanup tasks (gateway + MCP via LLM).
const SESSION_CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

use lr_mcp::McpServerManager;
use lr_providers::registry::ProviderRegistry;
use lr_router::{RateLimiterManager, Router as AppRouter};

use self::middleware::auth_layer::AuthLayer;
use self::state::AppState;

/// Actual listener port, supplied to request handlers after binding.
#[derive(Clone, Copy)]
pub struct BoundServerPort(pub u16);

/// Cancelled when the server stops. The kill switch ends responses, but a
/// WebSocket goes on in a task of its own, which has to watch this.
#[derive(Clone)]
pub struct ServerShutdown(pub(crate) CancellationToken);

/// Web server configuration
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    pub additional_hosts: Vec<String>,
    pub tls: lr_config::GatewayTlsConfig,
    pub port: u16,
    pub enable_cors: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            additional_hosts: Vec::new(),
            tls: lr_config::GatewayTlsConfig::Off,
            port: 8080,
            enable_cors: true,
        }
    }
}

impl ServerConfig {
    /// Where the gateway listens with these settings, given its actual port.
    fn sockets(&self, port: u16) -> GatewaySockets {
        GatewaySockets {
            addresses: std::iter::once(&self.host)
                .chain(&self.additional_hosts)
                .filter_map(|host| Some(SocketAddr::new(host.parse().ok()?, port)))
                .collect(),
            tls: self.tls.clone(),
        }
    }
}

impl From<&lr_config::ServerConfig> for ServerConfig {
    fn from(config: &lr_config::ServerConfig) -> Self {
        Self {
            host: config.host.clone(),
            additional_hosts: config.additional_hosts.clone(),
            tls: config.tls.clone(),
            port: config.port,
            enable_cors: config.enable_cors,
        }
    }
}

/// The server could not listen on one of its configured addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerBindError {
    pub host: String,
    pub port: u16,
    /// Another program already listens on this address.
    pub port_in_use: bool,
    pub message: String,
    kind: std::io::ErrorKind,
}

impl ServerBindError {
    pub fn new(host: &str, port: u16, error: &std::io::Error) -> Self {
        let port_in_use = error.kind() == std::io::ErrorKind::AddrInUse;
        let message = match error.kind() {
            std::io::ErrorKind::AddrInUse => format!(
                "Port {port} on {host} is already in use by another program. \
                 Stop that program or choose a different port in Settings → General."
            ),
            std::io::ErrorKind::PermissionDenied => format!(
                "Port {port} on {host} is not available: access denied ({error}). \
                 Another program may be using it, or the system reserves it. \
                 Choose a different port in Settings → General."
            ),
            std::io::ErrorKind::AddrNotAvailable => format!(
                "Address {host} is unavailable. Connect its network interface, \
                 or remove the address in Settings → General."
            ),
            _ => format!(
                "Could not listen on {host}:{port}: {error}. \
                 Check the host and port in Settings → General."
            ),
        };
        Self {
            host: host.to_string(),
            port,
            port_in_use,
            message,
            kind: error.kind(),
        }
    }

    fn is_retryable(&self) -> bool {
        matches!(
            self.kind,
            std::io::ErrorKind::AddrInUse | std::io::ErrorKind::AddrNotAvailable
        )
    }
}

impl std::fmt::Display for ServerBindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServerBindError {}

/// Start the web server
///
/// This creates an Axum server with unified OpenAI-compatible and MCP endpoints:
/// - POST /v1/chat/completions (OpenAI)
/// - POST /v1/completions (OpenAI)
/// - POST /v1/embeddings (OpenAI)
/// - POST /v1/audio/transcriptions (OpenAI)
/// - POST /v1/audio/translations (OpenAI)
/// - POST /v1/audio/speech (OpenAI)
/// - POST /v1/systemone (System One typed decisions, TypeSafe wire format)
/// - GET /v1/models (OpenAI)
/// - GET /v1/generation (OpenAI)
/// - POST / (MCP unified gateway)
/// - POST /servers/:server_id (MCP individual server)
///
/// Returns the AppState, JoinHandle, and the actual port used
pub async fn start_server(
    config: ServerConfig,
    router: Arc<AppRouter>,
    mcp_server_manager: Arc<McpServerManager>,
    rate_limiter: Arc<RateLimiterManager>,
    provider_registry: Arc<ProviderRegistry>,
    config_manager: Arc<lr_config::ConfigManager>,
    client_manager: Arc<lr_clients::ClientManager>,
    token_store: Arc<lr_clients::TokenStore>,
    metrics_collector: Arc<lr_monitoring::metrics::MetricsCollector>,
    health_cache: Option<Arc<lr_providers::health_cache::HealthCacheManager>>,
) -> anyhow::Result<(
    AppState,
    tokio::task::JoinHandle<()>,
    u16,
    CancellationToken,
)> {
    let state = AppState::new(
        router,
        rate_limiter,
        provider_registry,
        config_manager,
        client_manager,
        token_store,
        metrics_collector,
        health_cache,
    )
    .with_mcp(mcp_server_manager);
    let (handle, port, shutdown) =
        serve_state(config, state.clone(), PortSharing::default()).await?;
    Ok((state, handle, port, shutdown))
}

/// Serve `state` over HTTP on every configured address, all on the same port.
/// If a bind fails, none of the listeners are kept. Restarting with the same
/// state keeps the gateway and its dependencies intact.
pub async fn serve_state(
    config: ServerConfig,
    state: AppState,
    sharing: PortSharing,
) -> anyhow::Result<(tokio::task::JoinHandle<()>, u16, CancellationToken)> {
    let tls_config = config.tls.clone();
    let tls = tokio::task::spawn_blocking(move || {
        let tls = load_gateway_tls(&tls_config)?;
        gateway_tls::warn_about_expiry(&tls_config);
        anyhow::Ok(tls)
    })
    .await??;
    let (hostname, allow_remote_http) = match &config.tls {
        lr_config::GatewayTlsConfig::Pem {
            hostname,
            allow_remote_http,
            ..
        } => (
            hostname.as_deref().map(Arc::<str>::from),
            *allow_remote_http,
        ),
        lr_config::GatewayTlsConfig::Off => (None, false),
    };
    // The bounds on pending connections keep other machines from shutting
    // local apps out only while the process can open that many.
    lr_utils::open_files::raise_limit();
    // Bind every selected address before starting any server tasks. If port
    // zero was requested, reuse the first socket's OS-assigned port.
    let mut port = config.port;
    let mut listeners = Vec::new();
    for host in std::iter::once(&config.host).chain(&config.additional_hosts) {
        let ip = host.parse::<std::net::IpAddr>()?;
        let listener = TcpListener::bind(SocketAddr::from((ip, port)))
            .await
            .map_err(|e| ServerBindError::new(host, port, &e))?;
        port = listener.local_addr()?.port();
        listeners.push(listener);
    }

    // Shutdown signal: cancelling this stops the accept loop (graceful
    // shutdown) AND kills any in-flight request/stream via the kill-switch
    // middleware below.
    let shutdown = CancellationToken::new();

    // Build the router with auth layer applied
    let batch_runtime = state.batch_runtime.clone();
    let batch_shutdown = shutdown.clone();
    tokio::spawn(async move {
        batch_shutdown.cancelled().await;
        batch_runtime.cancel_all_workers();
    });
    let app = build_app(state.clone(), config.enable_cors, shutdown.clone())
        .layer(axum::Extension(BoundServerPort(port)))
        .layer(axum::middleware::from_fn_with_state(
            sharing.clone(),
            port_sharing::dispatch,
        ));
    let bound = listeners
        .iter()
        .map(TcpListener::local_addr)
        .collect::<std::io::Result<Vec<_>>>()?;
    if let Some(relay) = &state.push_relay {
        relay.set_local_base_url(local_base_url(&bound));
    }

    for address in &bound {
        info!(?address, "Gateway listening");
    }

    // Idle clients cannot drive reconnection themselves once tools disappear.
    let recovery_gateway = state.mcp_gateway.clone();
    let recovery_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = recovery_shutdown.cancelled() => break,
                _ = interval.tick() => recovery_gateway.recover_idle_backends().await,
            }
        }
    });

    // Spawn session cleanup tasks (runs every 10 minutes)
    let gateway_for_cleanup = state.mcp_gateway.clone();
    let mcp_via_llm_for_cleanup = state.mcp_via_llm_manager.clone();
    let session_cleanup_shutdown = shutdown.clone();
    let secret_cleanup_config = state.config_manager.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(SESSION_CLEANUP_INTERVAL);
        loop {
            tokio::select! {
                biased;
                _ = session_cleanup_shutdown.cancelled() => break,
                _ = interval.tick() => {
                    gateway_for_cleanup.cleanup_expired_sessions().await;
                    mcp_via_llm_for_cleanup.cleanup_expired_sessions();
                    let config=secret_cleanup_config.get();
                    let owners=config.clients.iter().map(|c|c.id.clone()).collect::<Vec<_>>();
                    let retention=lr_secret_scanner::placeholders::RETENTION_SECS;
                    let _=tokio::task::spawn_blocking(move || {
                        if lr_secret_scanner::placeholders::Vault::cleanup_registered(lr_api_keys::keychain_trait::redacted_secret_storage(),&owners,retention).is_err(){tracing::warn!("Could not complete OS secret-reference cleanup");}
                    }).await;
                }
            }
        }
    });

    // Spawn token cleanup task (runs every 5 minutes)
    let token_store_for_cleanup = state.token_store.clone();
    let token_cleanup_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(300)); // 5 minutes
        loop {
            tokio::select! {
                biased;
                _ = token_cleanup_shutdown.cancelled() => break,
                _ = interval.tick() => {}
            }
            let removed = token_store_for_cleanup.cleanup_expired();
            if removed > 0 {
                info!("Cleaned up {} expired OAuth tokens", removed);
            }
        }
    });

    // Keep the listener futures in one task so stopping it releases them all.
    let shutdown_for_serve = shutdown.clone();
    let handle = tokio::spawn(async move {
        futures::future::join_all(listeners.into_iter().map(|listener| {
            let app = app.clone();
            let shutdown = shutdown_for_serve.clone();
            let tls = tls.clone();
            let hostname = hostname.clone();
            let sharing = sharing.clone();
            async move {
                let listener =
                    gateway_tls::GatewayListener::new(listener, tls, hostname, allow_remote_http)
                        .share(sharing);
                if let Err(e) = axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<gateway_tls::GatewayConnection>(),
                )
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
                {
                    error!("Server error: {}", e);
                }
            }
        }))
        .await;
    });

    Ok((handle, port, shutdown))
}

/// Where programs on this machine reach a gateway listening on `bound`. That
/// is loopback when it can be, where plain HTTP works beside HTTPS too.
fn local_base_url(bound: &[SocketAddr]) -> String {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let covers = |ip: std::net::IpAddr| {
        bound.iter().find(|address| {
            address.ip() == ip
                || (address.is_ipv4() == ip.is_ipv4() && address.ip().is_unspecified())
        })
    };
    let v4 = Ipv4Addr::LOCALHOST.into();
    let v6 = Ipv6Addr::LOCALHOST.into();
    let address = [v4, v6]
        .into_iter()
        .find_map(|ip| Some(SocketAddr::new(ip, covers(ip)?.port())))
        .or(bound.first().copied())
        .unwrap_or_else(|| SocketAddr::new(v4, 0));
    format!("http://{address}")
}

/// Audio transcription/translation uploads (OpenAI's 25 MB file limit).
const AUDIO_UPLOAD_LIMIT: usize = 25 * 1024 * 1024;
/// Image edit uploads: reference images plus mask.
const IMAGE_UPLOAD_LIMIT: usize = 50 * 1024 * 1024;

/// Build the Axum app with all routes and middleware.
///
/// `shutdown` drives the kill-switch middleware: when cancelled (server Stop),
/// in-flight requests are aborted and streaming response bodies stop emitting,
/// instead of being allowed to run to completion.
fn build_app(state: AppState, enable_cors: bool, shutdown: CancellationToken) -> Router {
    // Configurable request limit plus the in-flight large-body budget, which
    // every route below shares.
    let body_limits = body_limits::BodyLimits::new(state.config_manager.clone());

    // Build MCP routes with client auth middleware
    // MCP routes: unified gateway at root (/) and /mcp
    // GET returns SSE if Accept: text/event-stream, otherwise API info
    let mcp_routes = Router::new()
        .route(
            "/",
            get(routes::mcp_gateway_get_handler)
                .post(routes::mcp_gateway_handler)
                .delete(routes::mcp_gateway_delete_handler),
        ) // Unified MCP gateway: GET for SSE/info, POST for JSON-RPC
        .route(
            "/mcp",
            get(routes::mcp_gateway_get_handler)
                .post(routes::mcp_gateway_handler)
                .delete(routes::mcp_gateway_delete_handler),
        ) // Alias: /mcp also serves unified gateway
        .route("/ws", get(routes::mcp_websocket_handler)) // WebSocket notifications
        .route("/mcp/ws", get(routes::mcp_websocket_handler)) // Alias: /mcp/ws
        .route(
            "/mcp/elicitation/respond/{request_id}",
            post(routes::elicitation_response_handler), // Submit elicitation responses
        )
        // Inside authentication, so nobody else's bodies are read.
        .layer(axum::extract::DefaultBodyLimit::max(
            lr_config::MAX_REQUEST_BODY_BYTES as usize,
        ))
        .layer(axum::middleware::from_fn_with_state(
            body_limits.clone(),
            body_limits::middleware,
        ))
        .layer(axum::middleware::from_fn(
            middleware::client_auth::client_auth_middleware,
        ))
        .layer(axum::Extension(state.clone()))
        .with_state(state.clone());

    let localrouter_mcp_routes = Router::new()
        .route(
            lr_mcp::gateway::types::LOCALROUTER_MCP_PATH,
            get(routes::mcp_gateway_get_handler)
                .post(routes::mcp_gateway_handler)
                .delete(routes::mcp_gateway_delete_handler),
        )
        // Inside authentication, so nobody else's bodies are read.
        .layer(axum::extract::DefaultBodyLimit::max(
            lr_config::MAX_REQUEST_BODY_BYTES as usize,
        ))
        .layer(axum::middleware::from_fn_with_state(
            body_limits.clone(),
            body_limits::middleware,
        ))
        .layer(axum::middleware::from_fn(
            middleware::client_auth::client_auth_middleware,
        ))
        .layer(axum::Extension(state.clone()))
        .with_state(state.clone());

    let mut mcp_routes = mcp_routes.merge(localrouter_mcp_routes);

    // Allow the desktop's Try It Out WebView even when browser CORS is
    // disabled for the shared gateway. The route still authenticates calls.
    if !enable_cors {
        use axum::http::HeaderValue;

        let origins = [
            HeaderValue::from_static("tauri://localhost"),
            HeaderValue::from_static("http://tauri.localhost"),
            HeaderValue::from_static("https://tauri.localhost"),
            #[cfg(debug_assertions)]
            HeaderValue::from_static("http://127.0.0.1:1420"),
            #[cfg(debug_assertions)]
            HeaderValue::from_static("http://localhost:1420"),
        ];
        mcp_routes = mcp_routes.layer(
            CorsLayer::new()
                .allow_origin(origins)
                .allow_methods([Method::GET, Method::POST, Method::DELETE])
                .allow_headers(Any)
                .expose_headers([header::HeaderName::from_static(
                    lr_mcp::gateway::types::MCP_SESSION_ID_HEADER,
                )]),
        );
    }
    // Build OAuth routes (no auth required - these ARE the auth endpoints)
    let oauth_state = routes::oauth::OAuthState {
        client_manager: state.client_manager.clone(),
        token_store: state.token_store.clone(),
        token_rate_limiter: Arc::new(routes::oauth::TokenRateLimiter::default()),
        monitor_store: state.monitor_store.clone(),
    };

    let oauth_routes = Router::new()
        .route("/oauth/token", post(routes::token_endpoint))
        .layer(axum::extract::DefaultBodyLimit::max(
            routes::oauth::MAX_TOKEN_REQUEST_BYTES,
        ))
        .with_state(oauth_state);

    let batch_routes = Router::new()
        .route(
            "/v1/batches",
            get(batch_jobs::api::list).post(batch_jobs::api::create),
        )
        .route("/v1/batches/{batch_id}", get(batch_jobs::api::retrieve))
        .route(
            "/v1/batches/{batch_id}/resume",
            post(batch_jobs::api::resume),
        )
        .route(
            "/v1/batches/{batch_id}/submit",
            post(batch_jobs::api::submit),
        )
        .route(
            "/v1/batches/{batch_id}/refresh",
            post(batch_jobs::api::refresh),
        )
        .route(
            "/v1/batches/{batch_id}/cancel",
            post(batch_jobs::api::cancel),
        )
        .route(
            "/v1/batches/{batch_id}/cleanup",
            post(batch_jobs::api::cleanup),
        )
        .route(
            "/v1/batches/{batch_id}/reconcile",
            post(batch_jobs::api::reconcile),
        )
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
        .layer(axum::middleware::map_response(
            routes::files::private_response,
        ));

    let file_routes = Router::new()
        .route(
            "/v1/files",
            get(routes::files::list_files).post(routes::files::upload_file),
        )
        .route(
            "/v1/files/{file_id}",
            get(routes::files::retrieve_file).delete(routes::files::delete_file),
        )
        .route(
            "/v1/files/{file_id}/content",
            get(routes::files::file_content),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            lr_batches::MAX_FILE_BYTES + 64 * 1024,
        ))
        .layer(axum::middleware::map_response(
            routes::files::private_response,
        ));

    // Build the Axum router with all routes
    // Support both /v1 prefix and without for OpenAI compatibility
    // Note: GET / is handled by mcp_gateway_get_handler in mcp_routes (content negotiation)
    let mut router = Router::new()
        .route("/health", get(health_check))
        // OpenAPI specification endpoints
        .route("/openapi.json", get(serve_openapi_json))
        .route("/openapi.yaml", get(serve_openapi_yaml))
        // Routes with /v1 prefix (all protected by blanket `/v1/` check in auth layer)
        .route("/v1/chat/completions", post(routes::chat_completions))
        .merge(file_routes)
        .merge(batch_routes)
        .route("/v1/messages", post(routes::messages::create_message))
        .route(
            "/v1/messages/count_tokens",
            post(routes::messages::count_tokens),
        )
        .route("/v1/completions", post(routes::completions))
        .route("/v1/responses", post(routes::create_response))
        .route("/v1/embeddings", post(routes::embeddings))
        .route("/v1/search", post(routes::search::search))
        .route("/v1/ocr", post(routes::ocr::ocr))
        .route("/v1/rerank", post(routes::rerank::rerank))
        .route("/v1/realtime", get(realtime::upgrade))
        .route("/v1/realtime/client_secrets", post(realtime::client_secret))
        .route("/realtime", get(realtime::upgrade))
        .route("/realtime/client_secrets", post(realtime::client_secret))
        .route("/v1/videos", post(video_jobs::create).get(video_jobs::list))
        .route(
            "/v1/videos/{video_id}",
            get(video_jobs::retrieve).delete(video_jobs::delete),
        )
        .route("/v1/videos/{video_id}/content", get(video_jobs::content))
        .route("/v1/videos/{video_id}/cancel", post(video_jobs::cancel))
        .route("/v1/videos/{video_id}/archive", post(video_jobs::archive))
        .route("/v1/moderations", post(routes::moderations))
        .route("/v1/images/generations", post(routes::image_generations))
        .route("/v1/audio/speech", post(routes::audio_speech))
        .route("/v1/systemone", post(routes::systemone))
        .route("/v1/decisions", post(routes::decisions::decisions))
        .route("/v1/models", get(routes::list_models))
        .route("/v1/models/{id}", get(routes::get_model))
        .route(
            "/v1/models/{provider}/{model}/pricing",
            get(routes::get_model_pricing),
        )
        .route("/v1/generation", get(routes::get_generation))
        // Routes without /v1 prefix (for compatibility)
        // IMPORTANT: Each non-prefixed route MUST also be added to the auth layer's
        // `is_protected` check in middleware/auth_layer.rs — the /v1/ blanket match
        // does NOT cover these. The test `test_all_api_routes_require_auth` will catch
        // any missing entries.
        .route("/chat/completions", post(routes::chat_completions))
        .route("/completions", post(routes::completions))
        .route("/responses", post(routes::create_response))
        .route("/embeddings", post(routes::embeddings))
        .route("/search", post(routes::search::search))
        .route("/ocr", post(routes::ocr::ocr))
        .route("/rerank", post(routes::rerank::rerank))
        .route("/videos", post(video_jobs::create).get(video_jobs::list))
        .route(
            "/videos/{video_id}",
            get(video_jobs::retrieve).delete(video_jobs::delete),
        )
        .route("/videos/{video_id}/content", get(video_jobs::content))
        .route("/videos/{video_id}/cancel", post(video_jobs::cancel))
        .route("/videos/{video_id}/archive", post(video_jobs::archive))
        .route("/moderations", post(routes::moderations))
        .route("/images/generations", post(routes::image_generations))
        .route("/audio/speech", post(routes::audio_speech))
        .route("/systemone", post(routes::systemone))
        .route("/decisions", post(routes::decisions::decisions))
        .route("/models", get(routes::list_models))
        .route("/models/{id}", get(routes::get_model))
        .route(
            "/models/{provider}/{model}/pricing",
            get(routes::get_model_pricing),
        )
        .route("/generation", get(routes::get_generation))
        .with_state(state.clone());

    // Extractors may read up to the largest configurable limit; the live
    // limit itself is enforced by `body_limits` on the bytes received. The
    // file and batch routes' own extractor limits above still take effect.
    router = router.layer(axum::extract::DefaultBodyLimit::max(
        lr_config::MAX_REQUEST_BODY_BYTES as usize,
    ));
    router = router.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        secret_placeholders::middleware,
    ));
    // Limits and budget apply after authentication so unauthenticated callers
    // can neither occupy the budget nor have their bodies read. Applied BEFORE
    // merging the audio and image routes, which keep their own fixed limits.
    router = router.layer(axum::middleware::from_fn_with_state(
        body_limits.clone(),
        body_limits::middleware,
    ));
    // Apply auth layer (checks all API routes with or without /v1 prefix)
    router = router.layer(AuthLayer::new(state.clone()));

    // Audio upload routes with 25MB body limit (audio files can be up to 25MB per OpenAI spec)
    // Merged AFTER the 16MB limit so the global limit doesn't override the audio-specific one.
    // NOTE: Non-prefixed /audio/* routes are covered by the `starts_with("/audio/")` check
    // in middleware/auth_layer.rs — no additional entry needed for new /audio/* sub-routes.
    let audio_upload_routes = Router::new()
        .route(
            "/v1/audio/transcriptions",
            post(routes::audio_transcriptions),
        )
        .route("/v1/audio/translations", post(routes::audio_translations))
        .route("/audio/transcriptions", post(routes::audio_transcriptions))
        .route("/audio/translations", post(routes::audio_translations))
        .with_state(state.clone())
        // axum's multipart extractor has its own 2 MB default; lift it to
        // the route limit.
        .layer(axum::extract::DefaultBodyLimit::max(AUDIO_UPLOAD_LIMIT))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            secret_placeholders::middleware,
        ))
        // Fixed limit, structured 413/503 and the shared large-body budget.
        .layer(axum::middleware::from_fn_with_state(
            body_limits.with_fixed_limit(AUDIO_UPLOAD_LIMIT),
            body_limits::middleware,
        ))
        .layer(AuthLayer::new(state.clone()));

    router = router.merge(audio_upload_routes);

    // Image edit uploads (reference images + mask), up to 50 MB in total.
    let image_upload_routes = Router::new()
        .route("/v1/images/edits", post(routes::image_edits))
        .route("/images/edits", post(routes::image_edits))
        .with_state(state.clone())
        .layer(axum::extract::DefaultBodyLimit::max(IMAGE_UPLOAD_LIMIT))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            secret_placeholders::middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            body_limits.with_fixed_limit(IMAGE_UPLOAD_LIMIT),
            body_limits::middleware,
        ))
        .layer(AuthLayer::new(state.clone()));

    router = router.merge(image_upload_routes);

    // Merge OAuth routes (no auth required - these ARE the auth endpoints)
    router = router.merge(oauth_routes);

    // Push Relay's event watch authenticates with the watch token minted
    // for the client by its `EventWait` tool. Merged before the MCP routes,
    // whose authenticated fallback answers unknown paths.
    router = router.merge(
        Router::new()
            .route("/events/watch", get(routes::events_watch_handler))
            .with_state(state.clone()),
    );

    // Merge MCP routes (these use OAuth auth, not API key auth)
    router = router.merge(mcp_routes);

    // Cross-hop request trace (must sit inside logging so the scope covers
    // the whole handler, including every upstream call it makes).
    router = router.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        trace_middleware,
    ));
    // Strategy reservations live until the response is produced (after the
    // metrics row the strategy check reads).
    router = router.layer(axum::middleware::from_fn(
        middleware::admission_handoff::middleware,
    ));

    // Add logging middleware
    router = router.layer(axum::middleware::from_fn(logging_middleware));
    router = router.layer(axum::middleware::from_fn(security_headers_middleware));

    // Add DNS rebinding protection
    router = router.layer(axum::middleware::from_fn(host_validation_middleware));

    // Add CORS if enabled
    if enable_cors {
        let cors = CorsLayer::new()
            .allow_origin(Any)
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::DELETE,
                Method::PATCH,
                Method::OPTIONS,
                Method::HEAD,
            ])
            .allow_headers(Any) // Allow all headers for OpenAI SDK compatibility
            .expose_headers(Any) // Expose all headers in responses
            .allow_credentials(false);

        router = router.layer(cors);
    }

    router = router.layer(axum::Extension(ServerShutdown(shutdown.clone())));

    // Kill-switch (outermost layer): when `shutdown` is cancelled (server Stop),
    // abort in-flight requests so they don't run to completion. Added last so it
    // wraps every other layer/route.
    router = router.layer(axum::middleware::from_fn_with_state(shutdown, kill_switch));

    router
}

/// Kill-switch middleware: terminates an in-flight request the moment the
/// server's `shutdown` token is cancelled (server Stop), instead of letting it
/// run to completion / drain.
///
/// - Pre-response: races the handler against cancellation, returning 503 and
///   dropping the handler future if Stop wins.
/// - Streaming responses (unknown-length bodies, e.g. SSE / streamed
///   completions): wraps the body so it stops emitting on cancel. Buffered
///   responses (known exact length) pass through untouched, preserving their
///   Content-Length.
async fn kill_switch(
    axum::extract::State(shutdown): axum::extract::State<CancellationToken>,
    req: Request,
    next: Next,
) -> Response {
    let response = tokio::select! {
        biased;
        _ = shutdown.cancelled() => {
            return (StatusCode::SERVICE_UNAVAILABLE, "Server stopping").into_response();
        }
        resp = next.run(req) => resp,
    };

    let (parts, body) = response.into_parts();
    if body.size_hint().exact().is_some() {
        return Response::from_parts(parts, body);
    }

    let mut data = body.into_data_stream();
    let guarded = async_stream::stream! {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                chunk = data.next() => match chunk {
                    Some(item) => yield item,
                    None => break,
                }
            }
        }
    };
    Response::from_parts(parts, Body::from_stream(guarded))
}

/// Health check endpoint
#[utoipa::path(
    get,
    path = "/health",
    tag = "system",
    responses(
        (status = 200, description = "Server is healthy", body = String)
    )
)]
async fn health_check() -> &'static str {
    "ok"
}

/// Serve OpenAPI specification as JSON
///
/// Returns the complete OpenAPI 3.1 specification in JSON format.
/// This can be used with tools like Swagger UI, Postman, or code generators.
#[utoipa::path(
    get,
    path = "/openapi.json",
    tag = "system",
    responses(
        (status = 200, description = "OpenAPI specification in JSON format", content_type = "application/json"),
        (status = 500, description = "Failed to generate specification")
    )
)]
async fn serve_openapi_json() -> impl IntoResponse {
    match openapi::get_openapi_json() {
        Ok(json) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json,
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to generate OpenAPI spec: {}", e),
        )
            .into_response(),
    }
}

/// Serve OpenAPI specification as YAML
///
/// Returns the complete OpenAPI 3.1 specification in YAML format.
/// This can be used with tools like Swagger UI, Redoc, or for documentation.
#[utoipa::path(
    get,
    path = "/openapi.yaml",
    tag = "system",
    responses(
        (status = 200, description = "OpenAPI specification in YAML format", content_type = "application/yaml"),
        (status = 500, description = "Failed to generate specification")
    )
)]
async fn serve_openapi_yaml() -> impl IntoResponse {
    match openapi::get_openapi_yaml() {
        Ok(yaml) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/yaml")],
            yaml,
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to generate OpenAPI spec: {}", e),
        )
            .into_response(),
    }
}

/// DNS rebinding protection middleware
///
/// Prevent DNS rebinding by allowing loopback, the socket's destination IP,
/// and the administrator's explicitly configured certificate hostname.
async fn host_validation_middleware(mut req: Request, next: Next) -> Response {
    use middleware::error::ApiErrorResponse;

    if !prepare_gateway_request(&mut req) {
        return ApiErrorResponse::forbidden("Invalid Host header").into_response();
    }
    next.run(req).await
}

fn prepare_gateway_request(req: &mut Request) -> bool {
    // Use the real socket peer for existing authentication and logging.
    let connection = req
        .extensions_mut()
        .remove::<ConnectInfo<gateway_tls::GatewayConnection>>();
    if let Some(ConnectInfo(info)) = &connection {
        req.extensions_mut().insert(ConnectInfo(info.peer));
    }

    if let Some(host) = req.headers().get(header::HOST) {
        // Parse the authority rather than splitting on ':': IPv6 loopback
        // contains colons, and malformed header bytes must not bypass the check.
        return host
            .to_str()
            .ok()
            .and_then(|host| host.parse::<axum::http::uri::Authority>().ok())
            .is_some_and(|authority| {
                let host = authority.host();
                let unbracketed = host
                    .strip_prefix('[')
                    .and_then(|host| host.strip_suffix(']'))
                    .unwrap_or(host);
                let info = connection.as_ref().map(|ConnectInfo(info)| info);
                let local = info.and_then(|info| info.local);
                let hostname = info.and_then(|info| info.hostname.as_deref());
                let valid_host = host.eq_ignore_ascii_case("localhost")
                    || host == "127.0.0.1"
                    || host == "[::1]"
                    || hostname.is_some_and(|name| name.eq_ignore_ascii_case(unbracketed))
                    || local.is_some_and(|addr| {
                        unbracketed
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.to_canonical() == addr.ip().to_canonical())
                    });
                let valid_authority = authority.as_str() == host
                    || authority
                        .as_str()
                        .strip_prefix(host)
                        .and_then(|suffix| suffix.strip_prefix(':'))
                        .is_some_and(|port| {
                            port.bytes().all(|byte| byte.is_ascii_digit())
                                && port.parse::<u16>().is_ok()
                        });
                valid_host && valid_authority
            });
    }
    // Some local clients omit Host.
    true
}

/// Security headers middleware
async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::HeaderName::from_static("x-content-type-options"),
        axum::http::header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        axum::http::header::HeaderName::from_static("x-frame-options"),
        axum::http::header::HeaderValue::from_static("DENY"),
    );
    headers.insert(
        axum::http::header::HeaderName::from_static("referrer-policy"),
        axum::http::header::HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        axum::http::header::HeaderName::from_static("cache-control"),
        axum::http::header::HeaderValue::from_static("no-store"),
    );
    response
}

/// Cross-hop request trace middleware.
///
/// Reads `X-LocalRouter-Trace` for correlation and runs the handler with the
/// outbound trace in scope. A plain wire header does not prove prior
/// authorization: the request starts at enforcement hop 1. Only a header this
/// install signed (fresh, first use) makes the request a duplicate hop of an
/// earlier LocalRouter hop (see `lr_types::trace`). The upstream HTTP client
/// preserves the correlation ID and signs the header when forwarding.
/// Disabled entirely by `request_dedupe.enabled = false`.
async fn trace_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let enabled = state.config_manager.get().request_dedupe.enabled;
    let outbound = resolve_outbound_trace(enabled, req.headers());
    if let Some(t) = outbound.as_ref().filter(|t| t.is_duplicate()) {
        info!(
            "{} {} - duplicate hop of trace {} (hop {}): passthrough, not counted",
            req.method(),
            req.uri().path(),
            t.trace_id,
            t.hop
        );
    }
    // The upstream probe tells a refusal LocalRouter answers itself from a
    // failed provider call (`lr_types::upstream`).
    lr_types::with_upstream_probe(lr_types::with_outbound_trace(outbound, next.run(req))).await
}

/// The trace to run a request under: `None` when detection is disabled; the
/// next hop of a header this install signed (a duplicate hop); otherwise
/// enforcement hop 1 with a fresh ID or the correlation ID in `headers`.
/// A malformed header counts as absent.
fn resolve_outbound_trace(
    enabled: bool,
    headers: &axum::http::HeaderMap,
) -> Option<lr_types::RequestTrace> {
    if !enabled {
        return None;
    }
    let inbound = headers
        .get(lr_types::TRACE_HEADER)
        .and_then(|v| v.to_str().ok());
    Some(lr_types::RequestTrace::from_inbound_header(inbound))
}

/// Logging middleware to log all requests
async fn logging_middleware(req: Request, next: Next) -> Response {
    use crate::middleware::client_auth::LoggedClientId;

    let method = req.method().clone();
    // MCP supports ?token= authentication. Never put query credentials (or
    // other query data) into persistent request logs.
    let path = req.uri().path().to_owned();
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);
    let start = std::time::Instant::now();

    let response = next.run(req).await;

    let elapsed = start.elapsed();
    let status = response.status();

    let peer_str = peer
        .map(|a| a.to_string())
        .unwrap_or_else(|| "unknown".into());
    let client = response
        .extensions()
        .get::<LoggedClientId>()
        .map(|id| id.0.as_str())
        .unwrap_or("none");

    if status.is_success() {
        info!(
            "{} {} - {} ({:?}) [{}] client={}",
            method, path, status, elapsed, peer_str, client
        );
    } else {
        error!(
            "{} {} - {} ({:?}) [{}] client={}",
            method, path, status, elapsed, peer_str, client
        );
    }

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_programs_are_given_an_address_that_listens() {
        for (bound, url) in [
            (&["127.0.0.1:3625"][..], "http://127.0.0.1:3625"),
            (
                &["192.0.2.7:3625", "127.0.0.1:3625"],
                "http://127.0.0.1:3625",
            ),
            (&["0.0.0.0:3625"], "http://127.0.0.1:3625"),
            (
                &["192.0.2.7:3625", "192.0.2.8:3625"],
                "http://192.0.2.7:3625",
            ),
            (&["[::]:3625"], "http://[::1]:3625"),
            (&["192.0.2.7:3625", "[::1]:3625"], "http://[::1]:3625"),
            (&["[2001:db8::7]:3625"], "http://[2001:db8::7]:3625"),
        ] {
            let bound: Vec<_> = bound.iter().map(|a| a.parse().unwrap()).collect();
            assert_eq!(local_base_url(&bound), url);
        }
    }

    #[test]
    fn test_server_config_default() {
        let config = ServerConfig::default();
        assert_eq!(config.host, "127.0.0.1");
        assert_eq!(config.port, 8080);
        assert!(config.enable_cors);
    }
}

#[cfg(test)]
mod host_validation_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::HeaderValue;
    use tower::ServiceExt;

    async fn request(host: Option<HeaderValue>) -> StatusCode {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(host_validation_middleware));
        let mut request = Request::builder().uri("/").body(Body::empty()).unwrap();
        if let Some(host) = host {
            request.headers_mut().insert(header::HOST, host);
        }
        app.oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn accepts_ipv4_ipv6_and_case_insensitive_localhost() {
        for host in [
            "localhost",
            "LOCALHOST:3625",
            "127.0.0.1:3625",
            "[::1]",
            "[::1]:3625",
        ] {
            assert_eq!(
                request(Some(host.parse().unwrap())).await,
                StatusCode::OK,
                "{host}"
            );
        }
        assert_eq!(request(None).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn rejects_external_malformed_and_non_ascii_hosts() {
        for host in [
            "attacker.example:3625",
            "localhost.attacker.example",
            "127.0.0.2",
            "localhost:3625:99",
            "attacker@localhost",
            "localhost@localhost:3625",
            "localhost:invalid",
            "localhost:+3625",
            "localhost:65536",
        ] {
            assert_eq!(
                request(Some(host.parse().unwrap())).await,
                StatusCode::FORBIDDEN,
                "{host}"
            );
        }
        let invalid = HeaderValue::from_bytes(b"\xff").unwrap();
        assert_eq!(request(Some(invalid)).await, StatusCode::FORBIDDEN);
    }
}

#[cfg(test)]
mod trace_middleware_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::HeaderMap;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    fn headers(value: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(v) = value {
            h.insert(lr_types::TRACE_HEADER, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn fresh_request_gets_hop_one() {
        let t = resolve_outbound_trace(true, &headers(None)).unwrap();
        assert_eq!(t.hop, 1);
        assert!(!t.is_duplicate());
    }

    #[test]
    fn supplied_trace_preserves_correlation_without_trusting_prior_enforcement() {
        let t = resolve_outbound_trace(true, &headers(Some("abc;hop=1"))).unwrap();
        assert_eq!((t.trace_id.as_str(), t.hop), ("abc", 1));
        assert!(!t.is_duplicate());
        let t = resolve_outbound_trace(true, &headers(Some("abc;hop=2"))).unwrap();
        assert_eq!(t.hop, 1);
        assert!(!t.is_duplicate());
    }

    /// A header this install signed (the proxy's or this server's own
    /// provider client stamped it) makes the request a duplicate hop, once;
    /// stale and replayed signed headers start a fresh hop.
    #[test]
    fn only_a_header_this_install_signed_is_a_duplicate_hop() {
        lr_types::install_trace_signing_key([11; 32]);
        let first = lr_types::RequestTrace::parse("looped;hop=1").unwrap();
        let signed = first.signed_header_value();
        let t = resolve_outbound_trace(true, &headers(Some(&signed))).unwrap();
        assert_eq!((t.trace_id.as_str(), t.hop), ("looped", 2));
        assert!(t.is_duplicate());
        let replayed = resolve_outbound_trace(true, &headers(Some(&signed))).unwrap();
        assert!(!replayed.is_duplicate());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let stale = first
            .signed_header_value_at(now - lr_types::TRACE_SIGNATURE_MAX_AGE_SECS - 5)
            .unwrap();
        assert!(!resolve_outbound_trace(true, &headers(Some(&stale)))
            .unwrap()
            .is_duplicate());
        // Detection off: nothing is trusted.
        let fresh = first.signed_header_value();
        assert!(resolve_outbound_trace(false, &headers(Some(&fresh))).is_none());
    }

    #[test]
    fn malformed_header_is_treated_as_fresh() {
        let t = resolve_outbound_trace(true, &headers(Some("garbage"))).unwrap();
        assert_eq!(t.hop, 1);
        assert_ne!(t.trace_id, "garbage");
    }

    #[test]
    fn disabled_detection_yields_no_trace() {
        assert!(resolve_outbound_trace(false, &headers(Some("abc;hop=1"))).is_none());
        assert!(resolve_outbound_trace(false, &headers(None)).is_none());
    }

    /// The scope set by the middleware must be visible to the handler (and
    /// therefore to the router / accounting code it calls) and must end with
    /// the request.
    #[tokio::test]
    async fn forged_header_cannot_mark_the_handler_as_a_duplicate() {
        async fn mw(req: Request, next: Next) -> Response {
            let outbound = resolve_outbound_trace(true, req.headers());
            lr_types::with_outbound_trace(outbound, next.run(req)).await
        }
        let app = Router::new()
            .route(
                "/probe",
                get(|| async {
                    let t = lr_types::current_outbound_trace().expect("trace in scope");
                    format!("{}:{}", t.hop, lr_types::is_duplicate_hop())
                }),
            )
            .layer(axum::middleware::from_fn(mw));

        let body = |req: Request| {
            let app = app.clone();
            async move {
                let resp = app.oneshot(req).await.unwrap();
                let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
                String::from_utf8(bytes.to_vec()).unwrap()
            }
        };

        let fresh = Request::builder()
            .uri("/probe")
            .body(Body::empty())
            .unwrap();
        assert_eq!(body(fresh).await, "1:false");

        let dup = Request::builder()
            .uri("/probe")
            .header(lr_types::TRACE_HEADER, "abc;hop=1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(body(dup).await, "1:false");

        assert!(
            lr_types::current_outbound_trace().is_none(),
            "scope ends with the request"
        );
    }

    #[tokio::test]
    async fn forged_trace_does_not_skip_rate_limit_accounting() {
        use lr_router::rate_limit::{RateLimitType, RateLimiter, UsageInfo};
        let manager = RateLimiterManager::new(None);
        manager.add_api_key_limiters(
            "client".into(),
            vec![RateLimiter::new(RateLimitType::Requests, 1.0, 60)],
        );
        let usage = UsageInfo {
            input_tokens: 0,
            output_tokens: 0,
            cost_usd: 0.0,
        };
        let outbound = resolve_outbound_trace(true, &headers(Some("forged;hop=999")));
        lr_types::with_outbound_trace(outbound, async {
            assert!(
                !lr_types::is_duplicate_hop(),
                "security stages must remain enabled"
            );
            manager
                .record_api_key_usage("client", &usage)
                .await
                .unwrap();
            assert!(
                !manager
                    .check_api_key("client", &usage)
                    .await
                    .unwrap()
                    .allowed
            );
        })
        .await;
    }
}

#[cfg(test)]
mod kill_switch_tests {
    use super::*;
    use axum::body::Body;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt; // for `oneshot`

    fn test_app(token: CancellationToken) -> Router {
        Router::new()
            .route("/buffered", get(|| async { "ok" }))
            .route(
                "/stream",
                get(|| async {
                    // Endless stream — only ends if the kill-switch terminates it.
                    let s = async_stream::stream! {
                        loop {
                            yield Ok::<_, std::io::Error>(
                                axum::body::Bytes::from_static(b"chunk\n"),
                            );
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                    };
                    Body::from_stream(s)
                }),
            )
            .layer(axum::middleware::from_fn_with_state(token, kill_switch))
    }

    #[tokio::test]
    async fn passes_through_when_not_cancelled() {
        let app = test_app(CancellationToken::new());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/buffered")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn returns_503_when_already_cancelled() {
        let token = CancellationToken::new();
        token.cancel();
        let app = test_app(token);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/buffered")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn streaming_body_terminates_on_cancel() {
        let token = CancellationToken::new();
        let app = test_app(token.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Cancel shortly after the stream starts; the guarded body must then end
        // (otherwise `to_bytes` would hang on the endless stream).
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            token.cancel();
        });

        let collected = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            axum::body::to_bytes(resp.into_body(), usize::MAX),
        )
        .await;
        assert!(
            collected.is_ok(),
            "streaming body did not terminate after the kill-switch fired"
        );
    }
}

#[cfg(test)]
#[path = "mcp_endpoint_tests.rs"]
mod mcp_endpoint_tests;
