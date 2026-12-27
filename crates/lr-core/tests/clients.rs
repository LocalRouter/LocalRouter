//! What changing a client does beyond the settings: the config of its app,
//! and approvals its requests wait for.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{call, new_home};
use lr_core::Core;
use lr_mcp::gateway::firewall::{FirewallApprovalAction, FirewallApprovalResponse};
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

/// Aider has one OpenAI key. LocalRouter's goes with its client, one the
/// user entered since does not.
fn only_its_own_key_is_removed(core: &Core) {
    let file = dirs::home_dir().unwrap().join(".aider.conf.yml");
    let read =
        || -> Value { serde_yaml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap() };
    for own_key in [None, Some("sk-mine")] {
        std::fs::write(&file, "dark-mode: true\n").unwrap();
        let client = json!({ "name": "Aider", "templateId": "aider" });
        let id = call(core, "create_client", client)[1]["id"].clone();
        call(
            core,
            "toggle_client_sync_config",
            json!({ "clientId": id, "enabled": true }),
        );
        let mut config = read();
        assert!(config["openai-api-key"]
            .as_str()
            .unwrap()
            .starts_with("lr-"));
        if let Some(key) = own_key {
            config["openai-api-key"] = json!(key);
            config["openai-api-base"] = json!("http://127.0.0.1:9");
            std::fs::write(&file, serde_yaml::to_string(&config).unwrap()).unwrap();
        }
        call(core, "delete_client", json!({ "clientId": id }));
        let left = read();
        assert_eq!(left["dark-mode"], true);
        assert_eq!(left["openai-api-key"].as_str(), own_key);
        assert_eq!(left["openai-api-base"].is_string(), own_key.is_some());
    }
}

/// "Allow always" answers the request it was given for, with the arguments
/// the user edited, and is remembered for the next one. "Disable client"
/// denies it and ends the client's tokens.
fn an_answer_reaches_its_own_request(core: &Core) {
    let app = core.handle();
    let created = call(core, "create_client", json!({ "name": "Asking" }));
    let id = created[1]["id"].as_str().unwrap().to_string();
    let answer = answered(
        core,
        &id,
        json!({ "action": "allow_permanent", "editedArguments": r#"{"path":"/b"}"# }),
    );
    assert_eq!(answer.action, FirewallApprovalAction::AllowPermanent);
    assert_eq!(answer.edited_arguments, Some(json!({ "path": "/b" })));
    let config = app.state::<lr_config::ConfigManager>().get();
    let client = config.clients.iter().find(|c| c.id == id).unwrap();
    assert_eq!(
        client.mcp_permissions.resolve_tool("files-id", "read"),
        lr_config::PermissionState::Allow
    );

    let tokens = app.state::<Arc<lr_clients::TokenStore>>();
    let (token, _) = tokens.generate_token(id.clone()).unwrap();
    let answer = answered(core, &id, json!({ "action": "disable_client" }));
    assert_eq!(answer.action, FirewallApprovalAction::Deny);
    let config = app.state::<lr_config::ConfigManager>().get();
    assert!(!config.clients.iter().find(|c| c.id == id).unwrap().enabled);
    assert_eq!(tokens.verify_token(&token), None);
}

/// What a waiting tool call of the client gets when the user answers it so.
fn answered(core: &Core, id: &str, mut args: Value) -> FirewallApprovalResponse {
    let app = core.handle();
    let state = app.state::<Arc<AppState>>().inner().clone();
    let id = id.to_string();
    let firewall = state.mcp_gateway.firewall_manager.clone();
    let request = {
        let firewall = firewall.clone();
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
    args["requestId"] = json!(firewall.list_pending()[0].request_id);
    call(core, "submit_firewall_approval", args);
    app.runtime().block_on(request).unwrap().unwrap()
}

#[test]
fn changing_a_client_reaches_its_app_and_its_waiting_requests() {
    std::env::remove_var("PI_CODING_AGENT_DIR");
    let _home = new_home(|_| {});
    let core = Core::start(Default::default()).unwrap();
    an_app_is_not_left_with_a_dead_key(&core);
    only_its_own_key_is_removed(&core);
    an_answer_reaches_its_own_request(&core);
    core.shutdown();
}
