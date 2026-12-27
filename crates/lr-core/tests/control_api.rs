//! A UI in another process controls a core through the control API.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{call, free_port, new_home};
use lr_control::{
    probe_certificate, Client, ClientError, EndpointFile, EventOptions, Grant, InvokeError, Target,
    HEARTBEAT_EVENT,
};
use lr_core::api::ControlOptions;
use lr_core::Core;
use serde_json::{json, Value};
use tokio::sync::mpsc;

/// As the desktop app does.
const TRAY: EventOptions = EventOptions {
    tray: true,
    only: &[],
    heartbeat_secs: lr_control::HEARTBEAT_SECS,
};

fn client(url: &str, token: &str, fingerprint: Option<&str>) -> Client {
    Client::new(&Target {
        url: url.into(),
        token: token.into(),
        fingerprint: fingerprint.map(str::to_string),
    })
    .unwrap()
}

async fn ok(client: &Client, command: &str, args: Value) -> Value {
    let result = client.invoke(command, &args).await;
    serde_json::from_str(&result.unwrap_or_else(|e| panic!("{command}: {e:?}"))).unwrap()
}

/// Collect events; the last message is why the stream ended.
fn follow(client: &Client) -> mpsc::UnboundedReceiver<Result<(String, String), ClientError>> {
    let (tx, rx) = mpsc::unbounded_channel();
    let client = client.clone();
    tokio::spawn(async move {
        let events = tx.clone();
        let end = client
            .events(TRAY, move |event| {
                let _ = events.send(Ok((event.event, event.payload.get().to_string())));
            })
            .await;
        let _ = tx.send(Err(end));
    });
    rx
}

async fn next(
    events: &mut mpsc::UnboundedReceiver<Result<(String, String), ClientError>>,
    wanted: &str,
) -> String {
    let find = async {
        loop {
            match events.recv().await.expect("the stream is open") {
                Ok((event, payload)) if event == wanted => return payload,
                Ok(_) => {}
                Err(e) => panic!("the stream ended before {wanted}: {e}"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), find)
        .await
        .unwrap_or_else(|_| panic!("no {wanted}"))
}

#[test]
fn a_ui_in_another_process_controls_the_core() {
    let home = new_home(|_| {});
    let port = free_port();
    let core = Core::start(ControlOptions {
        required: true,
        port: Some(port),
        ..Default::default()
    })
    .unwrap();
    let ui = tokio::runtime::Runtime::new().unwrap();

    let endpoint = EndpointFile::read(&home.dir).unwrap();
    assert_eq!(endpoint.url, format!("http://127.0.0.1:{port}"));
    let local = client(&endpoint.url, &endpoint.token, None);
    ui.block_on(async {
        let info = local.info().await.unwrap();
        assert_eq!(info.version, lr_core::VERSION);
        assert_eq!(info.grants, Grant::ALL);

        // Commands answer as they do in process.
        let mut events = follow(&local);
        next(&mut events, HEARTBEAT_EVENT).await;
        let created = ok(&local, "create_client", json!({ "name": "Elsewhere" })).await;
        assert_eq!(created[1]["name"], "Elsewhere");
        next(&mut events, "clients-changed").await;
        let error = local
            .invoke("delete_client", &json!({ "clientId": "none" }))
            .await
            .unwrap_err();
        let InvokeError::Rejected(json) = error else {
            panic!("{error:?}");
        };
        assert!(serde_json::from_str::<String>(&json).is_ok(), "{json}");
        assert!(matches!(
            local.invoke("no_such_command", &Value::Null).await,
            Err(InvokeError::Client(ClientError::Protocol(_)))
        ));

        // The gateway answers through it, with its own authentication.
        let health = local.gateway(reqwest::Method::GET, "/health").send().await;
        assert_eq!(health.unwrap().status(), 200);
        let models = local.gateway(reqwest::Method::GET, "/v1/models");
        assert_eq!(models.send().await.unwrap().status(), 401);
        let key = ok(&local, "get_internal_test_token", json!({})).await;
        let models = local
            .gateway(reqwest::Method::GET, "/v1/models?x=1")
            .bearer_auth(key.as_str().unwrap());
        assert_eq!(models.send().await.unwrap().status(), 200);
        let mcp = local
            .gateway(reqwest::Method::POST, "/")
            .bearer_auth(key.as_str().unwrap())
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }));
        assert_eq!(mcp.send().await.unwrap().status(), 200);
        // No sign-in is in progress.
        let callback = json!({ "callbackUrl": "http://localhost:1455/callback?code=c&state=s" });
        assert!(local
            .invoke("oauth_relay_callback", &callback)
            .await
            .is_err());
    });

    // A limited token, over the encrypted connection another machine uses.
    let settings = call(&core, "get_control_settings", json!({}));
    assert_eq!(settings["required"], true);
    let fingerprint = settings["fingerprint"].as_str().unwrap().to_string();
    let url = format!("https://127.0.0.1:{port}");
    ui.block_on(async {
        let created = ok(
            &local,
            "create_control_token",
            json!({ "name": "Phone", "grants": ["monitor"] }),
        )
        .await;
        let token = created["token"].as_str().unwrap();
        assert!(!std::fs::read_to_string(home.dir.join("settings.yaml"))
            .unwrap()
            .contains(token));

        // Untrusted: nothing is sent, and the certificate is shown.
        let unpinned = client(&url, token, None);
        assert_eq!(
            unpinned.info().await.unwrap_err(),
            ClientError::UntrustedCertificate {
                fingerprint: fingerprint.clone()
            }
        );
        let presented = probe_certificate(&url, Some(&fingerprint)).await.unwrap();
        assert!(presented.unwrap().trusted);

        let limited = client(&url, token, Some(&fingerprint));
        let info = limited.info().await.unwrap();
        assert_eq!(info.grants, [Grant::Read, Grant::Monitor]);
        assert_eq!(ok(&limited, "list_clients", json!({})).await[0]["name"], "Elsewhere");
        ok(&limited, "replay_list", json!({})).await;
        for command in [
            "create_client",
            "get_config",
            "create_control_token",
            // Seeing recorded requests is not deleting them.
            "replay_delete",
            "replay_save_dataset",
            "clear_monitor_events",
            "clear_response_cache",
        ] {
            assert!(
                matches!(
                    limited.invoke(command, &json!({})).await,
                    Err(InvokeError::Client(ClientError::Forbidden(_)))
                ),
                "{command}"
            );
        }
        // Allowed, unless the arguments ask for more.
        let recipes = json!({ "recipeId": "no-such-engine" });
        assert!(matches!(
            limited.invoke("engine_status", &recipes).await,
            Err(InvokeError::Rejected(_))
        ));
        for (command, args) in [
            ("engine_status", json!({ "recipeId": "x", "binaryPath": "/bin/ls" })),
            ("tray_menu_action", json!({ "id": "toggle_server" })),
        ] {
            assert!(
                matches!(
                    limited.invoke(command, &args).await,
                    Err(InvokeError::Client(ClientError::Forbidden(_)))
                ),
                "{command}"
            );
        }
        let page = json!({ "id": "open_skills_page" });
        ok(&limited, "tray_menu_action", page).await;
        let gateway = limited.gateway(reqwest::Method::GET, "/health");
        assert_eq!(gateway.send().await.unwrap().status(), 403);

        let mut events = follow(&limited);
        next(&mut events, HEARTBEAT_EVENT).await;
        ok(&local, "create_client", json!({ "name": "Second" })).await;
        assert_eq!(next(&mut events, "config-changed").await, "null");
        let settings = ok(&local, "get_control_settings", json!({})).await;
        assert_eq!(settings["tokens"][0]["name"], "Phone");
        assert!(settings["tokens"][0]["last_used_at"].is_string());

        // Revoking it ends the stream and every further request.
        ok(&local, "revoke_control_token", json!({ "id": created["id"] })).await;
        let end = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(Err(end)) = events.recv().await {
                    return end;
                }
            }
        });
        assert!(matches!(end.await.unwrap(), ClientError::Unreachable(_)));
        assert_eq!(limited.info().await.unwrap_err(), ClientError::Unauthorized);

        // Without the right to read keys, a stored one cannot be redirected.
        let created = ok(
            &local,
            "create_control_token",
            json!({ "name": "Models", "grants": ["providers"] }),
        )
        .await;
        let models = client(&url, created["token"].as_str().unwrap(), Some(&fingerprint));
        let provider = |config: Value| {
            json!({ "instanceName": "Mine", "providerType": "openai_compatible", "config": config })
        };
        let first = provider(json!({ "base_url": "http://127.0.0.1:9/v1", "api_key": "k" }));
        ok(&models, "create_provider_instance", first).await;
        let elsewhere = json!({ "base_url": "http://127.0.0.1:8/v1" });
        assert!(matches!(
            models.invoke("update_provider_instance", &provider(elsewhere.clone())).await,
            Err(InvokeError::Client(ClientError::Forbidden(_)))
        ));
        ok(&local, "update_provider_instance", provider(elsewhere)).await;
        // Nor by taking the name it is stored under.
        lr_providers::key_storage::store_provider_key("Kept", "k").unwrap();
        let rename = |name: &str| json!({ "instanceName": "Mine", "newName": name });
        assert!(matches!(
            models.invoke("rename_provider_instance", &rename("Kept")).await,
            Err(InvokeError::Client(ClientError::Forbidden(_)))
        ));
        assert!(matches!(
            models.invoke("rename_provider_instance", &rename("Kept:custom_headers")).await,
            Err(InvokeError::Rejected(_))
        ));
        ok(&models, "rename_provider_instance", rename("Mine too")).await;

        // An open gateway stream ends with its token.
        let everything = json!({ "name": "Desk", "grants": ["configuration", "secrets"] });
        let created = ok(&local, "create_control_token", everything).await;
        let desk = client(&url, created["token"].as_str().unwrap(), Some(&fingerprint));
        let key = ok(&local, "get_internal_test_token", json!({})).await;
        let stream = desk
            .gateway(reqwest::Method::GET, "/")
            .bearer_auth(key.as_str().unwrap())
            .header("accept", "text/event-stream");
        let mut stream = stream.send().await.unwrap();
        assert_eq!(stream.status(), 200);
        stream.chunk().await.unwrap().expect("an MCP event stream begins");
        ok(&local, "revoke_control_token", json!({ "id": created["id"] })).await;
        let ended = async { while let Ok(Some(_)) = stream.chunk().await {} };
        tokio::time::timeout(Duration::from_secs(10), ended).await.unwrap();

        // What the command line decided cannot be changed from a UI.
        let update = |port: u16, enabled: bool| {
            json!({ "enabled": enabled, "hosts": ["127.0.0.1"], "port": port, "tls": "off" })
        };
        for refused in [update(port + 1, true), update(port, false)] {
            assert!(matches!(
                local.invoke("update_control_settings", &refused).await,
                Err(InvokeError::Rejected(_))
            ));
        }
        // Restarting the listener answers over the old connection.
        let settings = ok(&local, "update_control_settings", update(port, true)).await;
        assert_eq!(settings["fingerprint"], Value::Null);
        assert_eq!(settings["urls"], json!([format!("http://127.0.0.1:{port}")]));
        local.info().await.unwrap();
        // The port was the command line's, not a setting.
        let saved = std::fs::read_to_string(home.dir.join("settings.yaml")).unwrap();
        assert!(!saved.contains(&format!("port: {port}")), "{saved}");
    });

    core.shutdown();
    assert_eq!(EndpointFile::read(&home.dir), None);
    ui.block_on(async {
        assert!(matches!(
            local.info().await.unwrap_err(),
            ClientError::Unreachable(_)
        ));
    });

    // Inside the desktop app it is off until the user turns it on.
    let core = Core::start(ControlOptions::default()).unwrap();
    assert_eq!(EndpointFile::read(&home.dir), None);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let settings = json!({
        "enabled": true, "hosts": ["127.0.0.1"], "tls": "self_signed",
        "port": taken.local_addr().unwrap().port(),
    });
    let app = core.handle();
    let refused = app.runtime().block_on(lr_core::dispatch::dispatch(
        app,
        "update_control_settings",
        settings,
    ));
    assert!(refused.unwrap_err().to_string().contains("Cannot listen"));
    let settings = call(&core, "get_control_settings", json!({}));
    assert_eq!(settings["enabled"], false, "{settings}");
    assert_eq!(settings["error"], Value::Null, "{settings}");

    // An address of a network that is not connected does not stop the others.
    let settings = call(
        &core,
        "update_control_settings",
        json!({ "enabled": true, "hosts": ["127.0.0.1", "192.0.2.1"], "tls": "self_signed", "port": free_port() }),
    );
    assert_eq!(settings["waiting"], json!(["192.0.2.1"]), "{settings}");
    assert_eq!(settings["urls"].as_array().unwrap().len(), 1, "{settings}");
    let endpoint = EndpointFile::read(&home.dir).expect("it listens on the other");
    assert!(endpoint.url.starts_with("http://127.0.0.1:"));
    let api = Arc::downgrade(&core.handle().state::<Arc<lr_core::api::ControlApi>>());
    core.shutdown();
    assert!(api.upgrade().is_none());
}
