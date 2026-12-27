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

#[test]
fn a_core_restarts_in_the_same_process_and_keeps_its_directory_exclusive() {
    let home = new_home(|_| {});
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
    core.shutdown();
}
