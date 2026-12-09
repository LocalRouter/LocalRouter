//! The server listens only on its configured port: when that port is taken
//! it fails with a clear error instead of moving to another port, and a
//! later start on a free port succeeds and clears the error.

use std::{sync::Arc, time::Duration};

use localrouter::clients::{ClientManager, TokenStore};
use localrouter::config::{AppConfig, ConfigManager};
use localrouter::mcp::McpServerManager;
use localrouter::monitoring::metrics::MetricsCollector;
use localrouter::monitoring::storage::MetricsDatabase;
use localrouter::providers::registry::ProviderRegistry;
use localrouter::router::{RateLimiterManager, Router};
use lr_server::manager::ServerDependencies;
use lr_server::{ServerBindError, ServerConfig, ServerManager, ServerStatus};

fn deps() -> ServerDependencies {
    let config_path =
        std::env::temp_dir().join(format!("test_port_in_use_{}.yaml", uuid::Uuid::new_v4()));
    let config_manager = Arc::new(ConfigManager::new(AppConfig::default(), config_path));
    let provider_registry = Arc::new(ProviderRegistry::new());
    let metrics_db_path =
        std::env::temp_dir().join(format!("test_port_in_use_{}.db", uuid::Uuid::new_v4()));
    let metrics_collector = Arc::new(MetricsCollector::new(Arc::new(
        MetricsDatabase::new(metrics_db_path).unwrap(),
    )));
    let rate_limiter = Arc::new(RateLimiterManager::new(None));
    let router = Arc::new(Router::new(
        config_manager.clone(),
        provider_registry.clone(),
        rate_limiter.clone(),
        metrics_collector.clone(),
        Arc::new(lr_router::FreeTierManager::new(None)),
    ));
    ServerDependencies {
        router,
        mcp_server_manager: Arc::new(McpServerManager::new()),
        rate_limiter,
        provider_registry,
        config_manager,
        client_manager: Arc::new(ClientManager::new(vec![])),
        token_store: Arc::new(TokenStore::new()),
        metrics_collector,
        health_cache: None,
    }
}

fn config(port: u16) -> ServerConfig {
    ServerConfig {
        host: "127.0.0.1".to_string(),
        additional_hosts: vec![],
        tls: Default::default(),
        port,
        enable_cors: false,
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn taken_port_fails_then_a_free_port_starts() {
    let occupant = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = occupant.local_addr().unwrap().port();
    let manager = ServerManager::new();

    let err = manager
        .start(config(taken), deps())
        .await
        .expect_err("a taken port must not be replaced by another one");
    let bind = err
        .downcast_ref::<ServerBindError>()
        .expect("bind failure is a ServerBindError");
    assert_eq!(bind.port, taken);
    assert!(bind.port_in_use, "{bind:?}");
    assert!(bind.message.contains(&format!("Port {taken}")), "{bind}");
    assert_eq!(manager.get_status(), ServerStatus::Stopped);
    assert_eq!(manager.get_actual_port(), None);
    assert!(manager.get_state().is_none());
    assert!(
        manager.get_built_state().is_some(),
        "state stays available to wire into while the port is taken"
    );
    assert_eq!(manager.get_start_error(), Some(bind.message.clone()));

    // Choosing another port starts the same state there and clears the error.
    let port = free_port();
    manager
        .start(config(port), deps())
        .await
        .expect("free port starts");
    assert_eq!(manager.get_status(), ServerStatus::Running);
    assert_eq!(manager.get_actual_port(), Some(port));
    assert_eq!(manager.get_start_error(), None);
    let health = reqwest::get(format!("http://127.0.0.1:{port}/health"))
        .await
        .expect("server answers on the chosen port");
    assert!(health.status().is_success());

    manager.stop().await;
    drop(occupant);
}

#[tokio::test]
async fn additional_listener_shares_port_and_is_removed_on_restart() {
    let manager = ServerManager::new();
    let mut selection = config(0);
    selection.additional_hosts.push("::1".to_string());
    manager.start(selection, deps()).await.unwrap();
    let port = manager.get_actual_port().unwrap();
    let ipv4 = format!("http://127.0.0.1:{port}");
    let ipv6 = format!("http://[::1]:{port}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for base_url in [&ipv4, &ipv6] {
        let health = http.get(format!("{base_url}/health")).send().await.unwrap();
        assert_eq!(health.status(), reqwest::StatusCode::OK);
        let models = http
            .get(format!("{base_url}/v1/models"))
            .send()
            .await
            .unwrap();
        assert_eq!(models.status(), reqwest::StatusCode::UNAUTHORIZED);
    }

    manager.start(config(port), deps()).await.unwrap();
    let health = http.get(format!("{ipv4}/health")).send().await.unwrap();
    assert_eq!(health.status(), reqwest::StatusCode::OK);
    assert!(tokio::net::TcpStream::connect(("::1", port)).await.is_err());
    manager.stop().await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err());
}

#[tokio::test]
async fn failed_additional_bind_releases_the_primary_socket() {
    let occupant = std::net::TcpListener::bind("[::1]:0").unwrap();
    let port = occupant.local_addr().unwrap().port();
    let manager = ServerManager::new();
    let mut selection = config(port);
    selection.additional_hosts.push("::1".to_string());
    let err = manager.start(selection, deps()).await.unwrap_err();
    let bind = err.downcast_ref::<ServerBindError>().unwrap();
    assert_eq!(bind.host, "::1");
    assert!(bind.port_in_use);
    assert_eq!(manager.get_status(), ServerStatus::Stopped);
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err());
    manager.start(config(port), deps()).await.unwrap();
    manager.stop().await;
}

#[tokio::test]
async fn gateway_recovers_when_the_configured_port_becomes_available() {
    let occupant = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
    let port = occupant.local_addr().unwrap().port();
    let manager = Arc::new(ServerManager::new());
    let mut selection = config(port);
    selection.additional_hosts.push("::1".to_string());
    manager
        .start_with_retry(selection, deps())
        .await
        .unwrap_err();
    assert!(manager.get_start_error().unwrap().contains("::1"));
    let health_cache = manager.get_built_state().unwrap().health_cache;
    let failed = health_cache.get();
    assert!(!failed.server_running);
    assert_eq!(failed.server_error, manager.get_start_error());
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err());

    drop(occupant);
    tokio::time::timeout(Duration::from_secs(10), async {
        while manager.get_status() != ServerStatus::Running {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("gateway should recover without another start request");

    assert_eq!(manager.get_actual_port(), Some(port));
    assert_eq!(manager.get_start_error(), None);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for host in ["127.0.0.1", "[::1]"] {
        let health = http
            .get(format!("http://{host}:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), reqwest::StatusCode::OK);
    }
    let recovered = health_cache.get();
    assert!(recovered.server_running);
    assert_eq!(recovered.server_port, Some(port));
    assert_eq!(recovered.server_error, None);
    manager.stop().await;
}

#[tokio::test]
async fn stop_and_new_start_cancel_pending_retries() {
    let occupant = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = occupant.local_addr().unwrap().port();
    let stopped = Arc::new(ServerManager::new());
    let restarted = Arc::new(ServerManager::new());
    for manager in [&stopped, &restarted] {
        manager
            .start_with_retry(config(port), deps())
            .await
            .unwrap_err();
    }
    stopped.stop().await;
    restarted.start_with_retry(config(0), deps()).await.unwrap();
    let new_port = restarted.get_actual_port().unwrap();

    drop(occupant);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(stopped.get_status(), ServerStatus::Stopped);
    assert_eq!(stopped.get_start_error(), None);
    assert_eq!(restarted.get_actual_port(), Some(new_port));
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err());
    restarted.stop().await;
}

#[tokio::test]
async fn https_and_http_share_the_same_port_with_explicit_remote_plaintext() {
    let remote = if_addrs::get_if_addrs()
        .unwrap()
        .into_iter()
        .find(|iface| !iface.is_loopback() && iface.ip().is_ipv4())
        .expect("this test needs a non-loopback IPv4 interface")
        .ip()
        .to_string();
    let directory = tempfile::tempdir().unwrap();
    let mut selection = config(0);
    selection.additional_hosts.push(remote.clone());
    selection.tls = lr_server::generate_gateway_certificate(
        directory.path(),
        vec![remote.clone()],
        Some(remote.clone()),
    )
    .unwrap();
    let lr_config::GatewayTlsConfig::Pem {
        trust_certificate_path: Some(ca),
        ..
    } = &selection.tls
    else {
        panic!("generated HTTPS should provide a CA");
    };
    let ca = reqwest::Certificate::from_pem(&std::fs::read(ca).unwrap()).unwrap();
    let http = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(ca)
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();

    let manager = ServerManager::new();
    manager.start(selection.clone(), deps()).await.unwrap();
    let port = manager.get_actual_port().unwrap();
    let local_http = format!("http://127.0.0.1:{port}");
    let remote_http = format!("http://{remote}:{port}");
    let remote_https = format!("https://{remote}:{port}");
    // A connection withholding its initial bytes must not block later ones.
    let idle = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    for address in [&local_http, &remote_https] {
        let response = http.get(format!("{address}/health")).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "{address}");
    }
    let unrelated_hostname = http
        .get(format!("{remote_https}/health"))
        .header(reqwest::header::HOST, "unconfigured.example")
        .send()
        .await
        .unwrap();
    assert_eq!(unrelated_hostname.status(), reqwest::StatusCode::FORBIDDEN);
    let protected = http
        .get(format!("{remote_https}/mcp/localrouter"))
        .send()
        .await
        .unwrap();
    assert_eq!(protected.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(http
        .get(format!("{remote_http}/health"))
        .send()
        .await
        .is_err());

    selection.port = port;
    if let lr_config::GatewayTlsConfig::Pem {
        allow_remote_http, ..
    } = &mut selection.tls
    {
        *allow_remote_http = true;
    }
    manager.start(selection, deps()).await.unwrap();
    drop(idle);
    for address in [&local_http, &remote_http, &remote_https] {
        let response = http.get(format!("{address}/health")).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    }
    manager.stop().await;
}
