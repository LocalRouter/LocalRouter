//! App-side wiring for reverse-proxy listeners.
//!
//! One listener per client in [`LlmMode::ReverseProxy`], each bound to the port
//! a local provider used to own and forwarding to wherever that provider was
//! relocated. Listeners are reconciled from config: [`ReverseProxyService::sync`]
//! starts what should be running, stops what shouldn't, and restarts anything
//! whose binding changed.
//!
//! Bind failures are recorded, not fatal. The overwhelmingly common one is
//! "the provider is still sitting on that port" (relocation not done yet), and
//! that has to surface in the setup UI as an explainable state rather than
//! taking the app down.

use std::collections::HashMap;
use std::sync::Arc;

use lr_config::{Client, ClientReverseProxy, ConfigManager};
use lr_proxy::passive::PassiveInterceptor;
use lr_proxy::reverse::{ReverseClient, ReverseProxy, ReverseRecorder};
use lr_types::{AppError, AppResult};
use parking_lot::Mutex;

use crate::launcher::proxy::{AppClientNames, CatalogPricing, RequestDedupeFlag};
use crate::launcher::reverse_setup;

/// Automatic relocation commands operate on local ports only. Never use them
/// for a remote upstream, even when a client uses a known provider template.
fn local_upstream_port(upstream: &str) -> Option<u16> {
    let (host, port) = lr_proxy::reverse::parse_http_upstream(upstream).ok()?;
    let loopback = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1";
    // The relocation plans bind specifically to 127.0.0.1.
    loopback.then_some(port)
}

/// How long to keep retrying a bind, for the window where a relocated provider
/// is still releasing its old port.
const BIND_RETRIES: u32 = 10;
const BIND_RETRY_DELAY_MS: u64 = 300;

/// A live listener owned by one client.
struct RunningListener {
    port: u16,
    /// The address to listen on, as configured.
    configured_host: String,
    /// The upstream exactly as configured. Compared against config on sync, so
    /// it must be the configured string — comparing against the *normalized*
    /// form would differ whenever the URL carries a path (`…:1235/v1`) and
    /// restart the listener on every sync.
    configured_upstream: String,
    /// Where traffic actually goes (normalized), for display.
    upstream: String,
    shutdown: tokio::sync::oneshot::Sender<()>,
}

impl RunningListener {
    /// Whether this is the listener that `config` asks for.
    fn serves(&self, config: &ClientReverseProxy) -> bool {
        self.port == config.listen_port
            && self.configured_host == config.listen_host
            && self.configured_upstream == config.upstream_base()
    }
}

/// Current state of one client's reverse-proxy listener, for the UI.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ReverseListenerState {
    pub running: bool,
    pub port: Option<u16>,
    pub upstream: Option<String>,
    /// Why the listener isn't running (usually: the port is still occupied).
    pub error: Option<String>,
}

/// Owns every reverse-proxy listener and reconciles them against config.
pub struct ReverseProxyService {
    recorder: Arc<lr_proxy::active::ActiveInterceptor>,
    config_manager: ConfigManager,
    dedupe: RequestDedupeFlag,
    running: Mutex<HashMap<String, RunningListener>>,
    /// Last bind/start failure per client, cleared on success.
    errors: Mutex<HashMap<String, String>>,
    /// Where held bytes of streamed request bodies spill, encrypted.
    spill: Option<Arc<lr_proxy::spill::SpillConfig>>,
    /// Providers learned to refuse a chunked (streamed, rewritten) body.
    length_required: Arc<lr_proxy::framing::LengthRequiredHosts>,
}

/// The spill configuration for reverse-proxy listeners: its own directory,
/// cleaned of what a crash left there, spending from the disk budget shared
/// with the HTTPS proxy. `None` (held bytes stay in RAM, capped) when the
/// config directory is unavailable.
fn reverse_spill() -> Option<Arc<lr_proxy::spill::SpillConfig>> {
    let dir = lr_utils::paths::config_dir().ok()?.join("proxy");
    Some(reverse_spill_in(&dir))
}

fn reverse_spill_in(proxy_dir: &std::path::Path) -> Arc<lr_proxy::spill::SpillConfig> {
    crate::launcher::proxy::shared_spill(proxy_dir.join("spill-reverse"), "reverse proxy")
}

/// Providers learned to need a `Content-Length` for a transformed body,
/// persisted like the HTTPS proxy's learned hosts but in a file of their own
/// (keyed by the relocated provider's `host:port`), so neither overwrites
/// the other. In memory only when the config directory is unavailable.
fn reverse_length_required() -> Arc<lr_proxy::framing::LengthRequiredHosts> {
    match lr_utils::paths::config_dir() {
        Ok(dir) => reverse_length_required_in(&dir.join("proxy")),
        Err(_) => Default::default(),
    }
}

fn reverse_length_required_in(
    proxy_dir: &std::path::Path,
) -> Arc<lr_proxy::framing::LengthRequiredHosts> {
    Arc::new(lr_proxy::framing::LengthRequiredHosts::persistent(
        Vec::new(),
        proxy_dir.join("length_required_providers.json"),
    ))
}

impl ReverseProxyService {
    pub fn new(
        monitor_store: Arc<lr_monitor::MonitorEventStore>,
        metrics_collector: Arc<lr_monitoring::metrics::MetricsCollector>,
        client_manager: Arc<lr_clients::ClientManager>,
        config_manager: ConfigManager,
        dedupe: RequestDedupeFlag,
        state: lr_server::state::AppState,
    ) -> Self {
        // Same recorder the MITM proxy uses, so reverse-proxied calls land in
        // the Monitor and the dashboards identically (tagged ReverseProxy).
        let recorder = PassiveInterceptor::new(monitor_store)
            .with_metrics(metrics_collector.clone())
            .with_pricing(Arc::new(CatalogPricing))
            .with_client_names(Arc::new(AppClientNames { client_manager }));
        Self {
            recorder: Arc::new(lr_proxy::active::ActiveInterceptor::new(
                recorder,
                Arc::new(crate::launcher::proxy::AppFirewall {
                    secret_storage: lr_api_keys::keychain_trait::redacted_secret_storage(),
                    config_manager: config_manager.clone(),
                    firewall: state.mcp_gateway.firewall_manager.clone(),
                    model_approvals: state.model_approval_tracker.clone(),
                    metrics: metrics_collector,
                    state,
                }),
            )),
            config_manager,
            dedupe,
            running: Mutex::new(HashMap::new()),
            errors: Mutex::new(HashMap::new()),
            spill: reverse_spill(),
            length_required: reverse_length_required(),
        }
    }

    /// State of one client's listener.
    pub fn state_for(&self, client_id: &str) -> ReverseListenerState {
        let running = self.running.lock();
        match running.get(client_id) {
            Some(l) => ReverseListenerState {
                running: true,
                port: Some(l.port),
                upstream: Some(l.upstream.clone()),
                error: None,
            },
            None => ReverseListenerState {
                running: false,
                port: None,
                upstream: None,
                error: self.errors.lock().get(client_id).cloned(),
            },
        }
    }

    /// Bind and serve a listener for `client`. Replaces any existing listener
    /// for that client. Returns the bound port.
    pub async fn start_client(&self, client: &Client) -> AppResult<u16> {
        let rp = client
            .active_reverse_proxy()
            .ok_or_else(|| AppError::Config("client has no reverse-proxy configuration".into()))?
            .clone();

        // Drop any previous listener first so the port is free to rebind.
        self.stop_client(&client.id);

        let proxy = Arc::new(
            ReverseProxy::new(
                &rp.upstream_url,
                ReverseClient {
                    client_id: client.id.clone(),
                    strategy_id: client.strategy_id.clone(),
                    provider_instance: rp.provider_instance.clone(),
                },
                self.recorder.clone() as Arc<dyn ReverseRecorder>,
            )
            .map_err(|e| AppError::Config(e.to_string()))?
            .with_listen_host(&rp.listen_host)
            .with_dedupe_flag(self.dedupe.0.clone())
            .with_spill(self.spill.clone())
            .with_length_required(self.length_required.clone()),
        );

        let listener = self
            .bind_with_retry(&rp.listen_host, rp.listen_port)
            .await?;
        let bound = listener
            .local_addr()
            .map_err(|e| AppError::Internal(format!("reverse proxy local_addr: {e}")))?
            .port();

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let upstream = proxy.upstream().to_string();
        tokio::spawn(async move {
            proxy
                .serve(listener, async {
                    let _ = rx.await;
                })
                .await;
        });

        self.running.lock().insert(
            client.id.clone(),
            RunningListener {
                port: bound,
                configured_host: rp.listen_host.clone(),
                configured_upstream: rp.upstream_base().to_string(),
                upstream: upstream.clone(),
                shutdown: tx,
            },
        );
        self.errors.lock().remove(&client.id);
        tracing::info!(
            client = %client.name,
            "reverse proxy listening on {}:{bound} → {upstream}",
            rp.listen_host
        );
        Ok(bound)
    }

    /// Bind, retrying briefly while a just-relocated provider releases the port.
    async fn bind_with_retry(&self, host: &str, port: u16) -> AppResult<tokio::net::TcpListener> {
        let mut last: Option<String> = None;
        for attempt in 0..BIND_RETRIES {
            match ReverseProxy::bind(host, port).await {
                Ok(l) => return Ok(l),
                Err(e) => {
                    last = Some(e.to_string());
                    if attempt + 1 < BIND_RETRIES {
                        tokio::time::sleep(std::time::Duration::from_millis(BIND_RETRY_DELAY_MS))
                            .await;
                    }
                }
            }
        }
        Err(AppError::Internal(format!(
            "could not bind {host}:{port} — is the wrapped provider still listening there? ({})",
            last.unwrap_or_default()
        )))
    }

    /// Stop a client's listener if one is running.
    pub fn stop_client(&self, client_id: &str) {
        if let Some(l) = self.running.lock().remove(client_id) {
            let _ = l.shutdown.send(());
            tracing::info!(
                client_id,
                "reverse proxy listener stopped (port {})",
                l.port
            );
        }
    }

    /// Stop the listener of a client whose binding is paused, and forget why
    /// it was not running before.
    pub fn pause_client(&self, client_id: &str) {
        self.stop_client(client_id);
        self.errors.lock().remove(client_id);
    }

    /// Stop every listener.
    pub fn stop_all(&self) {
        let clients: Vec<String> = self.running.lock().keys().cloned().collect();
        for client_id in clients {
            self.stop_client(&client_id);
        }
    }

    /// Record why a client's listener isn't running, for the setup UI.
    fn note_error(&self, client_id: &str, msg: String) {
        self.errors.lock().insert(client_id.to_string(), msg);
    }

    /// Reconcile every listener against the current config: start listeners for
    /// enabled reverse-proxy clients that are not paused, stop the rest, and
    /// restart any whose binding changed.
    pub async fn sync(&self) {
        self.sync_inner(None).await;
    }

    /// Restore provider relocation before taking over the original ports.
    /// Ordinary config reconciliation never restarts provider processes.
    pub async fn restore_at_startup(&self, registry: &lr_providers::registry::ProviderRegistry) {
        self.sync_inner(Some(registry)).await;
    }

    async fn sync_inner(&self, registry: Option<&lr_providers::registry::ProviderRegistry>) {
        let config = self.config_manager.get();

        let wanted: Vec<Client> = config
            .clients
            .iter()
            .filter(|c| c.enabled && c.active_reverse_proxy().is_some_and(|rp| !rp.paused))
            .cloned()
            .collect();
        let wanted_ids: Vec<String> = wanted.iter().map(|c| c.id.clone()).collect();

        // Stop listeners that should no longer exist.
        let stale: Vec<String> = self
            .running
            .lock()
            .keys()
            .filter(|id| !wanted_ids.contains(id))
            .cloned()
            .collect();
        for id in stale {
            self.stop_client(&id);
            self.errors.lock().remove(&id);
        }

        for client in wanted {
            let rp = client
                .active_reverse_proxy()
                .expect("filtered above")
                .clone();
            // Already serving this exact binding? Leave it alone — restarting
            // would drop in-flight requests for no reason.
            let running = self.running.lock().get(&client.id).map(|l| l.serves(&rp));
            if running == Some(true) {
                continue;
            }
            if let Some(registry) = registry {
                if let Some(port) = local_upstream_port(&rp.upstream_url) {
                    if let Some(instance) = reverse_setup::instance_to_move(&config, &client) {
                        if let Err(e) = crate::control::commands_reverse_proxy::retarget_provider(
                            registry,
                            &self.config_manager,
                            &instance,
                            port,
                        )
                        .await
                        {
                            self.note_error(&client.id, e);
                            continue;
                        }
                    }
                    let key = client
                        .template_id
                        .as_deref()
                        .and_then(reverse_setup::provider_key_for_template)
                        .unwrap_or(reverse_setup::CUSTOM_KEY);
                    let plan = reverse_setup::plan_for(key, rp.listen_port, port);
                    if let Err(e) =
                        reverse_setup::restore_at_startup(&plan, rp.listen_port, port).await
                    {
                        tracing::warn!(client = %client.name, "wrapper startup recovery failed: {e}");
                        self.note_error(&client.id, e);
                        continue;
                    }
                }
            }
            if let Err(e) = self.start_client(&client).await {
                tracing::warn!(client = %client.name, "reverse proxy not started: {e}");
                let key = client
                    .template_id
                    .as_deref()
                    .and_then(reverse_setup::provider_key_for_template)
                    .unwrap_or(reverse_setup::CUSTOM_KEY);
                let port = lr_proxy::reverse::parse_http_upstream(&rp.upstream_url)
                    .map_or(0, |(_, port)| port);
                let plan = reverse_setup::plan_for(key, rp.listen_port, port);
                let guidance = if plan.supports_auto() {
                    format!(
                        "Open this wrapper's setup and configure {} again.",
                        plan.provider_label
                    )
                } else {
                    plan.manual_steps.join(" ")
                };
                self.note_error(&client.id, format!("{e}. {guidance}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// The reverse proxy spills into its own directory but spends from the
    /// HTTPS proxy's budget, and its learned providers persist in a file of
    /// their own.
    #[test]
    fn reverse_listeners_share_the_spill_budget_and_persist_learned_providers() {
        let root = tempfile::tempdir().unwrap();
        let reverse = super::reverse_spill_in(root.path());
        let https = crate::launcher::proxy::shared_spill(root.path().join("spill"), "test");
        assert_ne!(reverse.dir(), https.dir());
        assert!(std::sync::Arc::ptr_eq(reverse.budget(), https.budget()));
        assert!(std::sync::Arc::ptr_eq(
            reverse.budget(),
            &crate::launcher::proxy::spill_budget()
        ));

        let hosts = super::reverse_length_required_in(root.path());
        assert!(hosts.learn("127.0.0.1:11435"));
        let file = root.path().join("length_required_providers.json");
        assert!(file.exists());
        assert!(!root.path().join("length_required_hosts.json").exists());
        let reloaded = super::reverse_length_required_in(root.path());
        assert!(reloaded.requires("127.0.0.1:11435"));
        assert!(!reloaded.requires("127.0.0.1:11434"));
    }

    use super::*;

    #[test]
    fn a_listener_serves_only_its_own_binding() {
        let config: ClientReverseProxy = serde_json::from_value(serde_json::json!({
            "listen_host": "0.0.0.0",
            "listen_port": 1234,
            "upstream_url": "http://127.0.0.1:1235/v1/",
            "provider_instance": "LM Studio"
        }))
        .unwrap();
        let listener = RunningListener {
            port: config.listen_port,
            configured_host: config.listen_host.clone(),
            configured_upstream: config.upstream_base().to_string(),
            upstream: "http://127.0.0.1:1235".into(),
            shutdown: tokio::sync::oneshot::channel().0,
        };
        assert!(listener.serves(&config));

        let changed = |change: fn(&mut ClientReverseProxy)| {
            let mut config = config.clone();
            change(&mut config);
            config
        };
        for other in [
            changed(|c| c.listen_host = "127.0.0.1".into()),
            changed(|c| c.listen_port = 1236),
            changed(|c| c.upstream_url = "http://127.0.0.1:1240".into()),
        ] {
            assert!(!listener.serves(&other), "{other:?}");
        }
    }

    /// A service with its files under `root`.
    fn service_in(root: &std::path::Path) -> ReverseProxyService {
        let (firewall, _) = crate::launcher::proxy::secret_policy_tests::fixture(
            root,
            lr_config::LlmMode::ReverseProxy,
            Arc::new(lr_api_keys::MockKeychain::new()),
        );
        ReverseProxyService {
            config_manager: firewall.config_manager.clone(),
            recorder: Arc::new(lr_proxy::active::ActiveInterceptor::new(
                PassiveInterceptor::new(firewall.state.monitor_store.clone()),
                Arc::new(firewall),
            )),
            dedupe: RequestDedupeFlag::new(false),
            running: Default::default(),
            errors: Default::default(),
            spill: None,
            length_required: Default::default(),
        }
    }

    #[tokio::test]
    async fn a_changed_listen_address_restarts_the_listener() {
        let root = tempfile::tempdir().unwrap();
        let service = service_in(root.path());
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let listen_on = |host: &str| {
            let config = serde_json::from_value(serde_json::json!({
                "listen_host": host,
                "listen_port": port,
                "upstream_url": "http://127.0.0.1:9/v1",
            }));
            service
                .config_manager
                .update(|c| c.clients[0].reverse_proxy = Some(config.unwrap()))
                .unwrap();
        };
        let id = service.config_manager.get().clients[0].id.clone();
        let upstream = || service.running.lock()[&id].upstream.clone();

        listen_on("localhost");
        service.sync().await;
        assert_eq!(upstream(), "http://127.0.0.1:9");
        // A mark on this listener, gone once another takes its place.
        service.running.lock().get_mut(&id).unwrap().upstream = "first".into();
        service.sync().await;
        assert_eq!(upstream(), "first");

        listen_on("127.0.0.1");
        service.sync().await;
        assert_eq!(upstream(), "http://127.0.0.1:9");
        service.stop_all();
    }

    #[test]
    fn startup_relocation_is_restricted_to_supported_loopback_addresses() {
        assert_eq!(local_upstream_port("http://127.0.0.1:11435"), Some(11435));
        assert_eq!(local_upstream_port("http://localhost:1235/v1"), Some(1235));
        for url in [
            "http://192.168.1.5:11435",
            "http://127.0.0.2:11435",
            "http://example.com:1235",
            "http://[::1]:11435",
            "https://localhost:1235",
            "localhost:1235",
        ] {
            assert_eq!(local_upstream_port(url), None, "{url}");
        }
    }
}
