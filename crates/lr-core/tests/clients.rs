//! What changing a client does beyond the settings: the config of its app,
//! and approvals its requests wait for.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{call, new_home};
use lr_core::Core;
use lr_mcp::gateway::firewall::FirewallApprovalAction;
use lr_server::state::AppState;
use serde_json::{json, Value};

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The key LocalRouter wrote into Pi's list of MCP servers.
fn key_in_pi() -> Option<String> {
    let file = dirs::home_dir().unwrap().join(".pi/agent/mcp.json");
    let config: Value = serde_json::from_str(&std::fs::read_to_string(file).ok()?).unwrap();
    let header = config["mcpServers"]["localrouter"]["headers"]["Authorization"].as_str()?;
    Some(header.trim_start_matches("Bearer ").to_string())
}

/// A client that keeps Pi configured, and its key.
fn synced_client(core: &Core, name: &str) -> (String, String) {
    let client = json!({
        "name": name, "llmMode": "off", "mcpMode": "gateway", "templateId": "pi",
    });
    let created = call(core, "create_client", client);
    let id = created[1]["id"].as_str().unwrap().to_string();
    call(
        core,
        "toggle_client_sync_config",
        json!({ "clientId": id, "enabled": true }),
    );
    let secret = created[0].as_str().unwrap().to_string();
    assert_eq!(key_in_pi().as_ref(), Some(&secret));
    (id, secret)
}

fn an_app_is_not_left_with_a_dead_key(core: &Core) {
    let (_, first_key) = synced_client(core, "First");
    let (second, _) = synced_client(core, "Second");

    // The other client takes the app over.
    call(core, "delete_client", json!({ "clientId": second }));
    wait_until("the first client's key", || {
        key_in_pi().as_ref() == Some(&first_key)
    });

    // Without another client the entry goes, and the user's own stay.
    let file = dirs::home_dir().unwrap().join(".pi/agent/mcp.json");
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    config["mcpServers"]["mine"] = json!({ "url": "http://127.0.0.1:9" });
    std::fs::write(&file, config.to_string()).unwrap();
    let clients = call(core, "list_clients", json!({}));
    let first = clients.as_array().unwrap().iter();
    let first = first.clone().find(|c| c["name"] == "First").unwrap()["id"].clone();
    call(
        core,
        "set_client_template",
        json!({ "clientId": first, "templateId": null }),
    );
    assert_eq!(key_in_pi(), None);
    let left: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(left["mcpServers"]["mine"]["url"], "http://127.0.0.1:9");

    // A client that never kept the app configured changes nothing in it.
    let unsynced = json!({ "name": "Third", "templateId": "pi" });
    let id = call(core, "create_client", unsynced)[1]["id"].clone();
    std::fs::write(
        &file,
        json!({ "mcpServers": { "localrouter": {
            "url": "http://127.0.0.1:9", "headers": { "Authorization": "Bearer by-hand" },
        } } })
        .to_string(),
    )
    .unwrap();
    call(core, "delete_client", json!({ "clientId": id }));
    assert_eq!(key_in_pi().as_deref(), Some("by-hand"));
}

/// "Allow always" answers the request it was given for, with the arguments
/// the user edited, and is remembered for the next one.
fn an_answer_for_always_reaches_its_own_request(core: &Core) {
    let app = core.handle();
    let state = app.state::<Arc<AppState>>().inner().clone();
    let created = call(core, "create_client", json!({ "name": "Asking" }));
    let id = created[1]["id"].as_str().unwrap().to_string();
    let firewall = state.mcp_gateway.firewall_manager.clone();
    let request = {
        let (id, firewall) = (id.clone(), firewall.clone());
        app.runtime().spawn(async move {
            firewall
                .request_approval(
                    id,
                    "Asking".into(),
                    "files__read".into(),
                    "files-id".into(),
                    "{}".into(),
                    Some(60),
                    Some(json!({ "path": "/a" })),
                )
                .await
        })
    };
    wait_until("the request", || !firewall.list_pending().is_empty());
    let request_id = firewall.list_pending()[0].request_id.clone();
    call(
        core,
        "submit_firewall_approval",
        json!({
            "requestId": request_id, "action": "allow_permanent",
            "editedArguments": r#"{"path":"/b"}"#,
        }),
    );
    let answer = app.runtime().block_on(request).unwrap().unwrap();
    assert_eq!(answer.action, FirewallApprovalAction::AllowPermanent);
    assert_eq!(answer.edited_arguments, Some(json!({ "path": "/b" })));
    let config = app.state::<lr_config::ConfigManager>().get();
    let client = config.clients.iter().find(|c| c.id == id).unwrap();
    assert_eq!(
        client.mcp_permissions.resolve_tool("files-id", "read"),
        lr_config::PermissionState::Allow
    );
}

#[test]
fn changing_a_client_reaches_its_app_and_its_waiting_requests() {
    std::env::remove_var("PI_CODING_AGENT_DIR");
    let _home = new_home(|_| {});
    let core = Core::start(Default::default()).unwrap();
    an_app_is_not_left_with_a_dead_key(&core);
    an_answer_for_always_reaches_its_own_request(&core);
    core.shutdown();
}
