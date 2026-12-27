//! A core can be stopped and started again in one process, which is what
//! switching the desktop app between its built-in and a remote server does.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{call, new_home};
use lr_core::{Core, StartError};
use lr_events::RecordingSink;
use serde_json::json;

fn health(port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    answer.starts_with("HTTP/1.1 200")
}

fn guardrails_follow_their_provider(core: &Core) {
    let state = core.handle().state::<Arc<lr_server::state::AppState>>();
    let models = |expected: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let engine = state.safety_engine.read().clone().unwrap();
            if engine.model_count() == expected {
                return engine;
            }
            assert!(Instant::now() < deadline, "not {expected} safety models");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let before = models(1);
    call(
        core,
        "rename_provider_instance",
        json!({ "instanceName": "Guard", "newName": "Renamed" }),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while Arc::ptr_eq(&before, &state.safety_engine.read().clone().unwrap()) {
        assert!(Instant::now() < deadline, "the engine is still the old one");
        std::thread::sleep(Duration::from_millis(20));
    }
    models(1);
    call(
        core,
        "set_provider_enabled",
        json!({ "instanceName": "Renamed", "enabled": false }),
    );
    models(0);
}

#[test]
fn a_core_restarts_in_the_same_process_and_keeps_its_directory_exclusive() {
    let home = new_home(|config| {
        let guarded = json!({
            "providers": [{
                "name": "Guard",
                "provider_type": "ollama",
                "enabled": true,
                "provider_config": { "base_url": "http://127.0.0.1:1", "api_key": "k" },
            }],
            "guardrails": { "safety_models": [{
                "id": "guard",
                "label": "Guard",
                "model_type": "llama_guard",
                "provider_id": "Guard",
                "model_name": "m",
            }] },
        });
        let guarded: lr_config::AppConfig = serde_json::from_value(guarded).unwrap();
        config.providers = guarded.providers;
        config.guardrails = guarded.guardrails;
    });
    let gateway = home.gateway;

    let core = Core::start(Default::default()).unwrap();
    assert!(health(gateway));
    let sink = RecordingSink::new();
    core.handle().attach_sink(sink.clone());
    let (_, created): (String, serde_json::Value) =
        serde_json::from_value(call(&core, "create_client", json!({ "name": "Lifecycle" })))
            .unwrap();
    assert_eq!(created["name"], "Lifecycle");
    assert!(!sink.named("clients-changed").is_empty());

    let watch = lr_core::control::tray::watch_tray(core.handle());
    let menu = call(&core, "get_tray_menu", json!({ "updateAvailable": false }));
    assert!(menu.to_string().contains("Lifecycle"), "{menu}");
    let presentation = call(
        &core,
        "get_tray_presentation",
        json!({ "options": {
            "platform": { "os": "macos", "default_layout": "extended" },
            "dark_mode": false, "menu_bar_dark": false, "update_available": true,
        }}),
    );
    assert_eq!(presentation["template"], true);
    drop(watch);

    let mut compression = call(&core, "get_compression_config", json!({}));
    compression["enabled"] = json!(true);
    call(
        &core,
        "update_compression_config",
        json!({ "configJson": compression.to_string() }),
    );

    // The directory belongs to this core.
    let started = Instant::now();
    assert!(matches!(
        Core::start(Default::default()),
        Err(StartError::AlreadyRunning(_))
    ));
    assert!(started.elapsed() < Duration::from_secs(20));

    let state = Arc::downgrade(&*core.handle().state::<Arc<lr_server::state::AppState>>());
    core.shutdown();
    assert!(!health(gateway), "the gateway port is released");
    assert!(state.upgrade().is_none(), "a stopped core is freed");

    let core = Core::start(Default::default()).unwrap();
    assert!(health(gateway));
    let clients = call(&core, "list_clients", json!({}));
    assert_eq!(clients[0]["name"], "Lifecycle");
    let state = core.handle().state::<Arc<lr_server::state::AppState>>();
    assert!(
        state.compression_service.read().is_some(),
        "prompt compression is on again"
    );
    assert!(lr_usage::global().is_some_and(|tracker| Arc::ptr_eq(
        &tracker,
        &core.handle().state::<Arc<lr_usage::UsageTracker>>()
    )));
    guardrails_follow_their_provider(&core);
    core.shutdown();

    // Neither statistics nor sign-ins are worth not starting.
    for name in ["metrics.db", "oauth_credentials.json"] {
        std::fs::write(home.dir.join(name), [0x5a; 8192]).unwrap();
    }
    let core = Core::start(Default::default()).unwrap();
    assert!(health(gateway));
    core.shutdown();

    // Settings are: without them it would be another gateway.
    let settings = home.dir.join("settings.yaml");
    let damaged = b"providers:\n- name: Later\n  provider_type: not_known_yet\n";
    for entry in std::fs::read_dir(&home.dir).unwrap() {
        let path = entry.unwrap().path();
        if path.to_string_lossy().contains("settings.yaml") {
            std::fs::write(path, damaged).unwrap();
        }
    }
    let Err(StartError::Failed(error)) = Core::start(Default::default()) else {
        panic!("started without its settings");
    };
    assert!(format!("{error:#}").contains("settings.yaml"), "{error:#}");
    assert_eq!(std::fs::read(settings).unwrap(), damaged);
}
