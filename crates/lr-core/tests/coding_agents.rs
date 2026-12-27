//! A supervised coding agent asks the user before it uses a tool.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use common::{call, new_home};
use lr_coding_agents::manager::CodingAgentManager;
use lr_config::{CodingAgentConfig, CodingAgentType, CodingPermissionMode, PermissionState};
use lr_core::Core;
use serde_json::{json, Value};

/// Asks to run a command, prints the answer and exits.
const AGENT: &str = r#"#!/bin/sh
echo '{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"tool-1"}}'
while read -r line; do
  case "$line" in *req-1*) echo "answer: $line"; exit 0;; esac
done
"#;

fn pending(core: &Core) -> Value {
    for _ in 0..200 {
        let state = core.handle().state::<Arc<lr_server::state::AppState>>();
        let pending = state.mcp_gateway.firewall_manager.list_pending();
        if let Some(pending) = pending.first() {
            let id = &pending.request_id;
            return call(
                core,
                "get_firewall_approval_details",
                json!({ "requestId": id }),
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let manager = core.handle().state::<Arc<CodingAgentManager>>();
    let sessions = core.handle().runtime().block_on(async {
        let mut details = Vec::new();
        for session in manager.list_all_sessions().await {
            details.push(manager.get_session_detail(&session.session_id).await);
        }
        details
    });
    panic!("the agent's tool did not ask for approval: {sessions:?}");
}

#[test]
fn a_supervised_agent_asks_and_each_answer_counts_once() {
    let scripts = tempfile::tempdir().unwrap();
    let binary = scripts.path().join("claude");
    std::fs::write(&binary, AGENT).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = new_home(|_| {});
    let settings = home.dir.join("settings.yaml");
    let mut config: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    // The configuration reads this list but never writes it.
    config["coding_agents"]["agents"] = serde_yaml::to_value(vec![CodingAgentConfig {
        agent_type: CodingAgentType::ClaudeCode,
        working_directory: None,
        model_id: None,
        permission_mode: CodingPermissionMode::Supervised,
        env: Default::default(),
        binary_path: Some(binary.display().to_string()),
    }])
    .unwrap();
    std::fs::write(&settings, serde_yaml::to_string(&config).unwrap()).unwrap();
    let core = Core::start(Default::default()).unwrap();
    let app = core.handle();
    let (_, client): (String, Value) =
        serde_json::from_value(call(&core, "create_client", json!({ "name": "Coder" }))).unwrap();
    let client_id = client["id"].as_str().unwrap();
    let manager = app.state::<Arc<CodingAgentManager>>().inner().clone();
    // Without the script, the real agent would be downloaded and started.
    assert_eq!(
        manager.configured_binary_path(CodingAgentType::ClaudeCode),
        Some(binary)
    );

    for (action, behavior) in [("allow_permanent", "deny"), ("allow_once", "allow")] {
        let agent = CodingAgentType::ClaudeCode;
        let session = app
            .runtime()
            .block_on(manager.start_session(agent, client_id, "hello", None, None, None))
            .unwrap()
            .session_id;
        let asked = pending(&core);
        assert_eq!(asked["client_name"], "Coder");
        assert_eq!(asked["tool_name"], "Claude Code: Bash");
        assert_eq!(asked["arguments_preview"], r#"{"command":"ls"}"#);

        // The client's permission for MCP tools says nothing about the tools
        // of the agent.
        let permission = PermissionState::Allow;
        call(
            &core,
            "set_client_mcp_permission",
            json!({ "clientId": client_id, "level": "global", "state": permission }),
        );
        assert_eq!(pending(&core)["request_id"], asked["request_id"]);

        call(
            &core,
            "submit_firewall_approval",
            json!({ "requestId": asked["request_id"], "action": action }),
        );
        let wait = manager.wait_for_non_active(&session, client_id, Duration::from_secs(20), None);
        let output = app.runtime().block_on(wait).unwrap().recent_output;
        assert!(
            output
                .join("\n")
                .contains(&format!(r#""behavior":"{behavior}""#)),
            "{output:?}"
        );
    }
    let clients = call(&core, "list_clients", json!({}));
    assert!(!clients.to_string().contains("_coding_agent_tools"));
    core.shutdown();
}
