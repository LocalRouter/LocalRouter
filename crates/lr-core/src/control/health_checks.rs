use std::{sync::atomic::Ordering, time::Duration};

use futures::{stream, StreamExt};
use lr_config::{HealthCheckConfig, HealthCheckMode};
use lr_mcp::manager::HealthStatus as McpHealthStatus;
use lr_providers::health_cache::{HealthProbeState, HealthTarget, ItemHealth, ItemHealthStatus};
use lr_server::state::AppState;
use tokio::time::{Instant, MissedTickBehavior};

const CHECK_CONCURRENCY: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    Scheduled,
    Explicit,
    CredentialsChanged,
}

fn failing(status: ItemHealthStatus) -> bool {
    matches!(
        status,
        ItemHealthStatus::Unhealthy | ItemHealthStatus::Degraded
    )
}

fn retry_delay(config: &HealthCheckConfig, multiplier: u32, failures: u32) -> Duration {
    let interval = Duration::from_secs(config.recovery_interval_secs.max(15));
    let base = if multiplier > 1 {
        interval.max(Duration::from_secs(config.interval_secs).saturating_mul(multiplier))
    } else {
        interval
    };
    let maximum = base.max(Duration::from_secs(300));
    base.saturating_mul(1 << failures.saturating_sub(1).min(5))
        .min(maximum)
}

fn scheduled_due(
    previous: Option<ItemHealthStatus>,
    probe: &HealthProbeState,
    config: &HealthCheckConfig,
    periodic: bool,
    multiplier: u32,
    now: Instant,
) -> bool {
    let delay = match previous {
        None | Some(ItemHealthStatus::Pending | ItemHealthStatus::Disabled) => Duration::ZERO,
        Some(status) if failing(status) => {
            retry_delay(config, multiplier, probe.consecutive_failures)
        }
        Some(_) if periodic => {
            Duration::from_secs(config.interval_secs.max(1)).saturating_mul(multiplier)
        }
        Some(_) => return false,
    };
    probe
        .last_finished
        .is_none_or(|last| now.duration_since(last) >= delay)
}

fn finish_probe(probe: &mut HealthProbeState, status: ItemHealthStatus) {
    probe.last_finished = Some(Instant::now());
    if failing(status) {
        probe.consecutive_failures = probe.consecutive_failures.saturating_add(1);
    } else {
        probe.consecutive_failures = 0;
    }
}

pub(super) async fn check(
    state: &AppState,
    target: HealthTarget,
    reason: Check,
) -> Option<ItemHealth> {
    let requested_at = Instant::now();
    let slot = state.health_cache.probe_state(&target);
    let mut probe = match reason {
        Check::Scheduled => slot.try_lock().ok()?,
        _ => slot.lock().await,
    };
    if reason == Check::Explicit && probe.last_finished.is_some_and(|last| last >= requested_at) {
        return state.health_cache.item_health(&target);
    }

    let previous = state
        .health_cache
        .item_health(&target)
        .map(|health| health.status);
    let config = state.config_manager.get().health_check.clone();
    let periodic = config.mode == HealthCheckMode::Periodic
        && state
            .health_cache
            .periodic_enabled_flag()
            .load(Ordering::Relaxed);
    let due = |multiplier| {
        reason != Check::Scheduled
            || scheduled_due(
                previous,
                &probe,
                &config,
                periodic,
                multiplier,
                requested_at,
            )
    };

    let health = match &target {
        HealthTarget::Provider(name) => {
            let provider = state.provider_registry.get_provider(name)?;
            if !due(provider.health_check_interval_multiplier().max(1)) {
                return None;
            }
            let health = tokio::time::timeout(
                Duration::from_secs(config.timeout_secs),
                provider.health_check(),
            )
            .await;
            // An edit or disable may have replaced this provider during the probe.
            let current = state.provider_registry.get_provider(name)?;
            if !std::sync::Arc::ptr_eq(&provider, &current) {
                return None;
            }
            let health = match health {
                Ok(health) => match health.status {
                    lr_providers::HealthStatus::Healthy => {
                        ItemHealth::healthy(name.clone(), health.latency_ms)
                    }
                    lr_providers::HealthStatus::Degraded => ItemHealth::degraded(
                        name.clone(),
                        health.latency_ms,
                        health.error_message.unwrap_or_else(|| "Degraded".into()),
                    ),
                    lr_providers::HealthStatus::Unhealthy => ItemHealth::unhealthy(
                        name.clone(),
                        health.error_message.unwrap_or_else(|| "Unhealthy".into()),
                    ),
                },
                Err(_) => ItemHealth::unhealthy(
                    name.clone(),
                    format!("Health check timeout ({}s)", config.timeout_secs),
                ),
            };
            state.health_cache.update_provider(name, health.clone());
            health
        }
        HealthTarget::McpServer(id) => {
            let before = state
                .mcp_server_manager
                .get_config(id)
                .filter(|config| config.enabled)?;
            if !due(1) {
                return None;
            }
            let health = state.mcp_server_manager.get_server_health(id).await;
            let current = state.mcp_server_manager.get_config(id)?;
            if !current.enabled || !before.same_connection(&current) {
                return None;
            }
            let health = match health.status {
                McpHealthStatus::Ready => ItemHealth::ready(current.name),
                McpHealthStatus::Healthy => ItemHealth::healthy(current.name, health.latency_ms),
                McpHealthStatus::Unhealthy | McpHealthStatus::Unknown => ItemHealth::unhealthy(
                    current.name,
                    health.error.unwrap_or_else(|| "Unhealthy".into()),
                ),
            };
            state.health_cache.update_mcp_server(id, health.clone());
            health
        }
    };

    if reason == Check::CredentialsChanged {
        probe.consecutive_failures = 0;
    }
    finish_probe(&mut probe, health.status);
    drop(probe);

    // An isolated probe can see recovery before any downstream request.
    if let HealthTarget::McpServer(id) = target {
        if !failing(health.status) && (reason != Check::Scheduled || previous.is_some_and(failing))
        {
            state.mcp_gateway.retry_backend_for_open_sessions(&id).await;
        }
    }
    Some(health)
}

fn targets(state: &AppState) -> impl Iterator<Item = HealthTarget> {
    let providers = state
        .provider_registry
        .list_providers()
        .into_iter()
        .filter(|provider| provider.enabled)
        .map(|provider| HealthTarget::Provider(provider.instance_name));
    let servers = state
        .mcp_server_manager
        .list_configs()
        .into_iter()
        .filter(|server| server.enabled)
        .map(|server| HealthTarget::McpServer(server.id));
    providers.chain(servers)
}

pub(super) async fn refresh_all(state: &AppState, reason: Check) {
    stream::iter(targets(state))
        .for_each_concurrent(CHECK_CONCURRENCY, |target| async move {
            check(state, target, reason).await;
        })
        .await;
    if reason != Check::Scheduled {
        state.health_cache.mark_refresh();
    }
}

pub(super) async fn provider_signed_in(state: &AppState, oauth_id: &str) {
    let provider_type = match oauth_id {
        "openai-codex" => "openai-chatgpt-plus",
        "github-copilot" => "github-copilot",
        _ => return,
    };
    let names = state
        .provider_registry
        .list_providers()
        .into_iter()
        .filter(|provider| provider.enabled && provider.provider_type == provider_type)
        .map(|provider| HealthTarget::Provider(provider.instance_name));
    stream::iter(names)
        .for_each_concurrent(CHECK_CONCURRENCY, |target| async move {
            check(state, target, Check::CredentialsChanged).await;
        })
        .await;
}

pub async fn run(state: AppState) {
    let config = state.config_manager.get().health_check.clone();
    state
        .health_cache
        .set_periodic_enabled(config.periodic_enabled);
    let wake = state.health_cache.recovery_notify();
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = interval.tick() => {},
            _ = wake.notified() => {},
        }
        refresh_all(&state, Check::Scheduled).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_mcp_health_is_rechecked_without_client_traffic() {
        use serde_json::json;
        use std::sync::Arc;
        use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let config = lr_config::McpServerConfig {
            id: "mcp-health-fixture".into(),
            name: "MCP health fixture".into(),
            transport: lr_config::McpTransportType::HttpSse,
            transport_config: lr_config::McpTransportConfig::HttpSse {
                url: server.uri(),
                headers: Default::default(),
            },
            auth_config: None,
            discovered_oauth: None,
            oauth_config: None,
            enabled: true,
            created_at: chrono::Utc::now(),
            capability_snapshot: None,
        };
        let directory = tempfile::tempdir().unwrap();
        let config_manager = Arc::new(lr_config::ConfigManager::new(
            lr_config::AppConfig::default(),
            directory.path().join("settings.yaml"),
        ));
        let providers = Arc::new(lr_providers::registry::ProviderRegistry::new());
        let rate_limiter = Arc::new(lr_router::RateLimiterManager::new(None));
        let metrics = Arc::new(lr_monitoring::metrics::MetricsCollector::new(Arc::new(
            lr_monitoring::storage::MetricsDatabase::new(directory.path().join("metrics.db"))
                .unwrap(),
        )));
        let router = Arc::new(lr_router::Router::new(
            config_manager.clone(),
            providers.clone(),
            rate_limiter.clone(),
            metrics.clone(),
            Arc::new(lr_router::FreeTierManager::new(None)),
        ));
        let manager = Arc::new(lr_mcp::McpServerManager::new_for_test());
        manager.add_config(config.clone());
        let state = AppState::new(
            router,
            rate_limiter,
            providers,
            config_manager,
            Arc::new(lr_clients::ClientManager::new(vec![])),
            Arc::new(lr_clients::TokenStore::new()),
            metrics,
            None,
        )
        .with_mcp(manager.clone());
        let target = HealthTarget::McpServer(config.id.clone());

        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(405))
            .mount(&server)
            .await;
        Mock::given(matchers::method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        assert_eq!(
            check(&state, target.clone(), Check::Scheduled)
                .await
                .unwrap()
                .status,
            ItemHealthStatus::Unhealthy
        );
        let requests = server.received_requests().await.unwrap().len();
        assert!(check(&state, target.clone(), Check::Scheduled)
            .await
            .is_none());
        assert_eq!(server.received_requests().await.unwrap().len(), requests);

        server.reset().await;
        Mock::given(matchers::method("GET"))
            .respond_with(ResponseTemplate::new(405))
            .mount(&server)
            .await;
        for (method, result) in [
            (
                "initialize",
                json!({"protocolVersion":"2025-11-25", "capabilities":{"tools":{}}, "serverInfo":{"name":"fixture","version":"1"}}),
            ),
            ("tools/list", json!({"tools":[]})),
        ] {
            Mock::given(matchers::body_partial_json(json!({ "method": method })))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "jsonrpc":"2.0", "id":1, "result":result })),
                )
                .mount(&server)
                .await;
        }
        let slot = state.health_cache.probe_state(&target);
        slot.lock().await.last_finished = Some(Instant::now() - Duration::from_secs(30));
        refresh_all(&state, Check::Scheduled).await;
        assert_eq!(
            state.health_cache.item_health(&target).unwrap().status,
            ItemHealthStatus::Ready
        );
        assert_eq!(slot.lock().await.consecutive_failures, 0);

        // Signing in should check again even with a fresh health result.
        let requests = server.received_requests().await.unwrap().len();
        assert!(check(&state, target.clone(), Check::CredentialsChanged)
            .await
            .is_some());
        let requests_after_sign_in = server.received_requests().await.unwrap().len();
        assert!(requests_after_sign_in > requests);

        manager.add_config(lr_config::McpServerConfig {
            enabled: false,
            ..config
        });
        assert!(check(&state, target, Check::CredentialsChanged)
            .await
            .is_none());
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            requests_after_sign_in
        );
    }

    #[test]
    fn failure_rechecks_back_off_without_changing_with_runtime_error_reports() {
        let config = HealthCheckConfig::default();
        let start = Instant::now();
        let unhealthy = Some(ItemHealthStatus::Unhealthy);
        let delays = [30, 60, 120, 240, 300, 300];
        for (failures, secs) in (1..).zip(delays) {
            let probe = HealthProbeState {
                last_finished: Some(start),
                consecutive_failures: failures,
            };
            assert!(!scheduled_due(
                unhealthy,
                &probe,
                &config,
                false,
                1,
                start + Duration::from_secs(secs - 1)
            ));
            assert!(scheduled_due(
                unhealthy,
                &probe,
                &config,
                false,
                1,
                start + Duration::from_secs(secs)
            ));
        }
    }

    #[test]
    fn provider_multiplier_applies_to_periodic_and_recovery_checks() {
        let config = HealthCheckConfig::default();
        let start = Instant::now();
        let probe = HealthProbeState {
            last_finished: Some(start),
            consecutive_failures: 4,
        };
        for status in [ItemHealthStatus::Healthy, ItemHealthStatus::Degraded] {
            assert!(!scheduled_due(
                Some(status),
                &probe,
                &config,
                true,
                6,
                start + Duration::from_secs(3599)
            ));
            assert!(scheduled_due(
                Some(status),
                &probe,
                &config,
                true,
                6,
                start + Duration::from_secs(3600)
            ));
        }
    }

    #[test]
    fn recovery_runs_without_periodic_checks_and_a_success_resets_backoff() {
        let config = HealthCheckConfig::default();
        let mut probe = HealthProbeState {
            last_finished: None,
            consecutive_failures: 5,
        };
        finish_probe(&mut probe, ItemHealthStatus::Ready);
        let start = probe.last_finished.unwrap();
        assert_eq!(probe.consecutive_failures, 0);
        assert!(!scheduled_due(
            Some(ItemHealthStatus::Ready),
            &probe,
            &config,
            false,
            1,
            start + Duration::from_secs(7200)
        ));
        assert!(scheduled_due(
            Some(ItemHealthStatus::Unhealthy),
            &probe,
            &config,
            false,
            1,
            start + Duration::from_secs(30)
        ));
        assert!(scheduled_due(
            Some(ItemHealthStatus::Pending),
            &probe,
            &config,
            false,
            1,
            start
        ));
    }
}
