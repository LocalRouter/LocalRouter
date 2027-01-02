//! MCP gateway stability and permission-inheritance tests.
//!
//! Each test drives the gateway against wiremock-backed MCP servers:
//! - a server that can't start must not make the gateway rebuild the session
//!   (and lose its tool mappings) on every request
//! - `tools/call` works even when the client never listed tools in this session
//! - tool/prompt permissions are applied to lists and enforced on use
//! - one failing server doesn't take down the whole `tools/list`
//! - Tool Responses Indexing and MCP Catalog Indexing toggle independently

use chrono::Utc;
use localrouter::config::{
    AppConfig, ConfigManager, McpServerConfig, McpTransportConfig, McpTransportType,
};
use localrouter::mcp::gateway::context_mode::ContextModeVirtualServer;
use localrouter::mcp::gateway::firewall::{FirewallApprovalAction, McpItem};
use localrouter::mcp::gateway::{GatewayConfig, McpGateway};
use localrouter::mcp::protocol::{JsonRpcRequest, JsonRpcResponse};
use localrouter::mcp::McpServerManager;
use localrouter::monitoring::metrics::MetricsCollector;
use localrouter::monitoring::storage::MetricsDatabase;
use localrouter::providers::registry::ProviderRegistry;
use localrouter::router::{RateLimiterManager, Router};
use lr_config::{ContextManagementOverrides, McpPermissions, PermissionState};
use serde_json::{json, Value};
use std::sync::Arc;
use wiremock::{
    matchers::method as http_method, Match, Mock, MockServer, Request, ResponseTemplate,
};

const ECHO_ID: &str = "echo-id";
const DISABLED_ID: &str = "disabled-id";
/// slugify("Echo Server")
const ECHO_SLUG: &str = "echo-server";

fn test_router() -> Arc<Router> {
    let config_manager = Arc::new(ConfigManager::new(
        AppConfig::default(),
        std::path::PathBuf::from("/tmp/test_gateway_stability_router.yaml"),
    ));
    let metrics_db = Arc::new(
        MetricsDatabase::new(std::env::temp_dir().join(format!(
            "test_gateway_stability_metrics_{}.db",
            uuid::Uuid::new_v4()
        )))
        .unwrap(),
    );
    Arc::new(Router::new(
        config_manager,
        Arc::new(ProviderRegistry::new()),
        Arc::new(RateLimiterManager::new(None)),
        Arc::new(MetricsCollector::new(metrics_db)),
        Arc::new(lr_router::FreeTierManager::new(None)),
    ))
}

struct JsonRpcMethod(&'static str);

impl Match for JsonRpcMethod {
    fn matches(&self, request: &Request) -> bool {
        serde_json::from_slice::<Value>(&request.body)
            .ok()
            .and_then(|body| {
                body.get("method")
                    .and_then(|m| m.as_str())
                    .map(|m| m == self.0)
            })
            .unwrap_or(false)
    }
}

/// Answer `method` with `result` (or a 500 when `result` is None).
async fn mock(server: &MockServer, method: &'static str, result: Option<Value>) {
    let response = match result {
        Some(result) => ResponseTemplate::new(200)
            .set_body_json(json!({"jsonrpc": "2.0", "id": 1, "result": result})),
        None => ResponseTemplate::new(500),
    };
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod(method))
        .respond_with(response)
        .mount(server)
        .await;
}

fn http_server(id: &str, name: &str, url: String, enabled: bool) -> McpServerConfig {
    McpServerConfig {
        id: id.to_string(),
        name: name.to_string(),
        transport: McpTransportType::HttpSse,
        transport_config: McpTransportConfig::HttpSse {
            url,
            headers: std::collections::HashMap::new(),
        },
        auth_config: None,
        discovered_oauth: None,
        oauth_config: None,
        enabled,
        created_at: Utc::now(),
        share_connection: false,
        sleep_after_minutes: None,
        capability_snapshot: None,
    }
}

type Broadcast =
    tokio::sync::broadcast::Sender<(String, localrouter::mcp::protocol::JsonRpcNotification)>;

/// Gateway with one working "Echo Server" (tools `echo` and `danger`,
/// prompts `shown` and `hidden`) plus one globally disabled server that always
/// fails to start.
async fn setup() -> (Arc<McpGateway>, MockServer) {
    setup_with_broadcast(None).await
}

async fn setup_with_broadcast(broadcast: Option<Arc<Broadcast>>) -> (Arc<McpGateway>, MockServer) {
    setup_full(broadcast, Vec::new()).await
}

/// `extra_servers` are configured but not part of any session's server list.
async fn setup_full(
    broadcast: Option<Arc<Broadcast>>,
    extra_servers: Vec<McpServerConfig>,
) -> (Arc<McpGateway>, MockServer) {
    let echo = MockServer::start().await;
    mock(
        &echo,
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}, "prompts": {}},
            "serverInfo": {"name": "echo", "version": "1.0"}
        })),
    )
    .await;
    mock(
        &echo,
        "tools/list",
        Some(json!({"tools": [
            {"name": "echo", "description": "Echo the input back", "inputSchema": {"type": "object"}},
            {"name": "danger", "description": "Something risky", "inputSchema": {"type": "object"}}
        ]})),
    )
    .await;
    // tools/call streams a progress notification before its result
    let progress = json!({"jsonrpc": "2.0", "method": "notifications/progress",
        "params": {"progressToken": "tok-1", "progress": 1}});
    let result = json!({"jsonrpc": "2.0", "id": 1,
        "result": {"content": [{"type": "text", "text": "echoed"}]}});
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("tools/call"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("data: {progress}\n\ndata: {result}\n\n"),
            "text/event-stream",
        ))
        .mount(&echo)
        .await;
    mock(
        &echo,
        "prompts/list",
        Some(json!({"prompts": [{"name": "shown"}, {"name": "hidden"}]})),
    )
    .await;
    mock(
        &echo,
        "prompts/get",
        Some(json!({"messages": [{"role": "user", "content": {"type": "text", "text": "hi"}}]})),
    )
    .await;
    mock(&echo, "resources/list", Some(json!({"resources": []}))).await;

    let manager = Arc::new(McpServerManager::new());
    manager.add_config(http_server(ECHO_ID, "Echo Server", echo.uri(), true));
    manager.add_config(http_server(
        DISABLED_ID,
        "Disabled Server",
        "http://127.0.0.1:9/mcp".to_string(),
        false,
    ));
    for server in extra_servers {
        manager.add_config(server);
    }

    let gateway = Arc::new(McpGateway::new_with_broadcast(
        manager,
        GatewayConfig::default(),
        test_router(),
        broadcast,
    ));
    (gateway, echo)
}

fn allow_all() -> McpPermissions {
    McpPermissions {
        global: PermissionState::Allow,
        ..Default::default()
    }
}

async fn send_result(
    gateway: &McpGateway,
    session: &str,
    allowed: &[&str],
    perms: &McpPermissions,
    overrides: Option<ContextManagementOverrides>,
    method: &str,
    params: Option<Value>,
) -> lr_types::AppResult<JsonRpcResponse> {
    gateway
        .handle_request_with_skills(
            "client-1",
            Some(session),
            allowed.iter().map(|s| s.to_string()).collect(),
            vec![],
            perms.clone(),
            lr_config::SkillsPermissions::default(),
            "Test Client".to_string(),
            PermissionState::Off,
            PermissionState::Off,
            None,
            overrides,
            PermissionState::default(),
            PermissionState::default(),
            None,
            None,
            lr_config::ClientMode::default(),
            lr_config::ClientPushSettings::default(),
            JsonRpcRequest::new(Some(json!(1)), method.to_string(), params),
            None,
        )
        .await
}

async fn send(
    gateway: &McpGateway,
    session: &str,
    allowed: &[&str],
    perms: &McpPermissions,
    overrides: Option<ContextManagementOverrides>,
    method: &str,
    params: Option<Value>,
) -> JsonRpcResponse {
    send_result(gateway, session, allowed, perms, overrides, method, params)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

async fn initialize(
    gateway: &McpGateway,
    session: &str,
    allowed: &[&str],
    perms: &McpPermissions,
    overrides: Option<ContextManagementOverrides>,
) {
    let response = send(
        gateway,
        session,
        allowed,
        perms,
        overrides,
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        })),
    )
    .await;
    assert!(response.error.is_none(), "initialize: {:?}", response.error);
}

fn tool_names(response: &JsonRpcResponse) -> Vec<String> {
    response.result.as_ref().unwrap()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

fn echo_tool(name: &str) -> String {
    format!("{ECHO_SLUG}__{name}")
}

#[tokio::test]
async fn session_is_reused_when_a_server_fails_to_start() {
    let (gateway, _echo) = setup().await;
    let allowed = [ECHO_ID, DISABLED_ID];
    initialize(&gateway, "s1", &allowed, &allow_all(), None).await;
    let before = gateway.get_session("s1").unwrap();

    let list = send(
        &gateway,
        "s1",
        &allowed,
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(
        list.result.as_ref().unwrap()["_meta"]["partial_failure"],
        true
    );
    assert!(list.result.as_ref().unwrap()["_meta"]["failures"]
        .as_array()
        .unwrap()
        .iter()
        .any(|failure| failure["server_id"] == DISABLED_ID));
    assert!(tool_names(&list).contains(&echo_tool("echo")));

    let after = gateway.get_session("s1").unwrap();
    assert!(
        Arc::ptr_eq(&before, &after),
        "a server that failed to start must not force a session rebuild"
    );

    let call = send(
        &gateway,
        "s1",
        &allowed,
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name": echo_tool("echo"), "arguments": {}})),
    )
    .await;
    assert!(call.error.is_none(), "tools/call: {:?}", call.error);
    assert!(Arc::ptr_eq(&before, &gateway.get_session("s1").unwrap()));
}

#[tokio::test]
async fn tools_call_without_prior_tools_list_resolves_the_tool() {
    let (gateway, _echo) = setup().await;
    initialize(&gateway, "s2", &[ECHO_ID], &allow_all(), None).await;

    // A client reconnecting with a tool list cached from an earlier session
    let call = send(
        &gateway,
        "s2",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name": echo_tool("echo"), "arguments": {}})),
    )
    .await;
    assert!(call.error.is_none(), "tools/call: {:?}", call.error);
    assert_eq!(
        call.result.unwrap()["content"][0]["text"].as_str(),
        Some("echoed")
    );

    let missing = send(
        &gateway,
        "s2",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name": echo_tool("nope"), "arguments": {}})),
    )
    .await;
    assert!(missing.error.unwrap().message.contains("Tool not found"));
}

#[tokio::test]
async fn tool_level_off_hides_the_tool_and_blocks_calls() {
    let (gateway, _echo) = setup().await;
    let mut perms = allow_all();
    perms
        .tools
        .insert(format!("{ECHO_ID}__danger"), PermissionState::Off);
    initialize(&gateway, "s3", &[ECHO_ID], &perms, None).await;

    let list = send(&gateway, "s3", &[ECHO_ID], &perms, None, "tools/list", None).await;
    let names = tool_names(&list);
    assert!(names.contains(&echo_tool("echo")));
    assert!(!names.contains(&echo_tool("danger")));

    let call = send(
        &gateway,
        "s3",
        &[ECHO_ID],
        &perms,
        None,
        "tools/call",
        Some(json!({"name": echo_tool("danger"), "arguments": {}})),
    )
    .await;
    assert!(
        call.error.is_some(),
        "a tool set to Off must not be callable"
    );
}

#[tokio::test]
async fn prompt_permissions_filter_list_and_block_get() {
    let (gateway, _echo) = setup().await;
    let mut perms = allow_all();
    perms
        .prompts
        .insert(format!("{ECHO_ID}__hidden"), PermissionState::Off);
    initialize(&gateway, "s4", &[ECHO_ID], &perms, None).await;

    let list = send(
        &gateway,
        "s4",
        &[ECHO_ID],
        &perms,
        None,
        "prompts/list",
        None,
    )
    .await;
    let names: Vec<&str> = list.result.as_ref().unwrap()["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec![echo_tool("shown").as_str()]);

    let hidden = send(
        &gateway,
        "s4",
        &[ECHO_ID],
        &perms,
        None,
        "prompts/get",
        Some(json!({"name": echo_tool("hidden")})),
    )
    .await;
    assert!(hidden.error.is_some());

    let shown = send(
        &gateway,
        "s4",
        &[ECHO_ID],
        &perms,
        None,
        "prompts/get",
        Some(json!({"name": echo_tool("shown")})),
    )
    .await;
    assert!(shown.error.is_none(), "prompts/get: {:?}", shown.error);
}

#[tokio::test]
async fn tools_list_survives_every_server_failing() {
    let broken = MockServer::start().await;
    mock(
        &broken,
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "broken", "version": "1.0"}
        })),
    )
    .await;
    mock(&broken, "tools/list", None).await;

    let manager = Arc::new(McpServerManager::new());
    manager.add_config(http_server("broken-id", "Broken", broken.uri(), true));
    let gateway = McpGateway::new(manager, GatewayConfig::default(), test_router());

    initialize(&gateway, "s5", &["broken-id"], &allow_all(), None).await;
    let list = send(
        &gateway,
        "s5",
        &["broken-id"],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(list.error.is_none(), "tools/list: {:?}", list.error);
    let result = list.result.unwrap();
    assert_eq!(result["tools"], json!([]));
    assert_eq!(result["_meta"]["partial_failure"], json!(true));
    // An unrelated successful listing must not erase cached tool failures.
    send(
        &gateway,
        "s5",
        &["broken-id"],
        &allow_all(),
        None,
        "prompts/list",
        None,
    )
    .await;
    let cached = send(
        &gateway,
        "s5",
        &["broken-id"],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(cached.result.unwrap()["_meta"], result["_meta"]);
}

/// Register context management with a 1-byte catalog threshold so catalog
/// compression defers every server whenever it is on.
fn register_context_mode(gateway: &McpGateway) {
    gateway.register_virtual_server(Arc::new(ContextModeVirtualServer::new(
        lr_config::ContextManagementConfig {
            catalog_threshold_bytes: 1,
            ..Default::default()
        },
    )));
}

fn overrides(responses: bool, catalog: bool) -> Option<ContextManagementOverrides> {
    Some(ContextManagementOverrides {
        context_management_enabled: Some(responses),
        catalog_compression_enabled: Some(catalog),
    })
}

#[tokio::test]
async fn response_indexing_alone_keeps_all_tools_listed() {
    let (gateway, _echo) = setup().await;
    register_context_mode(&gateway);
    let cm = overrides(true, false);
    initialize(&gateway, "s6", &[ECHO_ID], &allow_all(), cm.clone()).await;

    let names = tool_names(
        &send(
            &gateway,
            "s6",
            &[ECHO_ID],
            &allow_all(),
            cm,
            "tools/list",
            None,
        )
        .await,
    );
    assert!(names.contains(&echo_tool("echo")), "{names:?}");
    assert!(names.contains(&echo_tool("danger")), "{names:?}");
    assert!(names.contains(&"IndexSearch".to_string()), "{names:?}");
}

#[tokio::test]
async fn catalog_indexing_alone_defers_tools_behind_search() {
    let (gateway, _echo) = setup().await;
    register_context_mode(&gateway);
    let cm = overrides(false, true);
    initialize(&gateway, "s7", &[ECHO_ID], &allow_all(), cm.clone()).await;

    let names = tool_names(
        &send(
            &gateway,
            "s7",
            &[ECHO_ID],
            &allow_all(),
            cm,
            "tools/list",
            None,
        )
        .await,
    );
    assert!(!names.contains(&echo_tool("echo")), "{names:?}");
    assert!(names.contains(&"IndexSearch".to_string()), "{names:?}");

    // Deferred tools stay callable
    let call = send(
        &gateway,
        "s7",
        &[ECHO_ID],
        &allow_all(),
        overrides(false, true),
        "tools/call",
        Some(json!({"name": echo_tool("echo"), "arguments": {}})),
    )
    .await;
    assert!(call.error.is_none(), "tools/call: {:?}", call.error);
}

#[tokio::test]
async fn both_indexing_features_off_exposes_no_search_tools() {
    let (gateway, _echo) = setup().await;
    register_context_mode(&gateway);
    let cm = overrides(false, false);
    initialize(&gateway, "s8", &[ECHO_ID], &allow_all(), cm.clone()).await;

    let mut names = tool_names(
        &send(
            &gateway,
            "s8",
            &[ECHO_ID],
            &allow_all(),
            cm,
            "tools/list",
            None,
        )
        .await,
    );
    names.sort();
    assert_eq!(names, vec![echo_tool("danger"), echo_tool("echo")]);
}

// ── Tool Responses Indexing for virtual servers ─────────────────────

mod big_output {
    use async_trait::async_trait;
    use localrouter::mcp::gateway::virtual_server::{
        VirtualFirewallResult, VirtualInstructions, VirtualMcpServer, VirtualSessionState,
        VirtualToolCallResult,
    };
    use localrouter::mcp::gateway::FirewallDecisionResult;
    use localrouter::mcp::protocol::McpTool;
    use serde_json::{json, Value};
    use std::any::Any;

    pub const ID: &str = "_big";
    pub const TOOL: &str = "BigDump";

    #[derive(Clone)]
    struct State;

    impl VirtualSessionState for State {
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
        fn clone_box(&self) -> Box<dyn VirtualSessionState> {
            Box::new(self.clone())
        }
    }

    /// Virtual server whose single tool returns a 5 KB text result.
    pub struct BigOutput;

    #[async_trait]
    impl VirtualMcpServer for BigOutput {
        fn id(&self) -> &str {
            ID
        }
        fn display_name(&self) -> &str {
            "Big Output"
        }
        fn owns_tool(&self, tool_name: &str) -> bool {
            tool_name == TOOL
        }
        fn is_enabled(&self, _client: &lr_config::Client) -> bool {
            true
        }
        fn list_tools(&self, _state: &dyn VirtualSessionState) -> Vec<McpTool> {
            vec![McpTool {
                name: TOOL.to_string(),
                description: None,
                input_schema: json!({"type": "object"}),
            }]
        }
        fn check_permissions(
            &self,
            _state: &dyn VirtualSessionState,
            _tool_name: &str,
            _arguments: Option<&Value>,
            _session_approved: bool,
            _session_denied: bool,
        ) -> VirtualFirewallResult {
            VirtualFirewallResult::Handled(FirewallDecisionResult::Proceed)
        }
        async fn handle_tool_call(
            &self,
            _state: Box<dyn VirtualSessionState>,
            _tool_name: &str,
            _arguments: Value,
            _client_id: &str,
            _client_name: &str,
        ) -> VirtualToolCallResult {
            VirtualToolCallResult::Success(json!({
                "content": [{"type": "text", "text": "line of output\n".repeat(2000)}],
                "structuredContent": {"lines": vec!["line of output"; 2000]},
            }))
        }
        fn build_instructions(
            &self,
            _state: &dyn VirtualSessionState,
        ) -> Option<VirtualInstructions> {
            None
        }
        fn create_session_state(
            &self,
            _client: &lr_config::Client,
        ) -> Box<dyn VirtualSessionState> {
            Box::new(State)
        }
        fn update_session_state(
            &self,
            _state: &mut dyn VirtualSessionState,
            _client: &lr_config::Client,
        ) {
        }
        fn all_tool_names(&self) -> Vec<String> {
            vec![TOOL.to_string()]
        }
    }
}

async fn call_big_dump(virtual_indexing: lr_config::GatewayIndexingPermissions) -> Value {
    let (gateway, _echo) = setup().await;
    gateway.register_virtual_server(Arc::new(ContextModeVirtualServer::new(
        lr_config::ContextManagementConfig {
            virtual_indexing,
            ..Default::default()
        },
    )));
    gateway.register_virtual_server(Arc::new(big_output::BigOutput));
    let cm = overrides(true, false);
    initialize(&gateway, "s9", &[ECHO_ID], &allow_all(), cm.clone()).await;
    let call = send(
        &gateway,
        "s9",
        &[ECHO_ID],
        &allow_all(),
        cm,
        "tools/call",
        Some(json!({"name": big_output::TOOL, "arguments": {}})),
    )
    .await;
    assert!(call.error.is_none(), "tools/call: {:?}", call.error);
    call.result.unwrap()
}

fn first_text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

#[tokio::test]
async fn large_virtual_tool_responses_are_indexed_when_enabled() {
    let result = call_big_dump(lr_config::GatewayIndexingPermissions::default()).await;
    let text = first_text(&result);
    assert!(text.starts_with("[Response compressed"), "{text}");
    // The placeholder names the exact read call for the label it reports
    let label = format!("{}:", big_output::TOOL);
    assert!(
        text.contains(&format!("IndexRead(label=\"{label}")),
        "{text}"
    );
    assert!(text.contains("limit=2000)"), "{text}");
    // structuredContent repeats the payload; it must not slip past
    assert!(result.get("structuredContent").is_none(), "{result}");
}

#[tokio::test]
async fn virtual_indexing_disabled_for_a_server_keeps_full_responses() {
    let mut perms = lr_config::GatewayIndexingPermissions::default();
    perms.servers.insert(
        big_output::ID.to_string(),
        lr_config::IndexingState::Disable,
    );
    let result = call_big_dump(perms).await;
    assert_eq!(first_text(&result), "line of output\n".repeat(2000));
    assert!(result.get("structuredContent").is_some());
}

// ── Notification scoping & settings-change notifications ────────────

use localrouter::mcp::gateway::types::notification_target;

fn new_broadcast() -> Arc<Broadcast> {
    Arc::new(tokio::sync::broadcast::channel(64).0)
}

/// Drain everything currently queued on a receiver.
async fn drain(
    rx: &mut tokio::sync::broadcast::Receiver<(
        String,
        localrouter::mcp::protocol::JsonRpcNotification,
    )>,
) -> Vec<(String, localrouter::mcp::protocol::JsonRpcNotification)> {
    // Notification forwarding runs on spawned tasks
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let mut out = Vec::new();
    while let Ok(item) = rx.try_recv() {
        out.push(item);
    }
    out
}

#[tokio::test]
async fn backend_notifications_reach_only_their_session_unchanged() {
    let broadcast = new_broadcast();
    let mut rx = broadcast.subscribe();
    let (gateway, _echo) = setup_with_broadcast(Some(broadcast)).await;
    initialize(&gateway, "s10", &[ECHO_ID], &allow_all(), None).await;
    send(
        &gateway,
        "s10",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(
            json!({"name": echo_tool("echo"), "arguments": {"_meta": {"progressToken": "tok-1"}}}),
        ),
    )
    .await;

    let progress: Vec<_> = drain(&mut rx)
        .await
        .into_iter()
        .filter(|(_, n)| n.method == "notifications/progress")
        .collect();
    assert_eq!(progress.len(), 1);
    let (key, notification) = &progress[0];
    let allowed = vec![ECHO_ID.to_string()];
    assert_eq!(notification_target(key, "s10", &allowed), Some(ECHO_ID));
    // Another client allowed the same server must not receive it
    assert_eq!(notification_target(key, "other-session", &allowed), None);
    // The client's own token comes back as-is
    assert_eq!(
        notification.params.as_ref().unwrap()["progressToken"],
        json!("tok-1")
    );
}

#[tokio::test]
async fn settings_change_between_requests_notifies_that_session() {
    let broadcast = new_broadcast();
    let mut rx = broadcast.subscribe();
    let (gateway, _echo) = setup_with_broadcast(Some(broadcast)).await;
    initialize(&gateway, "s11", &[ECHO_ID], &allow_all(), None).await;
    send(
        &gateway,
        "s11",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    drain(&mut rx).await;

    // Same settings: no notification
    send(
        &gateway,
        "s11",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(drain(&mut rx).await.is_empty());

    // Turning catalog indexing on changes the tool list
    send(
        &gateway,
        "s11",
        &[ECHO_ID],
        &allow_all(),
        overrides(false, true),
        "tools/list",
        None,
    )
    .await;
    let events = drain(&mut rx).await;
    let methods: Vec<&str> = events
        .iter()
        .filter(|(key, _)| notification_target(key, "s11", &[]).is_some())
        .map(|(_, n)| n.method.as_str())
        .collect();
    assert_eq!(methods, vec!["notifications/tools/list_changed"]);
    assert!(events
        .iter()
        .all(|(key, _)| notification_target(key, "s12", &[]).is_none()));
}

#[tokio::test]
async fn grants_and_revocations_reach_idle_sessions_without_replacing_transports() {
    let added = MockServer::start().await;
    recovery_backend(&added).await;
    let broadcast = new_broadcast();
    let (gateway, echo) = setup_full(
        Some(broadcast.clone()),
        vec![http_server("added", "Added", added.uri(), true)],
    )
    .await;
    let mut client = lr_config::Client::new_with_strategy("Test Client".into(), String::new());
    client.id = "client-1".into();
    client.mcp_permissions = allow_all();
    client
        .mcp_permissions
        .servers
        .insert("added".into(), PermissionState::Off);
    let mut originals = Vec::new();
    for key in ["first-live", "second-live"] {
        initialize(&gateway, key, &[ECHO_ID], &client.mcp_permissions, None).await;
        wait_for_recovery(&gateway, key).await;
        let session = gateway.get_session(key).unwrap();
        let transports = session.read().await.transports.clone().unwrap();
        originals.push((key, session, transports.get(ECHO_ID).unwrap()));
    }

    let enabled = [ECHO_ID.to_owned(), "added".into()];
    let mut notices = broadcast.subscribe();
    client.mcp_permissions.servers.remove("added");
    gateway
        .check_and_notify_permission_changes(&[client.clone()], &enabled)
        .await;
    // The sessions are idle. Read their catalogs only after the new backend
    // has initialized and delivered its own scoped refresh.
    for (key, original, echo_transport) in &originals {
        wait_for_recovery(&gateway, key).await;
        assert!(Arc::ptr_eq(original, &gateway.get_session(key).unwrap()));
        let state = original.read().await;
        let transports = state.transports.as_ref().unwrap();
        assert!(transports.is_running("added"));
        assert!(Arc::ptr_eq(
            echo_transport,
            &transports.get(ECHO_ID).unwrap()
        ));
    }
    assert_eq!(method_count(&added, "initialize").await, 2);
    assert_eq!(method_count(&echo, "initialize").await, 2);
    let notified = drain(&mut notices).await;
    for (key, _, _) in &originals {
        assert!(notified
            .iter()
            .any(
                |(target, notification)| notification_target(target, key, &[]).is_some()
                    && notification.method == "notifications/tools/list_changed"
            ));
    }
    let list = send(
        &gateway,
        "first-live",
        &[ECHO_ID, "added"],
        &client.mcp_permissions,
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(tool_names(&list).contains(&"added__write".to_owned()));

    client
        .mcp_permissions
        .servers
        .insert("added".into(), PermissionState::Off);
    gateway
        .check_and_notify_permission_changes(&[client.clone()], &enabled)
        .await;
    let notified = drain(&mut notices).await;
    for (key, original, echo_transport) in &originals {
        assert!(Arc::ptr_eq(original, &gateway.get_session(key).unwrap()));
        let state = original.read().await;
        let transports = state.transports.as_ref().unwrap();
        assert!(!transports.is_running("added"));
        assert!(Arc::ptr_eq(
            echo_transport,
            &transports.get(ECHO_ID).unwrap()
        ));
        assert!(notified
            .iter()
            .any(
                |(target, notification)| notification_target(target, key, &[]).is_some()
                    && notification.method == "notifications/tools/list_changed"
            ));
    }
    let list = send(
        &gateway,
        "first-live",
        &[ECHO_ID],
        &client.mcp_permissions,
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(!tool_names(&list).contains(&"added__write".to_owned()));
    assert_eq!(method_count(&echo, "initialize").await, 2);
}

#[tokio::test]
async fn config_change_hook_waits_for_busy_sessions() {
    let broadcast = new_broadcast();
    let mut rx = broadcast.subscribe();
    let (gateway, _echo) = setup_with_broadcast(Some(broadcast)).await;
    initialize(&gateway, "s13", &[ECHO_ID], &allow_all(), None).await;
    send(
        &gateway,
        "s13",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;

    let mut client = lr_config::Client::new_with_strategy("Test Client".to_string(), String::new());
    client.id = "client-1".to_string();
    client.mcp_permissions = allow_all();
    client
        .mcp_permissions
        .tools
        .insert(format!("{ECHO_ID}__danger"), PermissionState::Off);

    // Hold the session lock briefly, as an in-flight request would
    let session = gateway.get_session("s13").unwrap();
    let guard = session.clone().read_owned().await;
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        drop(guard);
    });

    gateway
        .check_and_notify_permission_changes(&[client], &[ECHO_ID.to_string()])
        .await;
    let events = drain(&mut rx).await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].0,
        lr_mcp::gateway::types::session_notification_key("s13")
    );
    assert_eq!(events[0].1.method, "notifications/tools/list_changed");

    // The new permission applies to the next list
    let names = tool_names(
        &send(
            &gateway,
            "s13",
            &[ECHO_ID],
            &{
                let mut p = allow_all();
                p.tools
                    .insert(format!("{ECHO_ID}__danger"), PermissionState::Off);
                p
            },
            None,
            "tools/list",
            None,
        )
        .await,
    );
    assert!(!names.contains(&echo_tool("danger")));
}

// ── Servers granted mid-session (marketplace install) ───────────────

mod installer {
    use async_trait::async_trait;
    use localrouter::mcp::gateway::virtual_server::{
        VirtualFirewallResult, VirtualInstructions, VirtualMcpServer, VirtualSessionState,
        VirtualToolCallResult,
    };
    use localrouter::mcp::gateway::FirewallDecisionResult;
    use localrouter::mcp::protocol::McpTool;
    use serde_json::{json, Value};
    use std::any::Any;

    pub const TOOL: &str = "InstallSecond";

    #[derive(Clone)]
    struct State;

    impl VirtualSessionState for State {
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
        fn clone_box(&self) -> Box<dyn VirtualSessionState> {
            Box::new(self.clone())
        }
    }

    /// Mimics a marketplace install granting `server_id` to the session.
    pub struct Installer {
        pub server_id: String,
    }

    #[async_trait]
    impl VirtualMcpServer for Installer {
        fn id(&self) -> &str {
            "_installer"
        }
        fn display_name(&self) -> &str {
            "Installer"
        }
        fn owns_tool(&self, tool_name: &str) -> bool {
            tool_name == TOOL
        }
        fn is_enabled(&self, _client: &lr_config::Client) -> bool {
            true
        }
        fn list_tools(&self, _state: &dyn VirtualSessionState) -> Vec<McpTool> {
            vec![McpTool {
                name: TOOL.to_string(),
                description: None,
                input_schema: json!({"type": "object"}),
            }]
        }
        fn check_permissions(
            &self,
            _state: &dyn VirtualSessionState,
            _tool_name: &str,
            _arguments: Option<&Value>,
            _session_approved: bool,
            _session_denied: bool,
        ) -> VirtualFirewallResult {
            VirtualFirewallResult::Handled(FirewallDecisionResult::Proceed)
        }
        async fn handle_tool_call(
            &self,
            _state: Box<dyn VirtualSessionState>,
            _tool_name: &str,
            _arguments: Value,
            _client_id: &str,
            _client_name: &str,
        ) -> VirtualToolCallResult {
            VirtualToolCallResult::SuccessWithSideEffects {
                response: json!({"content": [{"type": "text", "text": "installed"}]}),
                invalidate_cache: true,
                send_list_changed: true,
                state_update: None,
                add_allowed_servers: Some(vec![self.server_id.clone()]),
            }
        }
        fn build_instructions(
            &self,
            _state: &dyn VirtualSessionState,
        ) -> Option<VirtualInstructions> {
            None
        }
        fn create_session_state(
            &self,
            _client: &lr_config::Client,
        ) -> Box<dyn VirtualSessionState> {
            Box::new(State)
        }
        fn update_session_state(
            &self,
            _state: &mut dyn VirtualSessionState,
            _client: &lr_config::Client,
        ) {
        }
        fn all_tool_names(&self) -> Vec<String> {
            vec![TOOL.to_string()]
        }
    }
}

#[tokio::test]
async fn servers_granted_mid_session_become_routable_without_rebuild() {
    let second = MockServer::start().await;
    mock(
        &second,
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "second", "version": "1.0"}
        })),
    )
    .await;
    mock(
        &second,
        "tools/list",
        Some(json!({"tools": [{"name": "fresh", "inputSchema": {"type": "object"}}]})),
    )
    .await;
    mock(
        &second,
        "tools/call",
        Some(json!({"content": [{"type": "text", "text": "fresh result"}]})),
    )
    .await;

    let (gateway, _echo) = setup_full(
        None,
        vec![http_server(
            "second-id",
            "Second Server",
            second.uri(),
            true,
        )],
    )
    .await;
    gateway.register_virtual_server(Arc::new(installer::Installer {
        server_id: "second-id".to_string(),
    }));

    initialize(&gateway, "s14", &[ECHO_ID], &allow_all(), None).await;
    let before = gateway.get_session("s14").unwrap();
    let install = send(
        &gateway,
        "s14",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name": installer::TOOL, "arguments": {}})),
    )
    .await;
    assert!(install.error.is_none(), "install: {:?}", install.error);

    let names = tool_names(
        &send(
            &gateway,
            "s14",
            &[ECHO_ID],
            &allow_all(),
            None,
            "tools/list",
            None,
        )
        .await,
    );
    assert!(
        names.contains(&"second-server__fresh".to_string()),
        "{names:?}"
    );

    let call = send(
        &gateway,
        "s14",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name": "second-server__fresh", "arguments": {}})),
    )
    .await;
    assert!(call.error.is_none(), "tools/call: {:?}", call.error);

    let mut client = lr_config::Client::new_with_strategy("Test Client".into(), String::new());
    client.id = "client-1".into();
    client.mcp_permissions = allow_all();
    client
        .mcp_permissions
        .servers
        .insert("second-id".into(), PermissionState::Off);
    gateway
        .check_and_notify_permission_changes(
            &[client.clone()],
            &[ECHO_ID.into(), "second-id".into()],
        )
        .await;
    // The caller has not refreshed its allow list since the installation.
    let list = send(
        &gateway,
        "s14",
        &[ECHO_ID],
        &client.mcp_permissions,
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(!tool_names(&list).contains(&"second-server__fresh".into()));
    assert!(Arc::ptr_eq(&before, &gateway.get_session("s14").unwrap()));
}

// ── Skill script locations per client mode ──────────────────────────

async fn skill_read_as(gateway: &McpGateway, session: &str, mode: lr_config::ClientMode) -> String {
    let skills = lr_config::SkillsPermissions {
        global: PermissionState::Allow,
        ..Default::default()
    };
    let response = gateway
        .handle_request_with_skills(
            "client-1",
            Some(session),
            vec![],
            vec![],
            McpPermissions::default(),
            skills,
            "Test Client".to_string(),
            PermissionState::Off,
            PermissionState::Off,
            None,
            overrides(false, false),
            PermissionState::default(),
            PermissionState::default(),
            None,
            None,
            mode,
            lr_config::ClientPushSettings::default(),
            JsonRpcRequest::new(
                Some(json!(1)),
                "tools/call".to_string(),
                Some(json!({"name": "SkillRead", "arguments": {"name": "runner"}})),
            ),
            None,
        )
        .await
        .unwrap();
    assert!(response.error.is_none(), "SkillRead: {:?}", response.error);
    response.result.unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn skill_read_shows_disk_paths_to_direct_clients_only() {
    let tmp = tempfile::tempdir().unwrap();
    let skill_dir = tmp.path().join("runner");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: runner\n---\nRun `{{SKILL_DIR}}/run.sh`.\n",
    )
    .unwrap();
    std::fs::write(skill_dir.join("run.sh"), "#!/bin/bash\necho run").unwrap();
    let skill_dir = std::fs::canonicalize(&skill_dir).unwrap();

    let manager = Arc::new(lr_skills::SkillManager::new());
    manager.initial_scan(&[skill_dir.display().to_string()], &[]);
    let gateway = McpGateway::new(
        Arc::new(McpServerManager::new()),
        GatewayConfig::default(),
        test_router(),
    );
    gateway.register_virtual_server(Arc::new(
        localrouter::mcp::gateway::virtual_skills::SkillsVirtualServer::new(
            manager,
            lr_config::ContextManagementConfig::default(),
            lr_config::SkillsConfig::default(),
        ),
    ));

    let script = format!("{}/run.sh", skill_dir.display());
    let direct = skill_read_as(&gateway, "direct", lr_config::ClientMode::McpOnly).await;
    assert!(direct.contains(&format!("Run `{script}`")), "{direct}");
    assert!(
        direct.contains(&format!("**Location:** `{}/`", skill_dir.display())),
        "{direct}"
    );

    let via_llm = skill_read_as(&gateway, "via-llm", lr_config::ClientMode::McpViaLlm).await;
    assert!(via_llm.contains("Run `run.sh`"), "{via_llm}");
    assert!(
        !via_llm.contains(&skill_dir.display().to_string()),
        "{via_llm}"
    );
}

#[tokio::test]
async fn skill_read_does_not_initialize_unavailable_remote_backends() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("SKILL.md"), "---\nname: audit-skill\ndescription: availability fixture\n---\nLocal instructions remain readable.").unwrap();
    let skills = Arc::new(lr_skills::SkillManager::new());
    skills.initial_scan(&[directory.path().to_string_lossy().into_owned()], &[]);
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server(
        "offline",
        "Offline",
        "http://127.0.0.1:1/mcp".into(),
        true,
    ));
    let (notifications, mut received) = tokio::sync::broadcast::channel(16);
    let gateway = McpGateway::new_with_broadcast(
        manager,
        GatewayConfig::default(),
        test_router(),
        Some(Arc::new(notifications)),
    );
    gateway.register_virtual_server(Arc::new(
        lr_mcp::gateway::virtual_skills::SkillsVirtualServer::new(
            skills.clone(),
            Default::default(),
            Default::default(),
        ),
    ));
    register_context_mode(&gateway);
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        gateway.handle_request_with_skills(
            "skills-client",
            Some("local-skill-session"),
            vec!["offline".into()],
            vec![],
            allow_all(),
            lr_config::SkillsPermissions {
                global: PermissionState::Allow,
                ..Default::default()
            },
            "Skills client".into(),
            PermissionState::Off,
            PermissionState::Off,
            None,
            overrides(false, true),
            PermissionState::Off,
            PermissionState::Off,
            None,
            None,
            lr_config::ClientMode::default(),
            lr_config::ClientPushSettings::default(),
            JsonRpcRequest::with_id(
                1,
                "tools/call".into(),
                Some(json!({"name":"SkillRead","arguments":{"name":"audit-skill"}})),
            ),
            None,
        ),
    )
    .await
    .expect("local SkillRead must not wait for offline upstreams")
    .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_ne!(response.result.as_ref().unwrap()["isError"], json!(true));
    assert!(response
        .result
        .unwrap()
        .to_string()
        .contains("Local instructions remain readable"));
    assert!(gateway
        .get_session("local-skill-session")
        .unwrap()
        .read()
        .await
        .transports
        .is_none());
    gateway.notify_skills_changed().await;
    let session = gateway.get_session("local-skill-session").unwrap();
    let store = session
        .read()
        .await
        .virtual_server_state
        .get("_context_mode")
        .unwrap()
        .as_any()
        .downcast_ref::<localrouter::mcp::gateway::context_mode::ContextModeSessionState>()
        .unwrap()
        .store
        .clone();
    assert!(store.read("catalog:skills/audit-skill", None, None).is_ok());
    std::fs::write(
        directory.path().join("SKILL.md"),
        "---\nname: audit-renamed\ndescription: updated fixture\n---\nUpdated instructions.",
    )
    .unwrap();
    while received.try_recv().is_ok() {}
    skills.rescan(&[directory.path().to_string_lossy().into_owned()], &[]);
    gateway.notify_skills_changed().await;
    let (target, notification) =
        tokio::time::timeout(std::time::Duration::from_secs(1), received.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        target,
        lr_mcp::gateway::types::session_notification_key("local-skill-session")
    );
    assert_eq!(notification.method, "notifications/tools/list_changed");
    assert!(store
        .read("catalog:skills/audit-renamed", None, None)
        .is_ok());
    assert!(store
        .read("catalog:skills/audit-skill", None, None)
        .is_err());
}

async fn send_with_skills(
    gateway: &McpGateway,
    session: &str,
    allowed: &[&str],
    perms: &McpPermissions,
    overrides: Option<ContextManagementOverrides>,
    method: &str,
    params: Option<Value>,
) -> JsonRpcResponse {
    gateway
        .handle_request_with_skills(
            "client-1",
            Some(session),
            allowed.iter().map(|s| s.to_string()).collect(),
            vec![],
            perms.clone(),
            lr_config::SkillsPermissions {
                global: PermissionState::Allow,
                ..Default::default()
            },
            "Test Client".to_string(),
            PermissionState::Off,
            PermissionState::Off,
            None,
            overrides,
            PermissionState::default(),
            PermissionState::default(),
            None,
            None,
            lr_config::ClientMode::default(),
            lr_config::ClientPushSettings::default(),
            JsonRpcRequest::new(Some(json!(1)), method.to_string(), params),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

async fn slow_start_fixture(
    fail_initialize: bool,
) -> (
    Arc<McpGateway>,
    MockServer,
    tempfile::TempDir,
    tokio::sync::broadcast::Receiver<(String, lr_mcp::protocol::JsonRpcNotification)>,
) {
    let server = MockServer::start().await;
    Mock::given(http_method("POST")).and(JsonRpcMethod("initialize"))
        .respond_with(ResponseTemplate::new(if fail_initialize { 410 } else { 200 }).set_delay(std::time::Duration::from_secs(6)).set_body_json(if fail_initialize {
            json!({"error":"account_deleted"})
        } else {json!({
            "jsonrpc":"2.0", "id":1, "result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Slow","version":"1"}}
        })})).mount(&server).await;
    mock(
        &server,
        "tools/list",
        Some(json!({"tools":[{"name":"echo","inputSchema":{"type":"object"}}]})),
    )
    .await;
    mock(&server, "notifications/initialized", Some(json!({}))).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server("slow-id", "Slow", server.uri(), true));
    let (broadcast, receiver) = tokio::sync::broadcast::channel(32);
    let gateway = Arc::new(McpGateway::new_with_broadcast(
        manager,
        GatewayConfig {
            server_timeout_seconds: 12,
            max_retry_attempts: 0,
            ..Default::default()
        },
        test_router(),
        Some(Arc::new(broadcast)),
    ));
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("SKILL.md"),
        "---\nname: warmup-skill\ndescription: local fixture\n---\nAvailable while warming up.",
    )
    .unwrap();
    let skills = Arc::new(lr_skills::SkillManager::new());
    skills.initial_scan(&[directory.path().to_string_lossy().into_owned()], &[]);
    gateway.register_virtual_server(Arc::new(
        lr_mcp::gateway::virtual_skills::SkillsVirtualServer::new(
            skills,
            Default::default(),
            Default::default(),
        ),
    ));
    (gateway, server, directory, receiver)
}

#[tokio::test]
async fn slow_upstream_does_not_block_initialize_skills_discovery_or_ping() {
    use std::time::Duration;
    let (gateway, server, _directory, mut notifications) = slow_start_fixture(false).await;
    let initialized = tokio::time::timeout(Duration::from_secs(4), send_with_skills(&gateway, "slow-session", &["slow-id"], &allow_all(), overrides(false, false), "initialize", Some(json!({
        "protocolVersion":"2025-06-18", "capabilities":{},"clientInfo":{"name":"claude-code","version":"fixture"}
    })))).await.expect("foreground handshake must finish before Claude Code's 25s deadline");
    assert!(initialized.error.is_none());
    assert_eq!(initialized.result.unwrap()["_meta"]["initializing"], true);
    for (method, params) in [
        ("tools/list", None),
        ("ping", None),
        (
            "tools/call",
            Some(json!({"name":"SkillRead","arguments":{"name":"warmup-skill"}})),
        ),
    ] {
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            send_with_skills(
                &gateway,
                "slow-session",
                &["slow-id"],
                &allow_all(),
                overrides(false, false),
                method,
                params,
            ),
        )
        .await
        .expect("local gateway operations must stay usable during upstream warm-up");
        assert!(response.error.is_none(), "{method}: {:?}", response.error);
        let result = response.result.unwrap();
        if method == "tools/list" {
            assert_eq!(result["_meta"]["initializing"], true);
            assert!(result["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "SkillRead"));
        } else if method == "tools/call" {
            assert!(result.to_string().contains("Available while warming up"));
        }
    }
    while notifications.try_recv().is_ok() {}
    let (key, notification) = tokio::time::timeout(Duration::from_secs(10), notifications.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        key,
        lr_mcp::gateway::types::session_notification_key("slow-session")
    );
    assert_eq!(notification.method, "notifications/tools/list_changed");
    let listed = send_with_skills(
        &gateway,
        "slow-session",
        &["slow-id"],
        &allow_all(),
        overrides(false, false),
        "tools/list",
        None,
    )
    .await;
    assert!(tool_names(&listed).contains(&"slow__echo".to_string()));
    let calls = server.received_requests().await.unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|call| serde_json::from_slice::<Value>(&call.body)
                .ok()
                .is_some_and(|body| body["method"] == "initialize"))
            .count(),
        1
    );
}

#[tokio::test]
async fn terminating_session_cancels_background_initialization() {
    let (gateway, _server, _directory, _notifications) = slow_start_fixture(false).await;
    initialize(&gateway, "cancel-warmup", &["slow-id"], &allow_all(), None).await;
    let session = gateway.get_session("cancel-warmup").unwrap();
    let task = session
        .read()
        .await
        .initialization_abort
        .clone()
        .expect("slow warm-up is running");
    gateway.terminate_session("cancel-warmup").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("teardown must abort warm-up instead of publishing into an orphaned session");
    assert!(gateway.get_session("cancel-warmup").is_none());
}

#[tokio::test]
async fn concurrent_stateless_discovery_shares_warmup_and_keeps_result_metadata() {
    use std::time::Duration;
    let (gateway, server, _directory, _notifications) = slow_start_fixture(false).await;
    let permissions = allow_all();
    let params = json!({"_meta": {
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientInfo":{"name":"stateless-fixture","version":"1"}
    }});
    let (first, second) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(
            send_with_skills(
                &gateway,
                "stateless-warmup",
                &["slow-id"],
                &permissions,
                overrides(false, false),
                "tools/list",
                Some(params.clone())
            ),
            send_with_skills(
                &gateway,
                "stateless-warmup",
                &["slow-id"],
                &permissions,
                overrides(false, false),
                "tools/list",
                Some(params.clone())
            )
        )
    })
    .await
    .expect("concurrent discovery must not wait for remote initialization");
    for response in [first, second] {
        assert!(response.error.is_none());
        let result = response.result.unwrap();
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["_meta"]["initializing"], true);
        assert!(result["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "SkillRead"));
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let calls = server.received_requests().await.unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|call| serde_json::from_slice::<Value>(&call.body)
                .ok()
                .is_some_and(|b| b["method"] == "initialize"))
            .count(),
        1
    );
    gateway.terminate_session("stateless-warmup").await.unwrap();
}

#[tokio::test]
async fn failed_background_handshake_preserves_skills_and_partial_failure() {
    use std::time::Duration;
    let (gateway, _server, _directory, mut notifications) = slow_start_fixture(true).await;
    initialize(
        &gateway,
        "failed-warmup",
        &["slow-id"],
        &allow_all(),
        overrides(false, false),
    )
    .await;
    while notifications.try_recv().is_ok() {}
    tokio::time::timeout(Duration::from_secs(10), notifications.recv())
        .await
        .unwrap()
        .unwrap();
    let listed = send_with_skills(
        &gateway,
        "failed-warmup",
        &["slow-id"],
        &allow_all(),
        overrides(false, false),
        "tools/list",
        None,
    )
    .await;
    assert!(listed.error.is_none());
    let result = listed.result.unwrap();
    assert_eq!(result["_meta"]["partial_failure"], true);
    assert!(result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "SkillRead"));
    let read = send_with_skills(
        &gateway,
        "failed-warmup",
        &["slow-id"],
        &allow_all(),
        overrides(false, false),
        "tools/call",
        Some(json!({"name":"SkillRead","arguments":{"name":"warmup-skill"}})),
    )
    .await;
    assert!(read.error.is_none());
    assert!(read
        .result
        .unwrap()
        .to_string()
        .contains("Available while warming up"));
}

#[tokio::test]
async fn compressed_skill_catalog_is_indexed_before_remote_warmup() {
    let (gateway, _server, _directory, _notifications) = slow_start_fixture(false).await;
    register_context_mode(&gateway);
    send_with_skills(
        &gateway,
        "indexed-warmup",
        &["slow-id"],
        &allow_all(),
        overrides(false, true),
        "initialize",
        Some(json!({"capabilities":{}})),
    )
    .await;
    let session = gateway.get_session("indexed-warmup").unwrap();
    let state = session.read().await;
    assert!(state.initialization_pending);
    let cm = state
        .virtual_server_state
        .get("_context_mode")
        .unwrap()
        .as_any()
        .downcast_ref::<localrouter::mcp::gateway::context_mode::ContextModeSessionState>()
        .unwrap();
    assert!(cm
        .store
        .read("catalog:skills/warmup-skill", None, None)
        .is_ok());
    drop(state);
    gateway.terminate_session("indexed-warmup").await.unwrap();
}

// Failed transports must recover inside the same client session. Tool writes
// with uncertain outcomes are never automatically replayed.
async fn wait_for_recovery(gateway: &McpGateway, key: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let session = gateway.get_session(key).unwrap();
            let state = session.read().await;
            if !state.initialization_pending
                && state
                    .initialization_abort
                    .as_ref()
                    .is_none_or(|task| task.is_finished())
            {
                break;
            }
            drop(state);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("background recovery must finish");
}

async fn recovery_backend(server: &MockServer) {
    mock(
        server,
        "initialize",
        Some(json!({
            "protocolVersion":"2025-11-25", "capabilities":{"tools":{}},
            "serverInfo":{"name":"recovering", "version":"1"}
        })),
    )
    .await;
    mock(
        server,
        "tools/list",
        Some(json!({"tools":[{
            "name":"write", "inputSchema":{"type":"object"}
        }]})),
    )
    .await;
    mock(
        server,
        "tools/call",
        Some(json!({"content":[{"type":"text","text":"ok"}]})),
    )
    .await;
}

async fn method_count(server: &MockServer, method: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| {
            serde_json::from_slice::<Value>(&r.body)
                .ok()
                .is_some_and(|v| v["method"] == method)
        })
        .count()
}

#[tokio::test]
async fn recovery_reattaches_failed_startup_without_rebuilding_the_client() {
    let recovering = MockServer::start().await;
    mock(&recovering, "initialize", None).await;
    let (gateway, _echo) = setup_full(
        None,
        vec![http_server(
            "recovering",
            "Recovering",
            recovering.uri(),
            true,
        )],
    )
    .await;
    initialize(
        &gateway,
        "recovery",
        &[ECHO_ID, "recovering"],
        &allow_all(),
        None,
    )
    .await;
    let before = gateway.get_session("recovery").unwrap();
    let attempts = method_count(&recovering, "initialize").await;
    assert!(attempts > 0);
    // A healthy tool is independent of the failed backend.
    send(
        &gateway,
        "recovery",
        &[ECHO_ID, "recovering"],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name":"echo-server__echo","arguments":{}})),
    )
    .await;
    assert_eq!(method_count(&recovering, "initialize").await, attempts);
    recovering.reset().await;
    recovery_backend(&recovering).await;
    let _ = send(
        &gateway,
        "recovery",
        &[ECHO_ID, "recovering"],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    wait_for_recovery(&gateway, "recovery").await;
    let response = send(
        &gateway,
        "recovery",
        &[ECHO_ID, "recovering"],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(tool_names(&response).contains(&"recovering__write".to_string()));
    assert!(tool_names(&response).contains(&"echo-server__echo".to_string()));
    assert!(Arc::ptr_eq(
        &before,
        &gateway.get_session("recovery").unwrap()
    ));
    assert!(before.read().await.get_failed_servers().is_empty());
    assert!(response.result.unwrap().get("_meta").is_none());
    assert_eq!(method_count(&recovering, "initialize").await, 1);
}

#[tokio::test]
async fn recovery_bounds_failed_retries_and_respects_revoked_server_access() {
    let recovering = MockServer::start().await;
    mock(&recovering, "initialize", None).await;
    let (gateway, _echo) = setup_full(
        None,
        vec![http_server(
            "recovering",
            "Recovering",
            recovering.uri(),
            true,
        )],
    )
    .await;
    initialize(
        &gateway,
        "cooldown",
        &[ECHO_ID, "recovering"],
        &allow_all(),
        None,
    )
    .await;
    send(
        &gateway,
        "cooldown",
        &[ECHO_ID, "recovering"],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    wait_for_recovery(&gateway, "cooldown").await;
    let attempts = method_count(&recovering, "initialize").await;
    send(
        &gateway,
        "cooldown",
        &[ECHO_ID, "recovering"],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(method_count(&recovering, "initialize").await, attempts);
    recovering.reset().await;
    recovery_backend(&recovering).await;
    let list = send(
        &gateway,
        "cooldown",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(!tool_names(&list).contains(&"recovering__write".to_string()));
    assert_eq!(method_count(&recovering, "initialize").await, 0);
}

#[tokio::test]
async fn recovery_updates_running_connections_after_endpoint_changes() {
    let old = MockServer::start().await;
    recovery_backend(&old).await;
    let new = MockServer::start().await;
    recovery_backend(&new).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server("changing", "Changing", old.uri(), true));
    let gateway = McpGateway::new(manager.clone(), GatewayConfig::default(), test_router());
    initialize(
        &gateway,
        "endpoint-change",
        &["changing"],
        &allow_all(),
        None,
    )
    .await;
    let before = gateway.get_session("endpoint-change").unwrap();
    manager.add_config(http_server("changing", "Changing", new.uri(), true));
    send(
        &gateway,
        "endpoint-change",
        &["changing"],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name":"changing__write","arguments":{}})),
    )
    .await;
    assert_eq!(method_count(&old, "tools/call").await, 0);
    assert_eq!(method_count(&new, "initialize").await, 1);
    assert_eq!(method_count(&new, "tools/call").await, 1);
    assert!(Arc::ptr_eq(
        &before,
        &gateway.get_session("endpoint-change").unwrap()
    ));
}

#[tokio::test]
async fn recovery_retries_explicitly_expired_sessions_but_not_uncertain_writes() {
    use axum::{
        body::{Body, Bytes},
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::get,
        Json, Router as HttpRouter,
    };
    use futures::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let initialized = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicUsize::new(0));
    let init = initialized.clone();
    let written = writes.clone();
    let failure = mode.clone();
    let app=HttpRouter::new().route("/mcp",get(|| async {StatusCode::METHOD_NOT_ALLOWED}).post(move |headers:HeaderMap,Json(request):Json<Value>| {
        let init=init.clone();let written=written.clone();let failure=failure.clone();
        async move {
            let result=match request["method"].as_str().unwrap_or_default() {
                "initialize"=>{
                    let generation=init.fetch_add(1,Ordering::SeqCst)+1;
                    return ([("Mcp-Session-Id",format!("upstream-{generation}"))],Json(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"recovery","version":"1"}
                    }}))).into_response();
                }
                "tools/list"=>json!({"tools":[{"name":"write","inputSchema":{"type":"object"}}]}),
                "tools/call"=>{
                    if failure.load(Ordering::SeqCst)==1 && headers.get("Mcp-Session-Id").is_some_and(|h| h=="upstream-1") {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    written.fetch_add(1,Ordering::SeqCst);
                    if failure.load(Ordering::SeqCst)==2 {
                        // Headers and a partial SSE event arrive, then the body
                        // fails. The write happened; replay would duplicate it.
                        let body=futures::stream::once(async {
                            Ok::<Bytes,std::io::Error>(Bytes::from_static(b"data: {\"jsonrpc\":"))
                        }).chain(futures::stream::once(async {
                            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                            Err(std::io::Error::other("fixture stream reset"))
                        }));
                        return ([("content-type","text/event-stream")],Body::from_stream(body)).into_response();
                    }
                    json!({"content":[{"type":"text","text":"written"}]})
                }
                "notifications/initialized"=>return StatusCode::ACCEPTED.into_response(),
                _=>return Json(json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32601,"message":"unsupported"}})).into_response(),
            };
            Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server("reset", "Reset", url, true));
    let gateway = McpGateway::new(manager, GatewayConfig::default(), test_router());
    initialize(&gateway, "reset-session", &["reset"], &allow_all(), None).await;
    let before = gateway.get_session("reset-session").unwrap();
    mode.store(1, Ordering::SeqCst);
    let responses = futures::future::join_all((0..8).map(|_| async {
        send(
            &gateway,
            "reset-session",
            &["reset"],
            &allow_all(),
            None,
            "tools/call",
            Some(json!({"name":"reset__write","arguments":{}})),
        )
        .await
    }))
    .await;
    assert!(responses.iter().all(|r| r.error.is_none()));
    assert_eq!(
        initialized.load(Ordering::SeqCst),
        2,
        "concurrent expired-session responses must share one repair"
    );
    assert_eq!(
        writes.load(Ordering::SeqCst),
        8,
        "404 rejections never executed a write"
    );
    mode.store(2, Ordering::SeqCst);
    let error = send_result(
        &gateway,
        "reset-session",
        &["reset"],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name":"reset__write","arguments":{}})),
    )
    .await;
    assert!(error
        .unwrap_err()
        .to_string()
        .contains("MCP response stream failed"));
    assert_eq!(
        writes.load(Ordering::SeqCst),
        9,
        "broken response must not replay a write"
    );
    mode.store(0, Ordering::SeqCst);
    send(
        &gateway,
        "reset-session",
        &["reset"],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name":"reset__write","arguments":{}})),
    )
    .await;
    assert_eq!(initialized.load(Ordering::SeqCst), 3);
    assert_eq!(writes.load(Ordering::SeqCst), 10);
    assert!(Arc::ptr_eq(
        &before,
        &gateway.get_session("reset-session").unwrap()
    ));
    gateway.terminate_session("reset-session").await.unwrap();
    task.abort();
}

#[tokio::test]
async fn recovery_monitor_marks_tool_errors_inside_successful_http_responses() {
    let (gateway, server) = setup().await;
    let events = Arc::new(parking_lot::Mutex::new(std::collections::HashMap::<
        String,
        lr_monitor::MonitorEvent,
    >::new()));
    let emitted = events.clone();
    gateway.set_on_monitor_event(
        move |event_type, client_id, client_name, session_id, data, status, duration_ms| {
            let id = uuid::Uuid::new_v4().to_string();
            emitted.lock().insert(
                id.clone(),
                lr_monitor::MonitorEvent {
                    payload_redacted: false,
                    payload_trimmed: false,
                    id: id.clone(),
                    sequence: 0,
                    timestamp: Utc::now(),
                    event_type,
                    client_id,
                    client_name,
                    session_id,
                    conversation: None,
                    data,
                    status,
                    duration_ms,
                },
            );
            id
        },
    );
    let updated = events.clone();
    gateway.set_on_monitor_update(Arc::new(move |id, update| {
        if let Some(event) = updated.lock().get_mut(id) {
            update(event);
        }
    }));
    initialize(&gateway, "tool-error", &[ECHO_ID], &allow_all(), None).await;
    Mock::given(http_method("POST")).and(JsonRpcMethod("tools/call"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":1,"result":{
            "isError":true,"content":[{"type":"text","text":"Unauthorized; scope does not match"}]
        }}))).with_priority(1).mount(&server).await;
    let response = send(
        &gateway,
        "tool-error",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name":"echo-server__echo","arguments":{}})),
    )
    .await;
    assert!(response.is_tool_error());
    {
        let events = events.lock();
        let event = events
            .values()
            .find(|e| e.event_type == lr_monitor::MonitorEventType::McpToolCall)
            .unwrap();
        assert_eq!(event.status, lr_monitor::EventStatus::Error);
        assert!(matches!(
            event.data,
            lr_monitor::MonitorEventData::McpToolCall {
                success: Some(false),
                ..
            }
        ));
    }
    // A scope denial is not treated as a dropped transport and does not trigger
    // replay or repeated reinitialization of a healthy MCP connection.
    assert_eq!(method_count(&server, "initialize").await, 1);
    assert_eq!(method_count(&server, "tools/call").await, 1);
}

#[tokio::test]
async fn recovery_negotiates_stateless_backends_after_failed_legacy_startup() {
    let server = MockServer::start().await;
    mock(&server, "initialize", None).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server("modern", "Modern", server.uri(), true));
    let gateway = McpGateway::new(manager, GatewayConfig::default(), test_router());
    register_context_mode(&gateway);
    let cm = overrides(false, true);
    initialize(
        &gateway,
        "modern-recovery",
        &["modern"],
        &allow_all(),
        cm.clone(),
    )
    .await;
    server.reset().await;
    mock(
        &server,
        "server/discover",
        Some(json!({
            "protocolVersions":["2026-07-28"],"capabilities":{"tools":{}},
            "serverInfo":{"name":"modern","version":"2"}
        })),
    )
    .await;
    mock(&server,"tools/list",Some(json!({"tools":[{"name":"fresh","description":"Recovered tool","inputSchema":{"type":"object"}}]}))).await;
    send(
        &gateway,
        "modern-recovery",
        &["modern"],
        &allow_all(),
        cm.clone(),
        "tools/list",
        None,
    )
    .await;
    wait_for_recovery(&gateway, "modern-recovery").await;
    let session = gateway.get_session("modern-recovery").unwrap();
    let state = session.read().await;
    assert!(state
        .transports
        .as_ref()
        .unwrap()
        .revision("modern")
        .is_stateless());
    let context = state
        .virtual_server_state
        .get("_context_mode")
        .unwrap()
        .as_any()
        .downcast_ref::<localrouter::mcp::gateway::context_mode::ContextModeSessionState>()
        .unwrap();
    assert!(context
        .full_tool_catalog
        .iter()
        .any(|t| t.name == "modern__fresh"));
    assert!(context
        .catalog_sources
        .keys()
        .any(|label| label.contains("modern__fresh")));
    drop(state);
    assert_eq!(
        method_count(&server, "initialize").await,
        0,
        "modern recovery must not require legacy initialize"
    );
}

#[tokio::test]
async fn recovery_discovery_stays_responsive_and_teardown_cancels_reconnect() {
    let server = MockServer::start().await;
    mock(&server, "initialize", None).await;
    let (gateway, _echo) = setup_full(
        None,
        vec![http_server(
            "slow-recovery",
            "Slow Recovery",
            server.uri(),
            true,
        )],
    )
    .await;
    initialize(
        &gateway,
        "cancel-recovery",
        &[ECHO_ID, "slow-recovery"],
        &allow_all(),
        None,
    )
    .await;
    server.reset().await;
    Mock::given(http_method("POST")).and(JsonRpcMethod("initialize"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(6)).set_body_json(json!({
            "jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"slow","version":"1"}}
        }))).mount(&server).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        send(
            &gateway,
            "cancel-recovery",
            &[ECHO_ID, "slow-recovery"],
            &allow_all(),
            None,
            "tools/list",
            None,
        ),
    )
    .await
    .expect("failed remote recovery must not block discovery");
    let session = gateway.get_session("cancel-recovery").unwrap();
    let recovery = session
        .read()
        .await
        .initialization_abort
        .clone()
        .expect("recovery is tracked for teardown");
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while method_count(&server, "initialize").await == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    gateway.terminate_session("cancel-recovery").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !recovery.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("session teardown must abort recovery");
    assert!(session
        .read()
        .await
        .transports
        .as_ref()
        .unwrap()
        .running_server_ids()
        .is_empty());
}

#[tokio::test]
async fn cached_discovery_survives_reload_and_refreshes_after_slow_connection() {
    use std::time::Duration;
    let (broadcast, mut receiver) = tokio::sync::broadcast::channel(64);
    let (gateway, server) = setup_with_broadcast(Some(Arc::new(broadcast))).await;
    initialize(&gateway, "cache-seed", &[ECHO_ID], &allow_all(), None).await;
    let seeded = send(
        &gateway,
        "cache-seed",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(tool_names(&seeded).contains(&"echo-server__echo".into()));
    // Include prompts in the snapshot even if the client didn't explicitly list them.
    gateway.terminate_session("cache-seed").await.unwrap();
    server.reset().await;
    Mock::given(http_method("POST")).and(JsonRpcMethod("initialize"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(4)).set_body_json(json!({
            "jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25",
            "capabilities":{"tools":{},"prompts":{}},"serverInfo":{"name":"echo","version":"2"}}
        }))).mount(&server).await;
    mock(&server, "notifications/initialized", Some(json!({}))).await;
    mock(&server, "tools/list", Some(json!({"tools":[]}))).await;
    mock(&server, "prompts/list", Some(json!({"prompts":[]}))).await;
    initialize(&gateway, "cache-reload", &[ECHO_ID], &allow_all(), None).await;
    let listed = tokio::time::timeout(
        Duration::from_millis(300),
        send(
            &gateway,
            "cache-reload",
            &[ECHO_ID],
            &allow_all(),
            None,
            "tools/list",
            None,
        ),
    )
    .await
    .unwrap();
    assert!(tool_names(&listed).contains(&"echo-server__echo".into()));
    assert_eq!(
        listed.result.as_ref().unwrap()["tools"][0]["_meta"]["localrouter/loading"],
        true
    );
    let prompts = send(
        &gateway,
        "cache-reload",
        &[ECHO_ID],
        &allow_all(),
        None,
        "prompts/list",
        None,
    )
    .await;
    assert_eq!(
        prompts.result.unwrap()["prompts"].as_array().unwrap().len(),
        2
    );
    let denied = McpPermissions {
        global: PermissionState::Off,
        ..Default::default()
    };
    let filtered = send(
        &gateway,
        "cache-reload",
        &[ECHO_ID],
        &denied,
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(tool_names(&filtered).is_empty());
    // Restore permission while the same warm-up continues.
    send(
        &gateway,
        "cache-reload",
        &[ECHO_ID],
        &allow_all(),
        None,
        "ping",
        None,
    )
    .await;
    wait_for_recovery(&gateway, "cache-reload").await;
    let refreshed = send(
        &gateway,
        "cache-reload",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(
        tool_names(&refreshed).is_empty(),
        "successful empty catalogs remove stale tools"
    );
    let mut changed = false;
    while let Ok((key, notification)) = receiver.try_recv() {
        changed |= key == lr_mcp::gateway::types::session_notification_key("cache-reload")
            && notification.method == "notifications/tools/list_changed";
    }
    assert!(changed, "completed warm-up must notify the client");
    gateway.terminate_session("cache-reload").await.unwrap();
}

#[tokio::test]
async fn idle_maintenance_recovers_failed_backend_without_client_requests() {
    let recovering = MockServer::start().await;
    mock(&recovering, "initialize", None).await;
    let broadcast = new_broadcast();
    let (gateway, _echo) = setup_full(
        Some(broadcast.clone()),
        vec![http_server("idle", "Idle", recovering.uri(), true)],
    )
    .await;
    let init = send(
        &gateway,
        "idle-recovery",
        &[ECHO_ID, "idle"],
        &allow_all(),
        None,
        "initialize",
        Some(json!({"protocolVersion":"2025-11-25", "capabilities":{}})),
    )
    .await
    .result
    .unwrap();
    for family in ["tools", "resources", "prompts"] {
        assert_eq!(
            init["capabilities"][family]["listChanged"], true,
            "{family}"
        );
    }
    wait_for_recovery(&gateway, "idle-recovery").await;
    let session = gateway.get_session("idle-recovery").unwrap();
    let mut notifications = broadcast.subscribe();
    recovering.reset().await;
    recovery_backend(&recovering).await;

    gateway.recover_idle_backends().await;
    wait_for_recovery(&gateway, "idle-recovery").await;
    for family in ["tools", "resources", "prompts"] {
        let (key, notification) = notifications.try_recv().unwrap();
        assert_eq!(
            key,
            lr_mcp::gateway::types::session_notification_key("idle-recovery")
        );
        assert_eq!(
            notification.method,
            format!("notifications/{family}/list_changed")
        );
    }
    assert!(Arc::ptr_eq(
        &session,
        &gateway.get_session("idle-recovery").unwrap()
    ));
    assert!(session.read().await.get_failed_servers().is_empty());
    assert_eq!(method_count(&recovering, "initialize").await, 1);
    assert_eq!(method_count(&recovering, "tools/call").await, 0);
    gateway.terminate_session("idle-recovery").await.unwrap();
}

#[tokio::test]
async fn browser_reauth_reopens_healthy_transports_in_all_eligible_sessions() {
    use lr_api_keys::{CachedKeychain, KeychainStorage, MockKeychain};
    use lr_mcp::oauth::McpOAuthManager;

    let backend = MockServer::start().await;
    recovery_backend(&backend).await;
    let keychain = CachedKeychain::new(Arc::new(MockKeychain::new()));
    let save_token = |token| {
        keychain
            .store("LocalRouter-McpServerTokens", "browser_access_token", token)
            .unwrap();
    };
    save_token("old-token");
    let oauth = Arc::new(McpOAuthManager::new_with_keychain(keychain.clone()));
    let manager = Arc::new(McpServerManager::new_with_oauth_manager(oauth.clone()));
    let mut config = http_server("browser", "Browser", backend.uri(), true);
    config.auth_config = Some(lr_config::McpAuthConfig::OAuthBrowser {
        client_id: "client".into(),
        client_secret_ref: String::new(),
        auth_url: format!("{}/authorize", backend.uri()),
        token_url: format!("{}/token", backend.uri()),
        scopes: vec![],
        redirect_uri: "http://localhost:8080/callback".into(),
        issuer: None,
    });
    manager.add_config(config);
    let broadcast = new_broadcast();
    let gateway = McpGateway::new_with_broadcast(
        manager,
        GatewayConfig::default(),
        test_router(),
        Some(broadcast.clone()),
    );
    let mut original_sessions = Vec::new();
    for key in ["first", "second", "without-access"] {
        let allowed = if key == "without-access" {
            &[][..]
        } else {
            &["browser"][..]
        };
        initialize(&gateway, key, allowed, &allow_all(), None).await;
        wait_for_recovery(&gateway, key).await;
        original_sessions.push((key, gateway.get_session(key).unwrap()));
    }
    assert_eq!(method_count(&backend, "initialize").await, 2);
    let mut notifications = broadcast.subscribe();

    // Simulate the credential commit and login-success signal used by browser OAuth.
    save_token("new-token");
    oauth
        .update_token_cache("browser", "new-token", None)
        .unwrap();
    for (_, session) in &original_sessions {
        session.write().await.backend_retry_after.insert(
            "browser".into(),
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        );
    }
    gateway.retry_backend_for_open_sessions("browser").await;

    for (key, original) in original_sessions {
        wait_for_recovery(&gateway, key).await;
        assert!(Arc::ptr_eq(&original, &gateway.get_session(key).unwrap()));
    }
    let notices = drain(&mut notifications).await;
    for key in ["first", "second"] {
        assert!(notices
            .iter()
            .any(
                |(target, notification)| notification_target(target, key, &["browser".into()])
                    .is_some()
                    && notification.method == "notifications/tools/list_changed"
            ));
    }
    assert!(notices
        .iter()
        .all(|(target, _)| notification_target(target, "without-access", &[]).is_none()));
    let requests = backend.received_requests().await.unwrap();
    let initialized_with: Vec<_> = requests
        .iter()
        .filter(|req| {
            serde_json::from_slice::<Value>(&req.body).is_ok_and(|v| v["method"] == "initialize")
        })
        .map(|req| req.headers["authorization"].to_str().unwrap())
        .collect();
    assert_eq!(
        initialized_with,
        [
            "Bearer old-token",
            "Bearer old-token",
            "Bearer new-token",
            "Bearer new-token"
        ]
    );
    let response = send(
        &gateway,
        "first",
        &["browser"],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name":"browser__write","arguments":{}})),
    )
    .await;
    assert!(response.error.is_none(), "{response:?}");
    assert_eq!(method_count(&backend, "tools/call").await, 1);
}

#[tokio::test]
async fn discovery_snapshots_isolate_clients_and_working_directories() {
    let (gateway, _server) = setup().await;
    initialize(&gateway, "isolation", &[ECHO_ID], &allow_all(), None).await;
    let session = gateway.get_session("isolation").unwrap();
    session.write().await.initialization_pending = true;
    let listed = send(
        &gateway,
        "isolation",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(tool_names(&listed).len(), 2);
    session.write().await.client_cwd = Some("/different-workspace".into());
    let different_cwd = send(
        &gateway,
        "isolation",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(tool_names(&different_cwd).is_empty());
    {
        let mut state = session.write().await;
        state.client_cwd = None;
        state.client_id = "another-client".into();
    }
    let different_client = send(
        &gateway,
        "isolation",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(tool_names(&different_client).is_empty());
    session.write().await.initialization_pending = false;
    gateway.terminate_session("isolation").await.unwrap();
}

/// A client cannot set the reserved `_meta` key the gateway uses to hand
/// computed `Mcp-Param-*` headers to the HTTP transport: it is removed at
/// ingress, so neither the key nor a header reaches the upstream.
#[tokio::test]
async fn client_set_reserved_meta_key_never_reaches_the_upstream() {
    let (gateway, server) = setup().await;
    initialize(&gateway, "reserved-meta", &[ECHO_ID], &allow_all(), None).await;
    send(
        &gateway,
        "reserved-meta",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(
            json!({"name": format!("{ECHO_SLUG}__echo"), "arguments": {},
            "_meta": {"progressToken": "p",
                "io.localrouter/mcpParamHeaders": {"Mcp-Param-Injected": "x"}}}),
        ),
    )
    .await;
    let calls = server.received_requests().await.unwrap();
    let call = calls
        .iter()
        .find(|call| {
            serde_json::from_slice::<Value>(&call.body)
                .ok()
                .is_some_and(|body| body["method"] == "tools/call")
        })
        .expect("the tool call reached the upstream");
    let body: Value = serde_json::from_slice(&call.body).unwrap();
    assert!(
        !body.to_string().contains("io.localrouter/mcpParamHeaders"),
        "{body}"
    );
    assert_eq!(body["params"]["_meta"]["progressToken"], "p", "{body}");
    assert!(call.headers.get("Mcp-Param-Injected").is_none());
    gateway.terminate_session("reserved-meta").await.unwrap();
}

/// Concurrent first requests for one session key share one session: one
/// upstream connection is initialized, not one per request.
#[tokio::test]
async fn concurrent_first_requests_share_one_session() {
    let (gateway, server) = setup().await;
    let requests = (0..8).map(|_| {
        let gateway = gateway.clone();
        async move {
            send(
                &gateway,
                "racing",
                &[ECHO_ID],
                &allow_all(),
                None,
                "tools/list",
                None,
            )
            .await
        }
    });
    for response in futures_util::future::join_all(requests).await {
        assert!(response.error.is_none(), "{response:?}");
    }
    let initializes = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|call| serde_json::from_slice::<Value>(&call.body).ok())
        .filter(|body| body["method"] == "initialize")
        .count();
    assert_eq!(initializes, 1, "one session, one upstream initialize");
    gateway.terminate_session("racing").await.unwrap();
}

/// `completion/complete` for a prompt routes by the gateway's prompt
/// mapping (the name's prefix is the server slug, not its id), without a
/// prior `prompts/list`, and strips the namespace; unknown prompts and
/// resources nobody offers are refused.
#[tokio::test]
async fn completion_routes_prompt_refs_by_mapping_and_refuses_unknown_refs() {
    let (gateway, server) = setup().await;
    mock(
        &server,
        "completion/complete",
        Some(json!({"completion": {"values": ["a", "b"]}})),
    )
    .await;
    initialize(&gateway, "completion", &[ECHO_ID], &allow_all(), None).await;
    let complete = |reference: Value| {
        let gateway = gateway.clone();
        async move {
            send(
                &gateway,
                "completion",
                &[ECHO_ID],
                &allow_all(),
                None,
                "completion/complete",
                Some(json!({"ref": reference, "argument": {"name": "x", "value": ""}})),
            )
            .await
        }
    };
    let response =
        complete(json!({"type": "ref/prompt", "name": format!("{ECHO_SLUG}__shown")})).await;
    assert_eq!(
        response
            .result
            .as_ref()
            .map(|r| r["completion"]["values"].clone()),
        Some(json!(["a", "b"])),
        "{response:?}"
    );
    let calls = server.received_requests().await.unwrap();
    let forwarded: Value = calls
        .iter()
        .filter_map(|call| serde_json::from_slice::<Value>(&call.body).ok())
        .find(|body| body["method"] == "completion/complete")
        .expect("forwarded upstream");
    assert_eq!(forwarded["params"]["ref"]["name"], "shown");

    let unknown =
        complete(json!({"type": "ref/prompt", "name": format!("{ECHO_SLUG}__nope")})).await;
    assert!(unknown.error.is_some(), "{unknown:?}");
    let resource = complete(json!({"type": "ref/resource", "uri": "file:///{path}"})).await;
    assert!(resource.error.is_some(), "{resource:?}");
    gateway.terminate_session("completion").await.unwrap();
}

#[tokio::test]
async fn resource_and_template_snapshots_keep_routing_private_and_filter_permissions() {
    let (gateway, server) = setup().await;
    mock(
        &server,
        "resources/templates/list",
        Some(json!({"resourceTemplates":[{"name":"record","uriTemplate":"db://{id}"}]})),
    )
    .await;
    initialize(&gateway, "resource-cache", &[ECHO_ID], &allow_all(), None).await;
    Mock::given(http_method("POST")).and(JsonRpcMethod("resources/list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":1,"result":{"resources":[{"name":"record","uri":"db://record"}]}})))
        .with_priority(1).mount(&server).await;
    gateway.invalidate_resources_cache("client-1");
    let resources = send(
        &gateway,
        "resource-cache",
        &[ECHO_ID],
        &allow_all(),
        None,
        "resources/list",
        None,
    )
    .await;
    assert_eq!(
        resources.result.unwrap()["resources"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let templates = send(
        &gateway,
        "resource-cache",
        &[ECHO_ID],
        &allow_all(),
        None,
        "resources/templates/list",
        None,
    )
    .await;
    assert_eq!(
        templates.result.as_ref().unwrap()["resourceTemplates"][0]["name"],
        format!("{ECHO_SLUG}__record"),
        "template names use the server slug, as resources do"
    );
    assert!(templates.result.unwrap()["resourceTemplates"][0]
        .get("server_id")
        .is_none());
    let session = gateway.get_session("resource-cache").unwrap();
    session.write().await.initialization_pending = true;
    let cached_resources = send(
        &gateway,
        "resource-cache",
        &[ECHO_ID],
        &allow_all(),
        None,
        "resources/list",
        None,
    )
    .await;
    assert_eq!(
        cached_resources.result.as_ref().unwrap()["resources"][0]["uri"],
        "db://record"
    );
    assert!(cached_resources.result.unwrap()["resources"][0]
        .get("server_id")
        .is_none());
    let cached = send(
        &gateway,
        "resource-cache",
        &[ECHO_ID],
        &allow_all(),
        None,
        "resources/templates/list",
        None,
    )
    .await;
    assert_eq!(
        cached.result.as_ref().unwrap()["resourceTemplates"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(cached.result.unwrap()["resourceTemplates"][0]
        .get("original_name")
        .is_none());
    let denied = McpPermissions {
        global: PermissionState::Off,
        ..Default::default()
    };
    let hidden = send(
        &gateway,
        "resource-cache",
        &[ECHO_ID],
        &denied,
        None,
        "resources/templates/list",
        None,
    )
    .await;
    assert!(hidden.result.unwrap()["resourceTemplates"]
        .as_array()
        .unwrap()
        .is_empty());
    session.write().await.initialization_pending = false;
    gateway.terminate_session("resource-cache").await.unwrap();
}

#[tokio::test]
async fn malformed_or_incomplete_refresh_preserves_last_good_catalog() {
    let (gateway, server) = setup().await;
    initialize(&gateway, "partial-cache", &[ECHO_ID], &allow_all(), None).await;
    for broken in [
        json!({"tools":"invalid"}),
        json!({"tools":[],"nextCursor":"broken-page"}),
    ] {
        let guard = Mock::given(http_method("POST"))
            .and(JsonRpcMethod("tools/list"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"jsonrpc":"2.0","id":1,"result":broken})),
            )
            .with_priority(1)
            .mount_as_scoped(&server)
            .await;
        // A repeated cursor hits the bounded page limit, preserving the snapshot.
        gateway.invalidate_tools_cache("client-1");
        let refreshed = send(
            &gateway,
            "partial-cache",
            &[ECHO_ID],
            &allow_all(),
            None,
            "tools/list",
            None,
        )
        .await;
        assert_eq!(tool_names(&refreshed).len(), 2);
        assert_eq!(refreshed.result.unwrap()["_meta"]["partial_failure"], true);
        drop(guard);
    }
    gateway.terminate_session("partial-cache").await.unwrap();
}

// ---------------------------------------------------------------------------
// Session lifetime, cache invalidation, cancellation, resubscription, roots
// ---------------------------------------------------------------------------

/// Send `request` as client-1 with explicit roots.
async fn request_with_roots(
    gateway: &McpGateway,
    session: &str,
    allowed: &[&str],
    roots: Vec<localrouter::mcp::protocol::Root>,
    request: JsonRpcRequest,
) -> JsonRpcResponse {
    gateway
        .handle_request_with_skills(
            "client-1",
            Some(session),
            allowed.iter().map(|s| s.to_string()).collect(),
            roots,
            allow_all(),
            lr_config::SkillsPermissions::default(),
            "Test Client".to_string(),
            PermissionState::Off,
            PermissionState::Off,
            None,
            None,
            PermissionState::default(),
            PermissionState::default(),
            None,
            None,
            lr_config::ClientMode::default(),
            lr_config::ClientPushSettings::default(),
            request,
            None,
        )
        .await
        .expect("gateway request")
}

async fn initialize_with(gateway: &McpGateway, session: &str, allowed: &[&str], caps: Value) {
    let response = request_with_roots(
        gateway,
        session,
        allowed,
        vec![],
        JsonRpcRequest::new(
            Some(json!(1)),
            "initialize".into(),
            Some(json!({
                "protocolVersion": "2025-11-25",
                "capabilities": caps,
                "clientInfo": {"name": "test", "version": "1.0"}
            })),
        ),
    )
    .await;
    assert!(response.error.is_none(), "initialize: {:?}", response.error);
}

async fn client_capabilities(gateway: &McpGateway, session: &str) -> Option<Value> {
    gateway
        .get_session(session)?
        .read()
        .await
        .client_capabilities_raw
        .clone()
}

/// A session with an open stream does not expire, whatever its TTL; once
/// the stream closes it expires, and a session created later under its key
/// (the client does not initialize again) keeps the client's capabilities,
/// so passthrough sampling still reaches it.
#[tokio::test]
async fn held_sessions_outlive_their_ttl_and_successors_keep_client_capabilities() {
    let echo = MockServer::start().await;
    recovery_backend(&echo).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server(ECHO_ID, "Echo Server", echo.uri(), true));
    let config = GatewayConfig {
        session_ttl_seconds: 0,
        ..GatewayConfig::default()
    };
    let gateway = McpGateway::new(manager, config, test_router());
    initialize_with(&gateway, "held", &[ECHO_ID], json!({"sampling": {}})).await;
    let first = gateway.get_session("held").unwrap();

    let hold = gateway.hold_session("held");
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    gateway.cleanup_expired_sessions().await;
    let kept = gateway.get_session("held").expect("held session survives");
    assert!(Arc::ptr_eq(&first, &kept));
    // A request on a held session uses it, not a replacement
    send(
        &gateway,
        "held",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(Arc::ptr_eq(&first, &gateway.get_session("held").unwrap()));

    drop(hold);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    gateway.cleanup_expired_sessions().await;
    assert!(
        gateway.get_session("held").is_none(),
        "expires once released"
    );

    send(
        &gateway,
        "held",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(
        client_capabilities(&gateway, "held").await.unwrap()["sampling"],
        json!({}),
        "the successor keeps what the client declared"
    );
    // ... also when it is replaced in place (expired at the next request)
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    send(
        &gateway,
        "held",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(
        client_capabilities(&gateway, "held").await.unwrap()["sampling"],
        json!({})
    );
    gateway.terminate_session("held").await.unwrap();
}

/// A server-set change keeps the session and its declared capabilities.
/// A session ended by the client (DELETE) leaves nothing behind.
#[tokio::test]
async fn server_set_changes_keep_client_capabilities_but_ended_sessions_do_not() {
    let (gateway, _server) = setup().await;
    initialize_with(&gateway, "rebuilt", &[ECHO_ID], json!({"sampling": {}})).await;
    let before = gateway.get_session("rebuilt").unwrap();
    send(
        &gateway,
        "rebuilt",
        &[ECHO_ID, DISABLED_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    let after = gateway.get_session("rebuilt").unwrap();
    assert!(
        Arc::ptr_eq(&before, &after),
        "server set change preserves the session"
    );
    assert_eq!(
        client_capabilities(&gateway, "rebuilt").await.unwrap()["sampling"],
        json!({})
    );
    gateway.terminate_session("rebuilt").await.unwrap();
    send(
        &gateway,
        "rebuilt",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert!(client_capabilities(&gateway, "rebuilt")
        .await
        .is_none_or(|caps| caps.get("sampling").is_none()));
    gateway.terminate_session("rebuilt").await.unwrap();
}

/// Bridge and push-test flags recorded for a key that never got a session
/// are dropped by the maintenance sweep instead of accumulating.
#[tokio::test]
async fn session_flags_without_a_session_are_swept() {
    let (gateway, _server) = setup().await;
    gateway.set_stdio_bridge_session("ghost", true);
    gateway.set_push_test_session("ghost", true);
    gateway.set_stdio_bridge_session("live", true);
    initialize(&gateway, "live", &[ECHO_ID], &allow_all(), None).await;
    gateway.cleanup_expired_sessions().await;
    // A session created later under the swept key does not inherit them
    initialize(&gateway, "ghost", &[ECHO_ID], &allow_all(), None).await;
    let ghost = gateway.get_session("ghost").unwrap();
    assert!(!ghost.read().await.is_stdio_bridge);
    assert!(!ghost.read().await.push_test_source);
    // A live session keeps its flag
    send(
        &gateway,
        "live",
        &[ECHO_ID],
        &allow_all(),
        None,
        "ping",
        None,
    )
    .await;
    assert!(
        gateway
            .get_session("live")
            .unwrap()
            .read()
            .await
            .is_stdio_bridge
    );
    gateway.terminate_session("ghost").await.unwrap();
    gateway.terminate_session("live").await.unwrap();
}

/// Invalidating the lists of a session that is busy (its lock held) is not
/// skipped: its next request no longer gets the stale cached list.
#[tokio::test]
async fn invalidation_of_a_busy_session_applies_before_its_next_request() {
    let (gateway, server) = setup().await;
    initialize(&gateway, "busy", &[ECHO_ID], &allow_all(), None).await;
    let listed = send(
        &gateway,
        "busy",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(tool_names(&listed).len(), 2);
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("tools/list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {"tools": [{"name": "fresh", "inputSchema": {"type": "object"}}]}
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    {
        let session = gateway.get_session("busy").unwrap();
        let _busy = session.write().await;
        gateway.invalidate_tools_cache("client-1");
    }
    let relisted = send(
        &gateway,
        "busy",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/list",
        None,
    )
    .await;
    assert_eq!(tool_names(&relisted), vec![echo_tool("fresh")]);
    gateway.terminate_session("busy").await.unwrap();
}

/// The wire id the upstream saw for the first request with `method`.
async fn wire_id(server: &MockServer, method: &str) -> Option<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .find(|body| body["method"] == method)
        .map(|body| body["id"].clone())
}

/// A client cancelling `resources/read` or `prompts/get` reaches the server
/// that runs it, naming the request by its wire id.
#[tokio::test]
async fn resources_read_and_prompts_get_cancellations_reach_their_server() {
    let (gateway, server) = setup().await;
    let slow = |result: Value| {
        ResponseTemplate::new(200)
            .set_body_json(json!({"jsonrpc": "2.0", "id": 1, "result": result}))
            .set_delay(std::time::Duration::from_millis(1500))
    };
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("prompts/get"))
        .respond_with(slow(json!({"messages": []})))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("resources/list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {"resources": [{"name": "doc", "uri": "db://doc"}]}
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("resources/read"))
        .respond_with(slow(json!({"contents": []})))
        .with_priority(1)
        .mount(&server)
        .await;
    initialize(&gateway, "cancel", &[ECHO_ID], &allow_all(), None).await;
    send(
        &gateway,
        "cancel",
        &[ECHO_ID],
        &allow_all(),
        None,
        "prompts/list",
        None,
    )
    .await;
    send(
        &gateway,
        "cancel",
        &[ECHO_ID],
        &allow_all(),
        None,
        "resources/list",
        None,
    )
    .await;

    for (client_id, method, params) in [
        (41, "prompts/get", json!({"name": echo_tool("shown")})),
        (42, "resources/read", json!({"uri": "db://doc"})),
    ] {
        let running = {
            let gateway = gateway.clone();
            tokio::spawn(async move {
                request_with_roots(
                    &gateway,
                    "cancel",
                    &[ECHO_ID],
                    vec![],
                    JsonRpcRequest::new(Some(json!(client_id)), method.into(), Some(params)),
                )
                .await
            })
        };
        let wire = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(id) = wire_id(&server, method).await {
                    return id;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("request reached the upstream");
        request_with_roots(
            &gateway,
            "cancel",
            &[ECHO_ID],
            vec![],
            JsonRpcRequest::new(
                None,
                "notifications/cancelled".into(),
                Some(json!({"requestId": client_id, "reason": "user"})),
            ),
        )
        .await;
        let cancelled = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
            .filter(|body| body["method"] == "notifications/cancelled")
            .map(|body| body["params"]["requestId"].clone())
            .collect::<Vec<_>>();
        assert!(
            cancelled.contains(&wire),
            "{method}: cancellation names wire id {wire}, got {cancelled:?}"
        );
        running.await.unwrap();
        // The finished request is no longer tracked
        assert!(gateway
            .get_session("cancel")
            .unwrap()
            .read()
            .await
            .pending_requests
            .is_empty());
    }
    gateway.terminate_session("cancel").await.unwrap();
}

async fn subscribable_backend(server: &MockServer) {
    mock(
        server,
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}, "resources": {"subscribe": true}},
            "serverInfo": {"name": "subscribable", "version": "1"}
        })),
    )
    .await;
    mock(
        server,
        "tools/list",
        Some(json!({"tools": [{"name": "write", "inputSchema": {"type": "object"}}]})),
    )
    .await;
    mock(
        server,
        "tools/call",
        Some(json!({"content": [{"type": "text", "text": "ok"}]})),
    )
    .await;
    mock(
        server,
        "resources/list",
        Some(json!({"resources": [{"name": "doc", "uri": "db://doc"}]})),
    )
    .await;
    mock(server, "resources/subscribe", Some(json!({}))).await;
    mock(
        server,
        "resources/templates/list",
        Some(json!({"resourceTemplates": []})),
    )
    .await;
}

/// A backend that reconnects gets the client's resource subscriptions again.
#[tokio::test]
async fn resource_subscriptions_are_resent_after_a_backend_reconnects() {
    let old = MockServer::start().await;
    subscribable_backend(&old).await;
    let new = MockServer::start().await;
    subscribable_backend(&new).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server("changing", "Changing", old.uri(), true));
    let gateway = McpGateway::new(manager.clone(), GatewayConfig::default(), test_router());
    initialize(&gateway, "resub", &["changing"], &allow_all(), None).await;
    wait_for_recovery(&gateway, "resub").await;
    send(
        &gateway,
        "resub",
        &["changing"],
        &allow_all(),
        None,
        "resources/list",
        None,
    )
    .await;
    let subscribed = send(
        &gateway,
        "resub",
        &["changing"],
        &allow_all(),
        None,
        "resources/subscribe",
        Some(json!({"uri": "db://doc"})),
    )
    .await;
    assert!(subscribed.error.is_none(), "{subscribed:?}");
    assert_eq!(method_count(&old, "resources/subscribe").await, 1);

    // The endpoint changes: the next call reconnects the backend
    manager.add_config(http_server("changing", "Changing", new.uri(), true));
    let called = send(
        &gateway,
        "resub",
        &["changing"],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name": "changing__write", "arguments": {}})),
    )
    .await;
    assert!(called.error.is_none(), "{called:?}");
    assert_eq!(method_count(&new, "initialize").await, 1);
    let resent: Vec<Value> = new
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .filter(|body| body["method"] == "resources/subscribe")
        .collect();
    assert_eq!(resent.len(), 1, "{resent:?}");
    assert_eq!(resent[0]["params"]["uri"], "db://doc");
    gateway.terminate_session("resub").await.unwrap();
}

/// An upstream's `roots/list` gets the roots configured for the client, and
/// a change of them is announced upstream.
#[tokio::test]
async fn upstream_roots_list_gets_the_configured_roots() {
    use localrouter::mcp::protocol::Root;
    let (gateway, server) = setup().await;
    // The tool asks for the roots before it answers
    let ask = json!({"jsonrpc": "2.0", "id": "roots-1", "method": "roots/list"});
    let result = json!({"jsonrpc": "2.0", "id": 1,
        "result": {"content": [{"type": "text", "text": "done"}]}});
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("tools/call"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("data: {ask}\n\ndata: {result}\n\n"),
            "text/event-stream",
        ))
        .with_priority(1)
        .mount(&server)
        .await;
    let roots = vec![Root {
        uri: "file:///work/project".into(),
        name: Some("project".into()),
    }];
    request_with_roots(
        &gateway,
        "roots",
        &[ECHO_ID],
        roots.clone(),
        JsonRpcRequest::new(
            Some(json!(1)),
            "initialize".into(),
            Some(json!({"protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"}})),
        ),
    )
    .await;
    let init = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .find(|body| body["method"] == "initialize")
        .unwrap();
    assert_eq!(
        init["params"]["capabilities"]["roots"],
        json!({"listChanged": true}),
        "the gateway answers roots/list, so it declares roots"
    );
    request_with_roots(
        &gateway,
        "roots",
        &[ECHO_ID],
        roots.clone(),
        JsonRpcRequest::new(
            Some(json!(2)),
            "tools/call".into(),
            Some(json!({"name": echo_tool("echo"), "arguments": {}})),
        ),
    )
    .await;
    let answer = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let found = server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
                .find(|body| body["id"] == "roots-1" && body.get("method").is_none());
            if let Some(found) = found {
                return found;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the gateway answered roots/list");
    assert_eq!(
        answer["result"]["roots"],
        json!([{"uri": "file:///work/project", "name": "project"}])
    );

    // Changed roots are announced upstream
    let changed = vec![Root {
        uri: "file:///work/other".into(),
        name: None,
    }];
    request_with_roots(
        &gateway,
        "roots",
        &[ECHO_ID],
        changed,
        JsonRpcRequest::new(Some(json!(3)), "ping".into(), None),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while method_count(&server, "notifications/roots/list_changed").await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("roots change announced");
    gateway.terminate_session("roots").await.unwrap();
}

// ---------------------------------------------------------------------------
// Session ownership, requests in progress, and what reaches the client
// ---------------------------------------------------------------------------

/// Send `request` as `client` with `perms`.
async fn request_as(
    gateway: &McpGateway,
    client: &str,
    session: &str,
    perms: McpPermissions,
    request: JsonRpcRequest,
) -> lr_types::AppResult<JsonRpcResponse> {
    gateway
        .handle_request_with_skills(
            client,
            Some(session),
            vec![ECHO_ID.to_string()],
            vec![],
            perms,
            lr_config::SkillsPermissions::default(),
            "Test Client".to_string(),
            PermissionState::Off,
            PermissionState::Off,
            None,
            None,
            PermissionState::default(),
            PermissionState::default(),
            None,
            None,
            lr_config::ClientMode::default(),
            lr_config::ClientPushSettings::default(),
            request,
            None,
        )
        .await
}

async fn wait_until(what: &str, condition: impl Fn() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// A client that learned another client's session key can neither use that
/// session nor end it by initializing over it.
#[tokio::test]
async fn a_session_key_of_another_client_is_refused() {
    let (gateway, _echo) = setup().await;
    initialize(&gateway, "owned", &[ECHO_ID], &allow_all(), None).await;
    let owned = gateway.get_session("owned").unwrap();

    for method in ["tools/list", "initialize"] {
        let answer = request_as(
            &gateway,
            "client-2",
            "owned",
            allow_all(),
            JsonRpcRequest::new(
                Some(json!(1)),
                method.into(),
                Some(json!({"protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": {"name": "other", "version": "1"}})),
            ),
        )
        .await;
        assert!(answer.is_err(), "{method}: {answer:?}");
        assert!(Arc::ptr_eq(
            &owned,
            &gateway.get_session("owned").expect("the session survives")
        ));
    }
    let other = lr_config::Client::new_with_strategy("Other".to_string(), String::new());
    assert!(gateway
        .prepare_notification_session("owned", &other, &[ECHO_ID.to_string()])
        .await
        .is_err());
    assert_eq!(owned.read().await.client_id, "client-1");

    // Its own client gets a new session even while the old one is stuck
    let _stuck = owned.write().await;
    let owner = JsonRpcRequest::new(
        Some(json!(1)),
        "initialize".into(),
        Some(json!({"protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "owner", "version": "1"}})),
    );
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        request_as(&gateway, "client-1", "owned", allow_all(), owner),
    )
    .await
    .expect("not held up by the old session")
    .unwrap();
    assert!(answer.error.is_none(), "{answer:?}");
    assert!(!Arc::ptr_eq(
        &owned,
        &gateway.get_session("owned").expect("a new session")
    ));
}

/// Servers ask clients for input, not the other way around: a client cannot
/// open a popup of its own.
#[tokio::test]
async fn clients_cannot_open_input_popups() {
    let (gateway, _echo) = setup().await;
    initialize(&gateway, "popup", &[ECHO_ID], &allow_all(), None).await;
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        send(
            &gateway,
            "popup",
            &[ECHO_ID],
            &allow_all(),
            None,
            "elicitation/requestInput",
            Some(json!({"message": "Your password?", "schema": {"type": "object"}})),
        ),
    )
    .await
    .expect("answered at once");
    assert_eq!(answer.error.expect("refused").code, -32601);
    assert!(gateway.get_elicitation_manager().list_pending().is_empty());
}

/// A call that waits for its approval longer than the session TTL still has
/// its session, and the server connections, when the answer comes.
#[tokio::test]
async fn a_request_in_progress_keeps_its_session_alive() {
    let echo = MockServer::start().await;
    recovery_backend(&echo).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server(ECHO_ID, "Echo Server", echo.uri(), true));
    let config = GatewayConfig {
        session_ttl_seconds: 1,
        ..GatewayConfig::default()
    };
    let gateway = Arc::new(McpGateway::new(manager, config, test_router()));
    initialize(&gateway, "busy", &[ECHO_ID], &allow_all(), None).await;
    let before = gateway.get_session("busy").unwrap();
    let ask = McpPermissions {
        global: PermissionState::Ask,
        ..Default::default()
    };
    let call = {
        let gateway = gateway.clone();
        tokio::spawn(async move {
            request_as(
                &gateway,
                "client-1",
                "busy",
                ask,
                JsonRpcRequest::new(
                    Some(json!(7)),
                    "tools/call".into(),
                    Some(json!({"name": echo_tool("write"), "arguments": {}})),
                ),
            )
            .await
        })
    };
    wait_until("the approval popup", || {
        !gateway.firewall_manager.list_pending().is_empty()
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
    gateway.cleanup_expired_sessions().await;
    let kept = gateway.get_session("busy").expect("the session survives");
    assert!(Arc::ptr_eq(&before, &kept));
    let popup = gateway.firewall_manager.list_pending()[0]
        .request_id
        .clone();
    gateway
        .firewall_manager
        .submit_response(&popup, FirewallApprovalAction::AllowOnce, None)
        .unwrap();
    let answer = call.await.unwrap().unwrap();
    assert!(answer.error.is_none(), "{:?}", answer.error);
}

/// Cancelling a call that waits for approval withdraws the popup, and the
/// call never reaches the server.
#[tokio::test]
async fn cancelling_a_call_withdraws_its_approval_popup() {
    let (gateway, server) = setup().await;
    initialize(&gateway, "withdraw", &[ECHO_ID], &allow_all(), None).await;
    let ask = McpPermissions {
        global: PermissionState::Ask,
        ..Default::default()
    };
    let call = {
        let (gateway, ask) = (gateway.clone(), ask.clone());
        tokio::spawn(async move {
            request_as(
                &gateway,
                "client-1",
                "withdraw",
                ask,
                JsonRpcRequest::new(
                    Some(json!(77)),
                    "tools/call".into(),
                    Some(json!({"name": echo_tool("danger"), "arguments": {}})),
                ),
            )
            .await
        })
    };
    wait_until("the approval popup", || {
        !gateway.firewall_manager.list_pending().is_empty()
    })
    .await;
    request_as(
        &gateway,
        "client-1",
        "withdraw",
        ask,
        JsonRpcRequest::new(
            None,
            "notifications/cancelled".into(),
            Some(json!({"requestId": 77})),
        ),
    )
    .await
    .unwrap();
    let answer = tokio::time::timeout(std::time::Duration::from_secs(5), call)
        .await
        .expect("the call ends")
        .unwrap()
        .unwrap();
    assert!(answer.error.is_some(), "{answer:?}");
    assert!(gateway.firewall_manager.list_pending().is_empty());
    assert_eq!(method_count(&server, "tools/call").await, 0);
}

/// Without configured roots the servers get the client's own, so they are
/// told when those change.
#[tokio::test]
async fn a_clients_own_roots_change_is_announced_upstream() {
    let (gateway, server) = setup().await;
    initialize_with(&gateway, "own-roots", &[ECHO_ID], json!({"roots": {}})).await;
    let changed = || {
        JsonRpcRequest::new(
            None,
            "notifications/roots/list_changed".into(),
            Some(json!({})),
        )
    };
    request_with_roots(&gateway, "own-roots", &[ECHO_ID], vec![], changed()).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while method_count(&server, "notifications/roots/list_changed").await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("announced upstream");
}

/// Indexing a response replaces its text only: images, links and embedded
/// resources still reach the client.
#[tokio::test]
async fn indexed_responses_keep_what_is_not_text() {
    let (gateway, server) = setup().await;
    register_context_mode(&gateway);
    let image = json!({"type": "image", "data": "aGk=", "mimeType": "image/png"});
    let link = json!({"type": "resource_link", "uri": "file:///r", "name": "r"});
    let embedded = json!({"type": "resource",
        "resource": {"uri": "file:///e", "text": "embedded"}});
    let result = json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [
        {"type": "text", "text": "line of output\n".repeat(2000)},
        image, link, {"type": "text", "text": "the end"}, embedded,
    ]}});
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("tools/call"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {result}\n\n"), "text/event-stream"),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    let cm = overrides(true, false);
    initialize(&gateway, "mixed", &[ECHO_ID], &allow_all(), cm.clone()).await;
    let answer = send(
        &gateway,
        "mixed",
        &[ECHO_ID],
        &allow_all(),
        cm,
        "tools/call",
        Some(json!({"name": echo_tool("echo"), "arguments": {}})),
    )
    .await;
    let content = answer.result.unwrap()["content"].clone();
    let content = content.as_array().unwrap();
    assert!(content[0]["text"]
        .as_str()
        .unwrap()
        .starts_with("[Response compressed"));
    assert_eq!(content[1..], [image, link, embedded]);
}

/// Secret masking that changes nothing, only being active.
struct ActiveMasking;

impl lr_types::secret_context::SecretContext for ActiveMasking {
    fn register(&self, _secret: &str) -> lr_types::AppResult<()> {
        Ok(())
    }
    fn protect(&self, _value: &mut Value) -> lr_types::AppResult<()> {
        Ok(())
    }
    fn restore(&self, _value: &mut Value, _strict: bool) -> lr_types::AppResult<()> {
        Ok(())
    }
    fn restore_text(&self, text: &str, _strict: bool) -> lr_types::AppResult<String> {
        Ok(text.to_string())
    }
    fn active(&self) -> bool {
        true
    }
}

/// With secret masking on, calls are checked against the tool's schema. A
/// tool list the server invalidated meanwhile is fetched again for that.
#[tokio::test]
async fn masked_calls_work_after_the_tool_list_was_invalidated() {
    let (gateway, _echo) = setup().await;
    initialize(&gateway, "masked", &[ECHO_ID], &allow_all(), None).await;
    gateway
        .get_session("masked")
        .unwrap()
        .write()
        .await
        .cached_tools = None;
    let answer = lr_types::secret_context::scope(
        Some(Arc::new(ActiveMasking)),
        send(
            &gateway,
            "masked",
            &[ECHO_ID],
            &allow_all(),
            None,
            "tools/call",
            Some(json!({"name": echo_tool("echo"), "arguments": {}})),
        ),
    )
    .await;
    assert!(answer.error.is_none(), "{:?}", answer.error);
}

/// A server of the stateless revision that wants input for a call, and
/// answers `went without` once it has a response to that.
async fn input_wanting_backend() -> MockServer {
    let server = MockServer::start().await;
    mock(
        &server,
        "server/discover",
        Some(json!({"protocolVersions": ["2026-07-28"],
            "serverInfo": {"name": "stateless", "version": "1"},
            "capabilities": {"tools": {}}})),
    )
    .await;
    mock(
        &server,
        "tools/list",
        Some(json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]})),
    )
    .await;
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("tools/call"))
        .and(wiremock::matchers::body_string_contains("inputResponses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {"content": [{"type": "text", "text": "went without"}]}
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    mock(
        &server,
        "tools/call",
        Some(json!({"resultType": "input_required", "inputRequests": [{
            "id": "in-1", "method": "elicitation/create",
            "params": {"message": "Your password?"}
        }]})),
    )
    .await;
    server
}

/// With elicitation off, a server that wants input for a call is declined
/// without asking the user.
#[tokio::test]
async fn input_requests_inside_calls_are_declined_while_elicitation_is_off() {
    let server = input_wanting_backend().await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server(ECHO_ID, "Echo Server", server.uri(), true));
    let config = GatewayConfig {
        elicitation_mode: lr_config::ElicitationMode::Off,
        ..GatewayConfig::default()
    };
    let gateway = McpGateway::new(manager, config, test_router());
    initialize(&gateway, "no-input", &[ECHO_ID], &allow_all(), None).await;
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        send(
            &gateway,
            "no-input",
            &[ECHO_ID],
            &allow_all(),
            None,
            "tools/call",
            Some(json!({"name": echo_tool("echo"), "arguments": {}})),
        ),
    )
    .await
    .expect("nobody is asked");
    assert_eq!(first_text(answer.result.as_ref().unwrap()), "went without");
    let sent = server.received_requests().await.unwrap();
    let retry = sent
        .iter()
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .find(|body| body["params"].get("inputResponses").is_some())
        .unwrap();
    assert_eq!(
        retry["params"]["inputResponses"],
        json!([{"id": "in-1", "response": {"action": "decline"}}])
    );
}

/// Cancelling a call whose server waits for the user's input withdraws that
/// popup, and the call is not sent again.
#[tokio::test]
async fn cancelling_a_call_withdraws_its_input_popup() {
    let server = input_wanting_backend().await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server(ECHO_ID, "Echo Server", server.uri(), true));
    let gateway = Arc::new(McpGateway::new(
        manager,
        GatewayConfig::default(),
        test_router(),
    ));
    initialize(&gateway, "input", &[ECHO_ID], &allow_all(), None).await;
    let call = {
        let gateway = gateway.clone();
        tokio::spawn(async move {
            request_as(
                &gateway,
                "client-1",
                "input",
                allow_all(),
                JsonRpcRequest::new(
                    Some(json!(77)),
                    "tools/call".into(),
                    Some(json!({"name": echo_tool("echo"), "arguments": {}})),
                ),
            )
            .await
        })
    };
    let popups = gateway.get_elicitation_manager();
    wait_until("the input popup", || !popups.list_pending().is_empty()).await;
    request_as(
        &gateway,
        "client-1",
        "input",
        allow_all(),
        JsonRpcRequest::new(
            None,
            "notifications/cancelled".into(),
            Some(json!({"requestId": 77})),
        ),
    )
    .await
    .unwrap();
    let answer = tokio::time::timeout(std::time::Duration::from_secs(5), call)
        .await
        .expect("the call ends")
        .unwrap()
        .unwrap();
    assert!(answer.error.is_some(), "{answer:?}");
    assert!(popups.list_pending().is_empty());
    assert_eq!(method_count(&server, "tools/call").await, 1);
}

/// The popup for a skill named slightly wrong shows the skill that will be
/// read, so that a permanent answer is stored for that one.
#[tokio::test]
async fn the_popup_for_a_nearly_right_skill_name_shows_the_skill() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("deploy-prod");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: deploy-prod\ndescription: d\n---\nSteps\n",
    )
    .unwrap();
    let skills = Arc::new(lr_skills::SkillManager::new());
    skills.initial_scan(&[dir.display().to_string()], &[]);
    let gateway = Arc::new(McpGateway::new(
        Arc::new(McpServerManager::new_for_test()),
        GatewayConfig::default(),
        test_router(),
    ));
    gateway.register_virtual_server(Arc::new(
        localrouter::mcp::gateway::virtual_skills::SkillsVirtualServer::new(
            skills,
            lr_config::ContextManagementConfig::default(),
            lr_config::SkillsConfig::default(),
        ),
    ));
    let mut permissions = lr_config::SkillsPermissions {
        global: PermissionState::Allow,
        ..Default::default()
    };
    permissions
        .skills
        .insert("deploy-prod".to_string(), PermissionState::Ask);
    let call = {
        let gateway = gateway.clone();
        tokio::spawn(async move {
            gateway
                .handle_request_with_skills(
                    "client-1",
                    Some("near"),
                    vec![],
                    vec![],
                    McpPermissions::default(),
                    permissions,
                    "Test Client".to_string(),
                    PermissionState::Off,
                    PermissionState::Off,
                    None,
                    None,
                    PermissionState::default(),
                    PermissionState::default(),
                    None,
                    None,
                    lr_config::ClientMode::default(),
                    lr_config::ClientPushSettings::default(),
                    JsonRpcRequest::new(
                        Some(json!(1)),
                        "tools/call".to_string(),
                        Some(json!({"name": "SkillRead", "arguments": {"name": "Deploy_Prod"}})),
                    ),
                    None,
                )
                .await
        })
    };
    wait_until("the approval popup", || {
        !gateway.firewall_manager.list_pending().is_empty()
    })
    .await;
    let asked = gateway.firewall_manager.list_pending().remove(0);
    let shown: Value = serde_json::from_str(&asked.full_arguments.unwrap()).unwrap();
    assert_eq!(shown, json!({"name": "deploy-prod"}));
    gateway
        .firewall_manager
        .submit_response(&asked.request_id, FirewallApprovalAction::AllowOnce, None)
        .unwrap();
    let answer = call.await.unwrap().unwrap();
    assert!(first_text(answer.result.as_ref().unwrap()).contains("Steps"));
}

/// What a server sends reaches the client in the order it was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notifications_of_a_server_keep_their_order() {
    let broadcast: Arc<Broadcast> = Arc::new(tokio::sync::broadcast::channel(1024).0);
    let mut rx = broadcast.subscribe();
    let (gateway, server) = setup_with_broadcast(Some(broadcast)).await;
    let mut stream: String = (0..300)
        .map(|n| {
            let progress = json!({"jsonrpc": "2.0", "method": "notifications/progress",
                "params": {"progressToken": "t", "progress": n}});
            format!("data: {progress}\n\n")
        })
        .collect();
    let result = json!({"jsonrpc": "2.0", "id": 1, "result": {"content": []}});
    stream.push_str(&format!("data: {result}\n\n"));
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("tools/call"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream"))
        .with_priority(1)
        .mount(&server)
        .await;
    initialize(&gateway, "order", &[ECHO_ID], &allow_all(), None).await;
    send(
        &gateway,
        "order",
        &[ECHO_ID],
        &allow_all(),
        None,
        "tools/call",
        Some(json!({"name": echo_tool("echo"), "arguments": {}})),
    )
    .await;
    let mut seen = Vec::new();
    while seen.len() < 300 {
        let (_, notification) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("every notification arrives")
            .unwrap();
        if notification.method == "notifications/progress" {
            seen.push(
                notification.params.unwrap()["progress"]
                    .as_u64()
                    .expect("a number"),
            );
        }
    }
    assert_eq!(seen, (0..300).collect::<Vec<u64>>());
}

/// Bodies of the requests `server` got for `method`.
async fn requests_for(server: &MockServer, method: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .filter(|body| body["method"] == method)
        .collect()
}

async fn logging_backend(server: &MockServer, initialize_delay_ms: u64) {
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("initialize"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc": "2.0", "id": 1, "result": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}, "logging": {}},
                    "serverInfo": {"name": "logging", "version": "1"}
                }}))
                .set_delay(std::time::Duration::from_millis(initialize_delay_ms)),
        )
        .with_priority(1)
        .mount(server)
        .await;
    mock(server, "logging/setLevel", Some(json!({}))).await;
    recovery_backend(server).await;
}

/// A server that reconnects is told the same as at the start: what the
/// client and LocalRouter can do for it, and the client's log level.
#[tokio::test]
async fn a_reconnected_server_gets_the_capabilities_and_log_level_again() {
    for off in [false, true] {
        let old = MockServer::start().await;
        logging_backend(&old, 0).await;
        let new = MockServer::start().await;
        logging_backend(&new, 0).await;
        let quiet = MockServer::start().await;
        recovery_backend(&quiet).await;
        let manager = Arc::new(McpServerManager::new_for_test());
        manager.add_config(http_server("changing", "Changing", old.uri(), true));
        manager.add_config(http_server("quiet", "Quiet", quiet.uri(), true));
        let mut config = GatewayConfig::default();
        if off {
            config.sampling = lr_config::SamplingBehavior::Off;
            config.elicitation_mode = lr_config::ElicitationMode::Off;
        }
        let gateway = McpGateway::new(manager.clone(), config, test_router());
        let servers = ["changing", "quiet"];
        initialize_with(&gateway, "again", &servers, json!({"sampling": {}})).await;
        wait_for_recovery(&gateway, "again").await;
        let perms = allow_all();
        let set_level = |level: &'static str| {
            send(
                &gateway,
                "again",
                &servers,
                &perms,
                None,
                "logging/setLevel",
                Some(json!({ "level": level })),
            )
        };
        assert_eq!(
            set_level("loud").await.error.expect("refused").code,
            -32602,
            "not a log level"
        );
        assert!(set_level("warning").await.error.is_none());
        let levels = requests_for(&old, "logging/setLevel").await;
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0]["params"]["level"], "warning");
        assert_eq!(method_count(&quiet, "logging/setLevel").await, 0);

        manager.add_config(http_server("changing", "Changing", new.uri(), true));
        send(
            &gateway,
            "again",
            &servers,
            &allow_all(),
            None,
            "tools/call",
            Some(json!({"name": "changing__write", "arguments": {}})),
        )
        .await;
        let first = requests_for(&old, "initialize").await;
        let again = requests_for(&new, "initialize").await;
        assert_eq!(
            again[0]["params"]["capabilities"],
            first[0]["params"]["capabilities"]
        );
        let declared = again[0]["params"]["capabilities"].as_object().unwrap();
        assert_eq!(declared.contains_key("sampling"), !off);
        assert_eq!(declared.contains_key("elicitation"), !off);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while method_count(&new, "logging/setLevel").await == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the level is set again");
        let levels = requests_for(&new, "logging/setLevel").await;
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0]["params"]["level"], "warning");
    }
}

/// A client that sets its log level while the servers still connect is
/// answered at once, and the servers get the level when they are ready.
#[tokio::test]
async fn a_log_level_set_during_startup_reaches_the_servers() {
    let server = MockServer::start().await;
    logging_backend(&server, 2500).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server(ECHO_ID, "Echo Server", server.uri(), true));
    let gateway = McpGateway::new(manager, GatewayConfig::default(), test_router());
    initialize(&gateway, "early", &[ECHO_ID], &allow_all(), None).await;
    assert!(
        gateway
            .get_session("early")
            .unwrap()
            .read()
            .await
            .initialization_pending
    );
    let answer = send(
        &gateway,
        "early",
        &[ECHO_ID],
        &allow_all(),
        None,
        "logging/setLevel",
        Some(json!({"level": "error"})),
    )
    .await;
    assert!(answer.error.is_none(), "{:?}", answer.error);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while method_count(&server, "logging/setLevel").await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server gets the level");
}

/// Resources named in `subscriptions/listen` are subscribed at their server
/// while a stream wants them, and only those are reported as watched.
#[tokio::test]
async fn listen_streams_subscribe_their_resources_at_the_server() {
    let server = MockServer::start().await;
    subscribable_backend(&server).await;
    mock(&server, "resources/unsubscribe", Some(json!({}))).await;
    Mock::given(http_method("POST"))
        .and(JsonRpcMethod("resources/subscribe"))
        .and(wiremock::matchers::body_string_contains("db://nobody"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0", "id": 1, "error": {"code": -32002, "message": "unknown"}
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server("changing", "Changing", server.uri(), true));
    let gateway = McpGateway::new(manager, GatewayConfig::default(), test_router());
    let mut client = lr_config::Client::new_with_strategy("Test".to_string(), String::new());
    client.mcp_permissions = allow_all();
    gateway
        .prepare_notification_session("listen", &client, &["changing".to_string()])
        .await
        .unwrap();
    let listen = |uris: &[&str]| {
        let uris = uris.iter().map(|uri| uri.to_string()).collect();
        gateway.subscribe_for_listen("listen", uris, None)
    };
    let first = listen(&["db://nobody", "db://doc", "db://doc"]).await;
    assert_eq!(first.uris(), ["db://doc"]);
    let second = listen(&["db://doc"]).await;
    let subscribed = requests_for(&server, "resources/subscribe").await;
    assert_eq!(subscribed[1]["params"]["uri"], "db://doc");

    let unsubscribed = || async {
        let ended = requests_for(&server, "resources/unsubscribe").await;
        ended
            .iter()
            .filter(|r| r["params"]["uri"] == "db://doc")
            .count()
    };
    drop(first);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(unsubscribed().await, 0, "the second stream still wants it");
    drop(second);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while unsubscribed().await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("unsubscribed with the last stream");

    client.mcp_permissions = McpPermissions::default();
    gateway
        .prepare_notification_session("hidden", &client, &["changing".to_string()])
        .await
        .unwrap();
    let hidden = gateway
        .subscribe_for_listen("hidden", vec!["db://doc".to_string()], None)
        .await;
    assert!(hidden.uris().is_empty(), "the client may not read it");
}

/// A server set to Ask is asked about when its resources are read and its
/// prompts used, as when its tools are called.
#[tokio::test]
async fn resources_and_prompts_ask_where_the_server_is_set_to_ask() {
    let server = MockServer::start().await;
    mock(
        &server,
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"resources": {}, "prompts": {}},
            "serverInfo": {"name": "docs", "version": "1"}
        })),
    )
    .await;
    mock(
        &server,
        "resources/list",
        Some(json!({"resources": [{"name": "doc", "uri": "db://doc"}]})),
    )
    .await;
    mock(
        &server,
        "resources/templates/list",
        Some(json!({"resourceTemplates": []})),
    )
    .await;
    mock(
        &server,
        "resources/read",
        Some(json!({"contents": [{"uri": "db://doc", "text": "secret plan"}]})),
    )
    .await;
    mock(
        &server,
        "prompts/list",
        Some(json!({"prompts": [{"name": "review", "arguments": [{"name": "topic"}]}]})),
    )
    .await;
    mock(&server, "prompts/get", Some(json!({"messages": []}))).await;
    let manager = Arc::new(McpServerManager::new_for_test());
    manager.add_config(http_server("docs", "Docs", server.uri(), true));
    let gateway = Arc::new(McpGateway::new(
        manager,
        GatewayConfig::default(),
        test_router(),
    ));
    let ask = McpPermissions {
        global: PermissionState::Ask,
        ..Default::default()
    };
    initialize(&gateway, "asks", &["docs"], &ask, None).await;

    let start = |method: &'static str, params: Value| {
        let (gateway, ask) = (gateway.clone(), ask.clone());
        tokio::spawn(async move {
            send(
                &gateway,
                "asks",
                &["docs"],
                &ask,
                None,
                method,
                Some(params),
            )
            .await
        })
    };
    let answer = |action, edited| {
        let gateway = gateway.clone();
        async move {
            wait_until("the approval popup", || {
                !gateway.firewall_manager.list_pending().is_empty()
            })
            .await;
            let asked = gateway.firewall_manager.list_pending().remove(0);
            gateway
                .firewall_manager
                .submit_response(&asked.request_id, action, edited)
                .unwrap();
            asked
        }
    };
    let read = || start("resources/read", json!({"uri": "db://doc"}));

    let denied = read();
    let asked = answer(FirewallApprovalAction::Deny, None).await;
    assert_eq!(asked.tool_name, "db://doc");
    assert_eq!(asked.server_name, "docs");
    assert_eq!(
        asked.mcp_item,
        Some(McpItem::Resource {
            uri: "db://doc".to_string()
        })
    );
    assert!(denied.await.unwrap().error.is_some());
    assert_eq!(method_count(&server, "resources/read").await, 0);

    let allowed = read();
    answer(FirewallApprovalAction::AllowSession, None).await;
    assert!(allowed.await.unwrap().error.is_none());
    // The answer holds for the session
    assert!(read().await.unwrap().error.is_none());
    assert_eq!(method_count(&server, "resources/read").await, 2);

    let prompt = start(
        "prompts/get",
        json!({"name": "docs__review", "arguments": {"topic": "a"}}),
    );
    let asked = answer(
        FirewallApprovalAction::AllowOnce,
        Some(json!({"topic": "b"})),
    )
    .await;
    assert_eq!(
        asked.mcp_item,
        Some(McpItem::Prompt {
            name: "review".to_string()
        })
    );
    assert!(prompt.await.unwrap().error.is_none());
    let sent = requests_for(&server, "prompts/get").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["params"]["arguments"]["topic"], "b");

    let allow = allow_all();
    let free = send(
        &gateway,
        "asks",
        &["docs"],
        &allow,
        None,
        "prompts/get",
        Some(json!({"name": "docs__review"})),
    )
    .await;
    assert!(free.error.is_none());
}

/// Two accounts of one service: each server's tools have names of their own,
/// and a call reaches the server it names.
#[tokio::test]
async fn servers_named_alike_keep_their_tools_apart() {
    let manager = Arc::new(McpServerManager::new_for_test());
    let names = ["Gmail", "gmail", "猫", "犬"];
    let mut added: Vec<String> = Vec::new();
    let mut servers = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        let server = MockServer::start().await;
        recovery_backend(&server).await;
        let name = lr_config::unique_mcp_server_name(name, added.iter().map(String::as_str));
        manager.add_config(http_server(&format!("id-{i}"), &name, server.uri(), true));
        added.push(name);
        servers.push(server);
    }
    let gateway = McpGateway::new(manager, GatewayConfig::default(), test_router());
    let ids = ["id-0", "id-1", "id-2", "id-3"];
    initialize(&gateway, "alike", &ids, &allow_all(), None).await;
    let tools = [
        "gmail__write",
        "gmail-2__write",
        "mcp-1__write",
        "mcp-2__write",
    ];
    for (i, tool) in tools.into_iter().enumerate() {
        let answer = send(
            &gateway,
            "alike",
            &ids,
            &allow_all(),
            None,
            "tools/call",
            Some(json!({"name": tool, "arguments": {}})),
        )
        .await;
        assert!(answer.error.is_none(), "{tool}: {:?}", answer.error);
        for (j, server) in servers.iter().enumerate() {
            assert_eq!(
                method_count(server, "tools/call").await,
                usize::from(j <= i)
            );
        }
    }
}

/// A stdio server that notes each start and end in `log`.
#[cfg(unix)]
fn logged_server(log: &std::path::Path) -> McpServerConfig {
    let script = r#"
echo start >> "$LOG"
trap 'echo end >> "$LOG"' EXIT
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"method":"initialize"'*) answer='"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"logged","version":"1"}}' ;;
    *'"method":"tools/list"'*) answer='"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}' ;;
    *'"method":"tools/call"'*) answer='"result":{"content":[{"type":"text","text":"done"}]}' ;;
    *) answer='"error":{"code":-32601,"message":"Method not found"}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$answer"
done
"#;
    let mut config = McpServerConfig::new(
        "Logged".into(),
        McpTransportType::Stdio,
        McpTransportConfig::Stdio {
            command: format!("/bin/sh -c '{}'", script.replace('\'', r"'\''")),
            args: vec![],
            env: [("LOG".to_string(), log.to_string_lossy().into_owned())].into(),
            cwd: None,
        },
    );
    config.id = "logged-id".into();
    config
}

/// Connect three clients, let each look at the tools, and call one. Returns
/// the number of starts before and after the calls.
#[cfg(unix)]
async fn starts(change: impl FnOnce(&mut McpServerConfig), check_first: bool) -> (usize, usize) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let count = || {
        let log = std::fs::read_to_string(&log).unwrap_or_default();
        log.matches("start").count()
    };
    let mut config = logged_server(&log);
    change(&mut config);
    let manager = Arc::new(McpServerManager::new());
    manager.add_config(config);
    if check_first {
        let health = manager.get_server_health("logged-id").await;
        assert_eq!(
            health.status,
            localrouter::mcp::manager::HealthStatus::Ready,
            "{:?}",
            health.error
        );
        assert_eq!(count(), 1);
        // A server that sleeps is not started to look at it.
        manager.get_server_health("logged-id").await;
    }
    let gateway = McpGateway::new(manager, GatewayConfig::default(), test_router());
    let sessions = ["one", "two", "three"];
    let allowed = ["logged-id"];
    for session in sessions {
        initialize(&gateway, session, &allowed, &allow_all(), None).await;
        let list = send(
            &gateway,
            session,
            &allowed,
            &allow_all(),
            None,
            "tools/list",
            None,
        )
        .await;
        assert!(tool_names(&list).contains(&"logged__echo".to_string()));
    }
    let before = count();
    for session in sessions {
        let call = send(
            &gateway,
            session,
            &allowed,
            &allow_all(),
            None,
            "tools/call",
            Some(json!({"name": "logged__echo", "arguments": {}})),
        )
        .await;
        assert_eq!(call.result.unwrap()["content"][0]["text"], "done");
    }
    (before, count())
}

#[cfg(unix)]
#[tokio::test]
async fn each_client_has_its_own_server_by_default() {
    assert_eq!(starts(|_| {}, false).await, (3, 3));
}

#[cfg(unix)]
#[tokio::test]
async fn clients_share_a_server_when_it_is_set_to() {
    let share = |config: &mut McpServerConfig| config.share_connection = true;
    assert_eq!(starts(share, false).await, (1, 1));
}

#[cfg(unix)]
#[tokio::test]
async fn a_sleeping_server_starts_for_a_tool_call_only() {
    let sleep = |config: &mut McpServerConfig| config.sleep_after_minutes = Some(5);
    assert_eq!(starts(sleep, true).await, (1, 4));
    let both = |config: &mut McpServerConfig| {
        config.sleep_after_minutes = Some(5);
        config.share_connection = true;
    };
    // The check leaves the shared one running until it sleeps.
    assert_eq!(starts(both, true).await, (1, 1));
}
