//! Bringing the core up: every manager, service and listener, in the order
//! they depend on each other.

mod compaction_llm;
mod marketplace_install;
pub(crate) mod safety_engine;

use std::sync::Arc;

use anyhow::Context;
use lr_events::SharedEventSink;
use lr_providers::factory::{
    AnthropicProviderFactory, CerebrasProviderFactory, CloudflareAIProviderFactory,
    CohereProviderFactory, DeepInfraProviderFactory, DigitalOceanProviderFactory,
    FastFlowLMProviderFactory, GPT4AllProviderFactory, GeminiProviderFactory,
    GitHubCopilotProviderFactory, GitHubModelsProviderFactory, GroqProviderFactory,
    HuggingFaceProviderFactory, JanProviderFactory, KlusterAIProviderFactory,
    LMStudioProviderFactory, LlamaCppProviderFactory, Llm7ProviderFactory,
    LlmGatewayProviderFactory, LocalAIProviderFactory, MistralProviderFactory,
    NvidiaNimProviderFactory, OllamaProviderFactory, OpenAICodexProviderFactory,
    OpenAICompatibleProviderFactory, OpenAIProviderFactory, OpenCodeGoProviderFactory,
    OpenCodeZenProviderFactory, OpenRouterProviderFactory, PerplexityProviderFactory,
    SystemOneProviderFactory, TogetherAIProviderFactory, VercelAiGatewayProviderFactory,
    XAIProviderFactory, ZhipuProviderFactory,
};
use lr_providers::registry::ProviderRegistry;
use lr_server::ServerManager;
use tracing::{error, info, warn};

use crate::host::{AppHandle, Event};
use crate::{control, launcher};
use lr_api_keys as api_keys;
use lr_clients as clients;
use lr_config as config;
use lr_marketplace as marketplace;
use lr_mcp as mcp;
use lr_monitoring as monitoring;
use lr_oauth::browser as oauth_browser;
use lr_providers as providers;
use lr_router as router;
use lr_server as server;
use lr_skills as skills;

/// Build and start everything, registering it with `app`.
pub(crate) async fn bring_up(app: &AppHandle) -> anyhow::Result<()> {
    let app = app.clone();
    // One sink delivers every core event to the attached UIs.
    let event_sink: SharedEventSink = Arc::new(app.clone());

    // Initialize managers
    let mut config_manager = config::ConfigManager::load().await.unwrap_or_else(|e| {
        warn!("Failed to load config, using defaults: {}", e);
        config::ConfigManager::new(
            config::AppConfig::default(),
            lr_utils::paths::config_file().unwrap(),
        )
    });

    // Initialize unified client manager
    // Replaces both API key manager and OAuth client manager
    // Client secrets are stored in OS keychain, only metadata in config
    let client_manager = {
        let config = config_manager.get();
        Arc::new(clients::ClientManager::new(config.clients.clone()))
    };

    // Register client sync callback to keep ClientManager in sync with config
    // This prevents bugs where config changes aren't reflected in ClientManager
    {
        let client_manager_for_sync = client_manager.clone();
        config_manager.set_client_sync_callback(std::sync::Arc::new(move |clients| {
            client_manager_for_sync.sync_clients(clients);
        }));
    }

    // Initialize OAuth token store for short-lived access tokens
    // Tokens are stored in-memory only (1 hour expiry)
    let token_store = Arc::new(clients::TokenStore::new());

    // Initialize keychain for secure storage
    let keychain = api_keys::keychain_trait::CachedKeychain::auto().unwrap_or_else(|e| {
        error!("Failed to initialize keychain: {}", e);
        api_keys::keychain_trait::CachedKeychain::system()
    });

    // This install's trace signing key: lets the native server and the
    // proxy recognize a request an earlier hop of this install handled.
    lr_types::install_trace_signing_key(api_keys::trace_signing::load_or_ephemeral(&keychain));

    // Share credentials and refresh locks across login, health and transports.
    let mcp_oauth_manager = Arc::new(mcp::oauth::McpOAuthManager::new_with_keychain(
        keychain.clone(),
    ));

    // Initialize MCP server manager
    let mcp_server_manager = {
        let config = config_manager.get();
        let manager = Arc::new(mcp::McpServerManager::new_with_oauth_manager(
            mcp_oauth_manager.clone(),
        ));
        manager.load_configs(config.mcp_servers.clone());
        manager
    };

    // Initialize MCP OAuth managers
    let mcp_oauth_browser_manager = Arc::new(mcp::oauth_browser::McpOAuthBrowserManager::new(
        keychain.clone(),
        mcp_oauth_manager.clone(),
    ));

    // Initialize unified OAuth flow manager for inline OAuth flows
    let oauth_flow_manager = Arc::new(oauth_browser::OAuthFlowManager::new(keychain.clone()));

    // Initialize provider registry
    info!("Initializing provider registry...");
    let provider_registry = Arc::new(ProviderRegistry::new());

    // Register provider factories
    info!("Registering provider factories...");
    provider_registry.register_factory(Arc::new(OllamaProviderFactory));
    provider_registry.register_factory(Arc::new(OpenAIProviderFactory));
    provider_registry.register_factory(Arc::new(OpenAICompatibleProviderFactory));
    provider_registry.register_factory(Arc::new(AnthropicProviderFactory));
    provider_registry.register_factory(Arc::new(GeminiProviderFactory));
    provider_registry.register_factory(Arc::new(OpenRouterProviderFactory));
    provider_registry.register_factory(Arc::new(GroqProviderFactory));
    provider_registry.register_factory(Arc::new(MistralProviderFactory));
    provider_registry.register_factory(Arc::new(CohereProviderFactory));
    provider_registry.register_factory(Arc::new(TogetherAIProviderFactory));
    provider_registry.register_factory(Arc::new(PerplexityProviderFactory));
    provider_registry.register_factory(Arc::new(DeepInfraProviderFactory));
    provider_registry.register_factory(Arc::new(CerebrasProviderFactory));
    provider_registry.register_factory(Arc::new(XAIProviderFactory));
    provider_registry.register_factory(Arc::new(LMStudioProviderFactory));
    provider_registry.register_factory(Arc::new(JanProviderFactory));
    provider_registry.register_factory(Arc::new(GPT4AllProviderFactory));
    provider_registry.register_factory(Arc::new(LocalAIProviderFactory));
    provider_registry.register_factory(Arc::new(LlamaCppProviderFactory));
    // New free-tier providers
    provider_registry.register_factory(Arc::new(GitHubModelsProviderFactory));
    provider_registry.register_factory(Arc::new(NvidiaNimProviderFactory));
    provider_registry.register_factory(Arc::new(CloudflareAIProviderFactory));
    provider_registry.register_factory(Arc::new(Llm7ProviderFactory));
    provider_registry.register_factory(Arc::new(KlusterAIProviderFactory));
    provider_registry.register_factory(Arc::new(HuggingFaceProviderFactory));
    provider_registry.register_factory(Arc::new(ZhipuProviderFactory));
    provider_registry.register_factory(Arc::new(DigitalOceanProviderFactory));
    provider_registry.register_factory(Arc::new(OpenCodeZenProviderFactory));
    provider_registry.register_factory(Arc::new(OpenCodeGoProviderFactory));
    provider_registry.register_factory(Arc::new(LlmGatewayProviderFactory));
    provider_registry.register_factory(Arc::new(VercelAiGatewayProviderFactory));
    provider_registry.register_factory(Arc::new(FastFlowLMProviderFactory));
    // System One decision providers for servers the user runs or hosts
    for factory in SystemOneProviderFactory::all() {
        provider_registry.register_factory(Arc::new(factory));
    }
    // Local Embedded providers: LocalRouter launches the engine itself (found on
    // PATH or downloaded by LocalRouter)
    let engine_supervisor = lr_engines::Supervisor::new(
        &lr_utils::paths::config_dir().unwrap_or_else(|_| std::env::temp_dir()),
    );
    engine_supervisor.spawn_idle_reaper(std::time::Duration::from_secs(30));
    provider_registry.register_factory(Arc::new(
        lr_providers::embedded::OllayaEmbeddedProviderFactory::new(engine_supervisor.clone()),
    ));
    // Single-model decision engines, superseded by Ollaya: not offered for new
    // providers, kept so configured ones keep working.
    provider_registry.register_factory(Arc::new(
        lr_providers::embedded::LayaEmbeddedProviderFactory::new(engine_supervisor.clone()),
    ));
    provider_registry.register_factory(Arc::new(
        lr_providers::embedded::KevEmbeddedProviderFactory::new(engine_supervisor.clone()),
    ));
    provider_registry.register_factory(Arc::new(
        lr_providers::embedded::VonEmbeddedProviderFactory::new(engine_supervisor.clone()),
    ));
    provider_registry.register_factory(Arc::new(
        lr_providers::embedded::DeciderEmbeddedProviderFactory::new(engine_supervisor.clone()),
    ));
    // Models downloaded or imported in-app, served by llama.cpp.
    let local_models_library = Arc::new(lr_local_models::Library::open(
        lr_local_models::default_storage_dir(),
    ));
    provider_registry.register_factory(Arc::new(
        lr_providers::embedded::LlamaCppEmbeddedProviderFactory::new(
            local_models_library.clone(),
            engine_supervisor.clone(),
        ),
    ));
    provider_registry.register_factory(Arc::new(
        lr_providers::embedded::SdCppEmbeddedProviderFactory::new(engine_supervisor.clone()),
    ));
    // Hugging Face account (keychain), shared by downloads and passed to
    // Local Embedded engines as HF_TOKEN.
    let hf_hub = lr_local_models::HubClient::default();
    let hf_credentials =
        control::commands_local_models::hf_credentials(keychain.clone(), hf_hub.clone());
    {
        let credentials = hf_credentials.clone();
        lr_providers::embedded::set_hf_token_source(Arc::new(move || credentials.token()));
    }
    // Subscription providers (OAuth-based)
    provider_registry.register_factory(Arc::new(GitHubCopilotProviderFactory));
    provider_registry.register_factory(Arc::new(OpenAICodexProviderFactory));
    info!(
        "Registered {} provider factories",
        provider_registry.list_provider_types().len()
    );

    // On first startup, discover local LLM providers (Ollama, LM Studio)
    {
        let config = config_manager.get();
        if !config.setup_wizard_shown && config.providers.is_empty() {
            info!("First startup detected, discovering local LLM providers...");
            let discovered = providers::factory::discover_local_providers().await;

            if !discovered.is_empty() {
                info!("Discovered {} local provider(s)", discovered.len());
                if let Err(e) = config_manager.update(|cfg| {
                    for provider in &discovered {
                        let provider_config = match provider.provider_type.as_str() {
                            "ollama" => config::ProviderConfig::default_ollama(),
                            "lmstudio" => config::ProviderConfig::default_lmstudio(),
                            "jan" => config::ProviderConfig::default_jan(),
                            "gpt4all" => config::ProviderConfig::default_gpt4all(),
                            _ => continue,
                        };
                        info!(
                            "Auto-configuring discovered provider: {}",
                            provider.instance_name
                        );
                        cfg.providers.push(provider_config);
                    }
                }) {
                    warn!("Failed to save discovered providers to config: {}", e);
                }
            } else {
                info!("No local LLM providers discovered");
            }
        }
    }

    // Load provider instances from configuration
    info!("Loading provider instances from configuration...");
    let providers = config_manager.get().providers;
    for provider_config in providers {
        let provider_type = provider_config.provider_type.factory_id();

        // Convert provider_config JSON to HashMap
        let mut config_map = std::collections::HashMap::new();
        if let Some(provider_cfg) = provider_config.provider_config {
            if let Some(obj) = provider_cfg.as_object() {
                for (key, value) in obj {
                    if let Some(value_str) = value.as_str() {
                        config_map.insert(key.clone(), value_str.to_string());
                    } else {
                        config_map.insert(key.clone(), value.to_string());
                    }
                }
            }
        }

        // Inject api_key from keychain if not already in config_map
        // (post-migration: key in keychain only; legacy: key still in JSON)
        if !config_map.contains_key("api_key") {
            match lr_providers::key_storage::get_provider_key(&provider_config.name) {
                Ok(Some(api_key)) => {
                    config_map.insert("api_key".to_string(), api_key);
                }
                Ok(None) => {} // No key — fine for local providers (Ollama, LMStudio, etc.)
                Err(e) => {
                    tracing::warn!(
                        "Failed to retrieve API key for provider '{}' from keychain: {}",
                        provider_config.name,
                        e
                    );
                }
            }
        }

        // Inject custom headers from keychain (they may carry credentials, so
        // they are never written to the config file)
        if !config_map.contains_key("custom_headers") {
            let account = lr_providers::key_storage::custom_headers_account(&provider_config.name);
            match lr_providers::key_storage::get_provider_key(&account) {
                Ok(Some(headers)) => {
                    config_map.insert("custom_headers".to_string(), headers);
                }
                Ok(None) => {} // No custom headers configured
                Err(e) => {
                    tracing::warn!(
                        "Failed to retrieve custom headers for provider '{}' from keychain: {}",
                        provider_config.name,
                        e
                    );
                }
            }
        }

        // Create the provider instance
        if let Err(e) = provider_registry
            .create_provider(
                provider_config.name.clone(),
                provider_type.to_string(),
                config_map,
            )
            .await
        {
            tracing::warn!("Failed to load provider '{}': {}", provider_config.name, e);
            continue;
        }

        // Manual models, per-model visibility and overrides
        if !provider_config.models.is_default() {
            if let Err(e) = provider_registry
                .set_model_settings(&provider_config.name, provider_config.models.clone())
            {
                tracing::warn!(
                    "Failed to apply model settings for provider '{}': {}",
                    provider_config.name,
                    e
                );
            }
        }

        // Set enabled state
        if let Err(e) =
            provider_registry.set_provider_enabled(&provider_config.name, provider_config.enabled)
        {
            tracing::warn!(
                "Failed to set provider '{}' enabled state: {}",
                provider_config.name,
                e
            );
        }
    }
    info!(
        "Loaded {} provider instances",
        config_manager.get().providers.len()
    );

    // Initialize OAuth manager for subscription-based providers
    info!("Initializing OAuth manager...");
    let oauth_storage_path = lr_utils::paths::config_dir()
        .expect("Failed to get config directory")
        .join("oauth_credentials.json");
    let oauth_storage = Arc::new(
        providers::oauth::storage::OAuthStorage::new(oauth_storage_path)
            .await
            .expect("Failed to initialize OAuth storage"),
    );
    let oauth_manager = Arc::new(providers::oauth::OAuthManager::new(oauth_storage));

    // Register OAuth providers
    info!("Registering OAuth providers...");
    oauth_manager.register_provider(Arc::new(
        providers::oauth::github_copilot::GitHubCopilotOAuthProvider::with_keychain(
            keychain.clone(),
        ),
    ));
    oauth_manager.register_provider(Arc::new(
        providers::oauth::openai_codex::OpenAICodexOAuthProvider::new(keychain.clone()),
    ));
    oauth_manager.register_provider(Arc::new(
        providers::oauth::anthropic_claude::AnthropicClaudeOAuthProvider::new(keychain.clone()),
    ));
    info!("Registered 3 OAuth providers");

    // Initialize rate limiter
    info!("Initializing rate limiter...");
    let rate_limiter = Arc::new(router::RateLimiterManager::new(None));

    // Initialize metrics collector
    info!("Initializing metrics collector...");
    let metrics_db_path = lr_utils::paths::config_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("metrics.db");
    let metrics_db = Arc::new(
        monitoring::storage::MetricsDatabase::new(metrics_db_path).unwrap_or_else(|e| {
            tracing::error!("Failed to initialize metrics database: {}", e);
            panic!("Metrics database initialization failed");
        }),
    );
    let metrics_collector = Arc::new(monitoring::metrics::MetricsCollector::new(metrics_db));

    // Initialize free tier manager
    info!("Initializing free tier manager...");
    let free_tier_persist_path: Option<std::path::PathBuf> = lr_utils::paths::config_dir()
        .ok()
        .map(|d| d.join("free_tier_state.json"));
    let free_tier_manager = Arc::new(if let Some(ref path) = free_tier_persist_path {
        lr_router::FreeTierManager::load(path)
    } else {
        lr_router::FreeTierManager::new(free_tier_persist_path.clone())
    });

    // Subscription & usage-limit tracking. Installed globally so provider HTTP
    // clients and the gateway's request finalization can feed it.
    let usage_tracker = {
        let usage_config = config_manager.get().usage_tracking.clone();
        let tracker = match lr_utils::paths::config_dir() {
            Ok(dir) => {
                lr_usage::UsageTracker::load(dir.join("usage_limits_state.json"), usage_config)
            }
            Err(_) => lr_usage::UsageTracker::new(usage_config),
        };
        let tracker = Arc::new(tracker);
        lr_usage::install_global(tracker.clone());
        tracker
    };

    // Initialize shared health cache (used by both router and server)
    let health_cache = Arc::new(providers::health_cache::HealthCacheManager::new());

    // Initialize router
    info!("Initializing router...");
    let config_manager_arc = Arc::new(config_manager.clone());
    let app_router = router::Router::new(
        config_manager_arc.clone(),
        provider_registry.clone(),
        rate_limiter.clone(),
        metrics_collector.clone(),
        free_tier_manager.clone(),
    )
    .with_health_cache(health_cache.clone());

    let app_router = Arc::new(app_router);

    // Initialize server manager and start server
    info!("Initializing web server...");
    let server_manager = Arc::new(ServerManager::new());

    // Get server config from configuration
    let server_config = server::ServerConfig::from(&config_manager.get().server);

    let server_deps = lr_server::manager::ServerDependencies {
        router: app_router.clone(),
        mcp_server_manager: mcp_server_manager.clone(),
        rate_limiter: rate_limiter.clone(),
        provider_registry: provider_registry.clone(),
        config_manager: config_manager_arc.clone(),
        client_manager: client_manager.clone(),
        token_store: token_store.clone(),
        metrics_collector: metrics_collector.clone(),
        health_cache: Some(health_cache.clone()),
    };
    if let Err(e) = server_manager
        .start_with_retry(server_config, server_deps.clone())
        .await
    {
        error!("Server failed to start: {e:#}");
    }

    // HTTPS inspection proxy: shares the server's monitor store; started when
    // enabled in config or any client is in a proxy LLM mode. Its "ask" firewall
    // reuses the app's shared FirewallManager (same popup window as the gateway).
    // Duplicate-request detection switch, shared with both proxy kinds.
    let request_dedupe_flag =
        launcher::proxy::RequestDedupeFlag::new(config_manager.get().request_dedupe.enabled);

    let proxy_service: Option<Arc<launcher::proxy::ProxyService>> = {
        let cfg = config_manager.get();
        match server_manager.get_built_state().map(|s| {
            (
                s.monitor_store.clone(),
                s.mcp_gateway.firewall_manager.clone(),
                s.model_approval_tracker.clone(),
                s,
            )
        }) {
            Some((monitor_store, firewall_manager, model_approvals, app_state)) => {
                match launcher::proxy::ProxyService::new(
                    monitor_store,
                    metrics_collector.clone(),
                    client_manager.clone(),
                    config_manager.clone(),
                    firewall_manager,
                    model_approvals,
                    app_state,
                    cfg.proxy.host.clone(),
                    request_dedupe_flag.clone(),
                    usage_tracker.clone(),
                ) {
                    Ok(svc) => {
                        // The listener is a cheap loopback socket that is idle until a
                        // client actually proxies through it, so we always start it —
                        // that way selecting a proxy mode in the UI just works.
                        if let Err(e) = svc.start(cfg.proxy.port).await {
                            tracing::warn!("failed to start inspection proxy: {e}");
                        }
                        Some(Arc::new(svc))
                    }
                    Err(e) => {
                        tracing::warn!("failed to init inspection proxy: {e}");
                        None
                    }
                }
            }
            None => None,
        }
    };

    // Reverse proxies: one listener per client that wraps a local provider's
    // port. Listeners are reconciled from config on startup (and whenever
    // clients change), so a configured wrap survives a restart.
    let reverse_proxy_service: Option<Arc<launcher::reverse_proxy::ReverseProxyService>> =
        server_manager.get_built_state().map(|state| {
            Arc::new(launcher::reverse_proxy::ReverseProxyService::new(
                state.monitor_store.clone(),
                metrics_collector.clone(),
                client_manager.clone(),
                config_manager.clone(),
                request_dedupe_flag.clone(),
                state,
            ))
        });
    if let Some(svc) = reverse_proxy_service.clone() {
        // Bind now, before the UI is up, so wrapped providers are covered from
        // the moment the app starts.
        svc.restore_at_startup(&provider_registry).await;
    }

    // Attach the event sink to the config manager
    config_manager.set_event_sink(event_sink.clone());

    // Pick up edits made to settings.yaml outside the app. The app's
    // own saves are recognized by content hash and do not reload; an
    // edit that fails validation leaves the running config in place
    // and is reported to the UI (`config-reload-failed`).
    match config_manager.start_watching() {
        Ok(watcher) => {
            app.manage(watcher);
        }
        Err(e) => {
            // Not fatal: the app works, outside edits just need a restart.
            tracing::error!("Failed to start config file watcher: {}", e);
        }
    }

    // A reload from disk can change anything, so tell every view to
    // refetch, not only the ones listening for `config-changed`. The
    // backend listeners of these events (reverse-proxy and proxy
    // reconciliation, client config sync, MCP permission notices,
    // push relay) run as they would for an edit made in the app.
    {
        let app_handle = app.clone();
        app.listen(lr_config::EVENT_CONFIG_RELOADED, move |event| {
            let applied = serde_json::from_str::<lr_config::ConfigReloaded>(event.payload())
                .map(|payload| payload.applied)
                .unwrap_or(false);
            if !applied {
                return;
            }
            // Off the event-dispatch thread: these emits run other
            // listeners, and the tray rebuild is not instant.
            let app_handle = app_handle.clone();
            tokio::spawn(async move {
                for name in [
                    "clients-changed",
                    "strategies-changed",
                    "providers-changed",
                    "mcp-servers-changed",
                    "skills-changed",
                ] {
                    if let Err(e) = app_handle.emit(name, ()) {
                        tracing::error!("Failed to emit {} after config reload: {}", name, e);
                    }
                }
                if let Err(e) = control::tray::rebuild_tray_menu(&app_handle) {
                    tracing::error!("Failed to rebuild tray menu after config reload: {}", e);
                }
            });
        });
    }

    // Store managers
    app.manage(Arc::new(lr_replay::ReplayManager::new(
        config_manager
            .config_path()
            .parent()
            .context("Config directory is unavailable")?
            .join("replay"),
    )));
    app.manage(Arc::new(lr_config::UiStateStore::open_in(
        config_manager
            .config_path()
            .parent()
            .context("Config directory is unavailable")?,
    )));
    app.manage(config_manager.clone());
    app.manage(client_manager.clone());
    app.manage(token_store.clone());
    app.manage(mcp_server_manager.clone());
    app.manage(mcp_oauth_manager.clone());
    app.manage(mcp_oauth_browser_manager.clone());
    app.manage(oauth_flow_manager.clone());
    app.manage(provider_registry.clone());
    app.manage(engine_supervisor.clone());
    app.manage(local_models_library.clone());
    // Downloads change which models a Local Embedded provider serves:
    // refresh the cached model lists so open pickers update.
    {
        let registry = provider_registry.clone();
        let handle = app.clone();
        lr_providers::embedded::set_models_changed_hook(Arc::new(move |provider_type| {
            control::commands_providers::notify_provider_models_changed(
                registry.clone(),
                handle.clone(),
                provider_type,
            );
        }));
        let registry = provider_registry.clone();
        let handle = app.clone();
        app.listen(
            control::commands_local_models::EVENT_LIBRARY_CHANGED,
            move |_event| {
                control::commands_providers::notify_provider_models_changed(
                    registry.clone(),
                    handle.clone(),
                    lr_providers::embedded::llamacpp::PROVIDER_TYPE,
                );
            },
        );
    }
    let local_models = control::commands_local_models::LocalModels::new(
        local_models_library.clone(),
        hf_credentials.clone(),
        hf_hub.clone(),
        Arc::new(control::commands_local_models::AppEventSink(app.clone())),
    );
    lr_providers::embedded::set_image_model_backend(local_models.image_backend());
    app.manage(local_models);
    app.manage(Arc::new(lr_engines::InstallRunner::new()));
    app.manage(server_manager.clone());
    app.manage(app_router.clone());
    if let Some(proxy) = proxy_service.clone() {
        // Keeps the listener bound where the config says, and tool
        // configs that were set up for the proxy pointing at it:
        // rebinds on a server restart or a changed `proxy.host/port`,
        // rewrites a configured tool's proxy URL when the port or the
        // client's secret changes, and removes it when the client
        // leaves proxy mode or is deleted.
        let proxy_sync = launcher::proxy_sync::ProxyClientSync::spawn(
            proxy.clone(),
            config_manager.clone(),
            client_manager.clone(),
        );
        let sync = proxy_sync.clone();
        app.listen("clients-changed", move |_event| sync.clients_changed());
        let sync = proxy_sync.clone();
        app.listen("config-changed", move |_event| sync.config_changed());
        let sync = proxy_sync.clone();
        app.listen("server-restart-requested", move |_event| {
            sync.restart_requested()
        });
        app.manage(proxy_sync);
        // Keeps the combined CA bundle (OS roots + our CA) that
        // SSL_CERT_FILE-style tool configs point at in step with the
        // OS trust store.
        launcher::ca_bundle::spawn_refresher(proxy.ca_cert_path());
        app.manage(proxy);
    }
    if let Some(reverse) = reverse_proxy_service.clone() {
        app.manage(reverse);
    }
    app.manage(request_dedupe_flag.clone());
    app.manage(rate_limiter.clone());
    app.manage(free_tier_manager.clone());
    app.manage(oauth_manager.clone());
    app.manage(metrics_collector.clone());

    // Usage limits: tracker + background poller (also drives the tray
    // title and the "Usage limits" tray menu section).
    app.manage(usage_tracker.clone());
    let usage_poller =
        control::usage_poller::UsagePoller::new(usage_tracker.clone(), provider_registry.clone());
    usage_poller.start(app.clone());
    usage_tracker.set_reset_executor(control::usage_resets::AppResetExecutor::new(
        &usage_tracker,
        &usage_poller,
    ));
    app.manage(usage_poller);

    // Initialize skill manager and script executor
    let mut skill_manager = skills::SkillManager::new();
    skill_manager.set_event_sink(event_sink.clone());
    let skills_config = config_manager.get().skills.clone();
    skill_manager.initial_scan(&skills_config.paths, &skills_config.disabled_skills);
    skill_manager.start_cleanup_task();
    let skill_manager = Arc::new(skill_manager);
    let script_executor = Arc::new(skills::executor::ScriptExecutor::new());

    // Start file watcher for skill sources
    let skill_manager_for_watcher = skill_manager.clone();
    let config_manager_for_watcher = config_manager.clone();
    let watcher_paths = skills_config.paths.clone();
    match skills::SkillWatcher::start(
        watcher_paths,
        Arc::new(move |_affected_paths| {
            let config = config_manager_for_watcher.get();
            skill_manager_for_watcher.rescan(&config.skills.paths, &config.skills.disabled_skills);
        }),
    ) {
        Ok(watcher) => {
            app.manage(Arc::new(watcher));
            info!("Skills file watcher started");
        }
        Err(e) => {
            warn!("Failed to start skills file watcher: {}", e);
        }
    }

    app.manage(skill_manager.clone());
    app.manage(script_executor.clone());
    info!("Skills system initialized");

    // Initialize marketplace service (always created, checks enabled state internally)
    let marketplace_service: Option<Arc<marketplace::MarketplaceService>> = {
        let config = config_manager.get();
        let data_dir =
            lr_utils::paths::config_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

        let service = marketplace::MarketplaceService::new(config.marketplace.clone(), data_dir);
        info!(
            "Marketplace service initialized (mcp_enabled: {}, skills_enabled: {})",
            config.marketplace.mcp_enabled, config.marketplace.skills_enabled
        );
        Some(Arc::new(service))
    };

    if let Some(service) = &marketplace_service {
        marketplace_install::wire(
            service,
            &config_manager,
            &mcp_server_manager,
            &skill_manager,
            &app,
        );
    }

    app.manage(marketplace_service.clone());

    // Get AppState from server manager and manage it for control commands
    if let Some(app_state) = server_manager.get_built_state() {
        info!("Managing AppState for control commands");

        // Obtain context management config for virtual servers
        let context_management_config = config_manager.get().context_management.clone();

        // Register skills virtual server
        let skills_config = config_manager.get().skills.clone();
        let skills_vs = Arc::new(lr_mcp::gateway::virtual_skills::SkillsVirtualServer::new(
            skill_manager.clone(),
            context_management_config.clone(),
            skills_config,
        ));
        app_state
            .mcp_gateway
            .register_virtual_server(skills_vs.clone());
        app.manage(skills_vs);
        info!("Skills virtual server registered");
        let gateway_for_skill_changes = Arc::downgrade(&app_state.mcp_gateway);
        skill_manager.set_change_callback(Arc::new(move || {
            if let Some(gateway) = gateway_for_skill_changes.upgrade() {
                tokio::spawn(async move {
                    gateway.notify_skills_changed().await;
                });
            }
        }));

        // Capture vector search setting before moving config
        let vector_search_enabled = context_management_config.vector_search_enabled;

        // Register context-mode virtual server
        let context_mode_vs = Arc::new(
            lr_mcp::gateway::context_mode::ContextModeVirtualServer::new(context_management_config),
        );
        // Initialize embedding service for semantic vector search.
        // The service is always created (for status/download UI), but only
        // used for actual search when vector_search_enabled is true.
        let embedding_service: Option<Arc<lr_embeddings::EmbeddingService>> = {
            match lr_utils::paths::config_dir() {
                Ok(base_dir) => {
                    let service = Arc::new(lr_embeddings::EmbeddingService::new(&base_dir));
                    *app_state.embedding_service.write() = Some(service.clone());
                    // Auto-load if already downloaded and vector search is enabled
                    if vector_search_enabled && service.is_downloaded() {
                        if let Err(e) = service.ensure_loaded() {
                            tracing::warn!("Failed to auto-load embedding model: {}", e);
                        }
                    }
                    info!("Embedding service initialized (downloaded: {}, loaded: {}, vector_search_enabled: {})",
                        service.is_downloaded(), service.is_loaded(), vector_search_enabled);
                    if vector_search_enabled {
                        Some(service)
                    } else {
                        None
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to determine config dir for embeddings: {}", e);
                    None
                }
            }
        };

        // Pass embedding service to context-mode virtual server for session stores
        if let Some(ref es) = embedding_service {
            context_mode_vs.set_embedding_service(Some(Arc::clone(es)));
        }

        app_state
            .mcp_gateway
            .register_virtual_server(context_mode_vs.clone());
        app.manage(context_mode_vs);
        info!("Context-mode virtual server registered");

        // Register marketplace virtual server if available
        if let Some(ref service) = marketplace_service {
            let marketplace_vs = Arc::new(
                lr_mcp::gateway::virtual_marketplace::MarketplaceVirtualServer::new(
                    service.clone(),
                ),
            );
            app_state
                .mcp_gateway
                .register_virtual_server(marketplace_vs);
            info!("Marketplace virtual server registered");
        }

        // Initialize memory service (per-client enablement checked at runtime)
        {
            let memory_config = config_manager.get().memory.clone();
            match lr_utils::paths::config_dir() {
                Ok(base_dir) => {
                    let memory_dir = base_dir.join("memory");
                    let service = Arc::new(match embedding_service {
                        Some(ref es) => lr_memory::MemoryService::with_embedding_service(
                            memory_config,
                            memory_dir,
                            Arc::clone(es),
                        ),
                        None => lr_memory::MemoryService::new(memory_config, memory_dir),
                    });
                    *app_state.memory_service.write() = Some(service.clone());
                    app_state
                        .mcp_via_llm_manager
                        .set_memory_service(Some(service.clone()));

                    // Wire up compaction LLM (uses Router to call LLM for summarization)
                    service.set_compaction_llm(Arc::new(compaction_llm::RouterCompactionLlm {
                        router: app_router.clone(),
                    }));

                    // Wire up monitor store for compaction events
                    service.set_monitor_store(app_state.monitor_store.clone());

                    // Start session monitor (checks for expired sessions → triggers compaction)
                    service.start_session_monitor();

                    // Register _memory virtual server
                    let memory_vs = Arc::new(
                        lr_mcp::gateway::virtual_memory::MemoryVirtualServer::new(service),
                    );
                    app_state.mcp_gateway.register_virtual_server(memory_vs);
                    info!("Memory virtual server registered");
                }
                Err(e) => {
                    tracing::warn!("Failed to determine config dir for memory: {}", e);
                }
            }
        }

        // Initialize coding agent manager
        {
            let coding_agents_config = config_manager.get().coding_agents.clone();
            let coding_agent_manager = Arc::new(
                lr_coding_agents::manager::CodingAgentManager::new(coding_agents_config),
            );
            // Register coding agents virtual server
            let coding_agents_vs = Arc::new(
                lr_mcp::gateway::virtual_coding_agents::CodingAgentVirtualServer::new(
                    coding_agent_manager.clone(),
                ),
            );
            app_state
                .mcp_gateway
                .register_virtual_server(coding_agents_vs);

            // Subscribe to session changes and forward as events
            {
                let mut rx = coding_agent_manager.subscribe_changes();
                let app_handle = app.clone();
                tokio::spawn(async move {
                    while rx.recv().await.is_ok() {
                        let _ = app_handle.emit("coding-agents-changed", ());
                    }
                });
            }

            app.manage(coding_agent_manager);
            info!("Coding agents virtual server registered");
        }

        // Initialize safety engine for guardrails
        {
            let engine = safety_engine::build(&config_manager.get());
            info!("Guardrails: {} safety models loaded", engine.model_count());
            *app_state.safety_engine.write() = Some(Arc::new(engine));
        }

        // The secret scanner is built in AppState::new, before the
        // server accepts requests.

        // Attach the event sink to AppState
        app_state.set_event_sink(event_sink.clone());

        // Manage the MCP via LLM manager separately for command access
        app.manage(app_state.mcp_via_llm_manager.clone());

        let app_state = Arc::new(app_state);
        app.manage(app_state.clone());
        app_state
            .mcp_gateway
            .register_virtual_server(Arc::new(control::admin_mcp::AdminMcp::new(
                app.clone(),
                &app_state,
            )));

        // Read the latest config after taking the lock so separate
        // settings events cannot apply stale permissions out of order.
        let permission_updates = Arc::new(tokio::sync::Mutex::new(()));
        for event in ["clients-changed", "config-changed"] {
            let config_manager = config_manager.clone();
            let gateway = app_state.mcp_gateway.clone();
            let updates = permission_updates.clone();
            app.listen(event, move |_event| {
                let config_manager = config_manager.clone();
                let gateway = gateway.clone();
                let updates = updates.clone();
                tokio::spawn(async move {
                    let _guard = updates.lock().await;
                    let config = config_manager.get();
                    let enabled_servers: Vec<_> = config
                        .mcp_servers
                        .iter()
                        .filter(|server| server.enabled)
                        .map(|server| server.id.clone())
                        .collect();
                    gateway
                        .check_and_notify_permission_changes(&config.clients, &enabled_servers)
                        .await;
                });
            });
        }

        // The engine has a copy of its providers' addresses and keys.
        {
            let handle = app.clone();
            let config_manager = config_manager.clone();
            let state = app_state.clone();
            app.listen("providers-changed", move |_event| {
                if config_manager.get().guardrails.safety_models.is_empty() {
                    return;
                }
                let (handle, config_manager, state) =
                    (handle.clone(), config_manager.clone(), state.clone());
                tokio::task::spawn_blocking(move || {
                    safety_engine::rebuild(&handle, &config_manager, &state);
                });
            });
        }

        // Push Relay settings take effect as soon as they are written.
        // Every settings write goes through `ConfigManager::update`
        // (which emits config-changed after syncing the client
        // manager the relay reads clients from); client edits also
        // emit clients-changed. Both reach the relay through
        // `sync_push_relay_settings`, which is idempotent.
        for event in ["config-changed", "clients-changed"] {
            let app_state = app_state.clone();
            app.listen(event, move |_event| {
                let app_state = app_state.clone();
                tokio::spawn(async move {
                    app_state.sync_push_relay_settings();
                });
            });
        }

        // The held (Ask) queue changed: the Push Relay page refreshes
        if let Some(relay) = &app_state.push_relay {
            let app_handle = app.clone();
            relay.set_held_changed_listener(std::sync::Arc::new(move || {
                if let Err(e) = app_handle.emit("push-approvals-changed", ()) {
                    tracing::debug!("Failed to emit push-approvals-changed: {}", e);
                }
            }));
        }

        // Re-evaluate pending firewall approvals when permissions or strategies change.
        // clients-changed: covers client permission updates (MCP, model, guardrails)
        // strategies-changed: covers strategy updates (e.g. free_tier_fallback)
        let make_reeval_handler = |app_state: std::sync::Arc<lr_server::state::AppState>,
                                   config_manager: lr_config::ConfigManager,
                                   app_handle: AppHandle| {
            move |_event: Event| {
                control::commands_clients::reevaluate_pending_approvals(
                    &app_handle,
                    &app_state.mcp_gateway.firewall_manager,
                    &config_manager,
                    &app_state.model_approval_tracker,
                    &app_state.guardrail_approval_tracker,
                    &app_state.guardrail_denial_tracker,
                    &app_state.free_tier_approval_tracker,
                    &app_state.auto_router_approval_tracker,
                );

                if let Err(e) = control::tray::rebuild_tray_menu(&app_handle) {
                    tracing::warn!("Failed to rebuild tray menu after re-evaluation: {}", e);
                }
                if let Some(tray_manager) =
                    app_handle.try_state::<Arc<control::tray_graph_manager::TrayGraphManager>>()
                {
                    tray_manager.notify_activity();
                }
            }
        };

        app.listen(
            "clients-changed",
            make_reeval_handler(app_state.clone(), config_manager.clone(), app.clone()),
        );
        app.listen(
            "strategies-changed",
            make_reeval_handler(app_state.clone(), config_manager.clone(), app.clone()),
        );
        info!("Registered clients/strategies-changed listeners for firewall re-evaluation");

        control::approvals::forward_requests(&app, &app_state);
    } else {
        error!("Failed to get AppState from server manager");
    }

    // Restart the server when its listen address changes, whether
    // through the UI or an edit to the config file, so a new port
    // takes effect without a separate restart.
    {
        let config_manager = config_manager.clone();
        let app_handle = app.clone();
        let applied =
            parking_lot::Mutex::new(server::ServerConfig::from(&config_manager.get().server));
        app.listen("config-changed", move |_event| {
            let mut applied = applied.lock();
            let current = server::ServerConfig::from(&config_manager.get().server);
            if *applied != current {
                info!("Gateway network settings changed; restarting server");
                *applied = current;
                drop(applied);
                let _ = app_handle.emit("server-restart-requested", ());
            }
        });
    }

    // Start or restart using the current configuration. The manager
    // owns retry cancellation and publishes status for every outcome.
    let server_for_restart = server_manager.clone();
    let deps_for_restart = server_deps.clone();
    app.listen("server-restart-requested", move |_event| {
        let server = server_for_restart.clone();
        let deps = deps_for_restart.clone();
        tokio::spawn(async move {
            let config = server::ServerConfig::from(&deps.config_manager.get().server);
            if let Err(error) = server.start_with_retry(config, deps).await {
                error!("Failed to restart server: {error:#}");
            }
        });
    });

    // The tray menu's Start/Stop item follows the server status.
    let app_handle = app.clone();
    app.listen("server-status-changed", move |_event| {
        if let Err(e) = control::tray::rebuild_tray_menu(&app_handle) {
            error!(
                "Failed to update the tray menu after a status change: {}",
                e
            );
        }
    });
    // Health issues are listed in the tray menu.
    let app_handle = app.clone();
    app.listen("health-status-changed", move |_event| {
        if let Err(e) = control::tray::rebuild_tray_menu(&app_handle) {
            error!(
                "Failed to update the tray menu after a health change: {}",
                e
            );
        }
    });

    // Attach the event sink to the server state
    if let Some(state) = server_manager.get_built_state() {
        state.set_event_sink(event_sink.clone());

        // Spawn background aggregation task for metrics
        let metrics_db = state.metrics_collector.db();
        tokio::spawn(async move {
            let _ = monitoring::aggregation_task::spawn_aggregation_task(metrics_db).await;
        });
        info!("Spawned metrics aggregation task");

        // Initialize health cache with current providers and MCP servers
        let health_cache = state.health_cache.clone();
        {
            use providers::health_cache::ItemHealth;

            // Initialize providers - disabled ones get disabled status
            let providers = provider_registry.list_providers();
            for provider_info in providers {
                if provider_info.enabled {
                    health_cache.update_provider(
                        &provider_info.instance_name,
                        ItemHealth::pending(provider_info.instance_name.clone()),
                    );
                } else {
                    health_cache.update_provider(
                        &provider_info.instance_name,
                        ItemHealth::disabled(provider_info.instance_name.clone()),
                    );
                }
            }

            // Initialize MCP servers - disabled ones get disabled status
            let mcp_configs = mcp_server_manager.list_configs();
            for config in mcp_configs {
                if config.enabled {
                    health_cache
                        .update_mcp_server(&config.id, ItemHealth::pending(config.name.clone()));
                } else {
                    health_cache.update_mcp_server(&config.id, ItemHealth::disabled(config.name));
                }
            }
        }

        info!(
            "Health cache initialized with {} providers and {} MCP servers",
            provider_registry.list_providers().len(),
            mcp_server_manager.list_configs().len()
        );

        tokio::spawn(control::health_checks::run(state));
    }

    // Refresh model cache for tray menu
    info!("Refreshing model cache...");
    let provider_registry_clone = provider_registry.clone();
    let app_handle_clone = app.clone();
    tokio::spawn(async move {
        if let Err(e) = provider_registry_clone.refresh_model_cache().await {
            error!("Failed to refresh model cache: {}", e);
        } else {
            info!("Model cache refreshed successfully");
            // Rebuild tray menu with models
            if let Err(e) = control::tray::rebuild_tray_menu(&app_handle_clone) {
                error!("Failed to rebuild tray menu after model refresh: {}", e);
            }
        }
    });

    // Initialize tray graph manager
    info!("Initializing tray graph manager...");
    let ui_config = config_manager.get().ui.clone();
    let tray_graph_manager = Arc::new(control::tray::TrayGraphManager::new(app.clone(), ui_config));
    app.manage(tray_graph_manager.clone());
    info!("Tray graph manager initialized");

    // Set tray graph manager on AppState for request handlers
    if let Some(app_state) = server_manager.get_built_state() {
        app_state.set_tray_graph_manager(tray_graph_manager.clone());
        info!("Tray graph manager set on AppState");
    }

    // Feed the tray graph from the metrics choke point: every recorded
    // request (server routes, HTTPS inspection proxy, ...) reports its
    // token count here, so Fast/Medium modes see the same traffic the
    // metrics store does without per-path record_tokens plumbing.
    let tray_graph_manager_for_metrics = tray_graph_manager.clone();
    metrics_collector.set_on_metrics_recorded(move |request| match request {
        Some(req) => tray_graph_manager_for_metrics.record_request(req),
        None => tray_graph_manager_for_metrics.notify_activity(),
    });
    info!("Metrics callback registered with tray graph manager");

    // Debounced config sync for clients with sync_config enabled
    {
        let (sync_tx, mut sync_rx) = tokio::sync::mpsc::channel::<()>(16);

        // Spawn debounced sync task
        let cm_for_sync = config_manager.clone();
        let client_mgr_for_sync = client_manager.clone();
        let pr_for_sync = provider_registry.clone();
        tokio::spawn(async move {
            // Sync on startup
            control::commands_clients::sync_all_clients(
                &cm_for_sync,
                &client_mgr_for_sync,
                &pr_for_sync,
            )
            .await;

            loop {
                // Wait for a signal
                if sync_rx.recv().await.is_none() {
                    break;
                }
                // Drain any queued signals
                while sync_rx.try_recv().is_ok() {}
                // Debounce: wait then drain again
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                while sync_rx.try_recv().is_ok() {}
                // Sync all clients
                control::commands_clients::sync_all_clients(
                    &cm_for_sync,
                    &client_mgr_for_sync,
                    &pr_for_sync,
                )
                .await;
            }
        });

        // Listen for model and strategy changes to trigger sync
        let sync_tx_models = sync_tx.clone();
        app.listen("models-changed", move |_event| {
            let _ = sync_tx_models.try_send(());
        });

        let sync_tx_strategies = sync_tx;
        app.listen("strategies-changed", move |_event| {
            let _ = sync_tx_strategies.try_send(());
        });
    }

    // Reverse-proxy listeners follow client config: a client switched
    // into (or out of) reverse-proxy mode, re-pointed, disabled, or
    // deleted must be reflected in what is actually bound. Debounced
    // the same way, since binding a port is not free.
    {
        let (rp_tx, mut rp_rx) = tokio::sync::mpsc::channel::<()>(16);
        let app_handle_rp = app.clone();
        tokio::spawn(async move {
            loop {
                if rp_rx.recv().await.is_none() {
                    break;
                }
                while rp_rx.try_recv().is_ok() {}
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                while rp_rx.try_recv().is_ok() {}
                control::commands_reverse_proxy::sync_reverse_proxies(&app_handle_rp).await;
            }
        });
        app.listen("clients-changed", move |_event| {
            let _ = rp_tx.try_send(());
        });
    }

    // Start background free tier persistence (every 60 seconds)
    let free_tier_manager_persist = free_tier_manager.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            if let Err(e) = free_tier_manager_persist.persist() {
                tracing::error!("Failed to persist free tier state: {}", e);
            }
        }
    });

    Ok(())
}
