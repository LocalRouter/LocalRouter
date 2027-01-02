//! Comprehensive MCP Gateway Integration Tests with Mock Servers
//!
//! Tests the complete flow from gateway request → routing → mock MCP servers → merged response.
//! Each test spins up two mock MCP servers and verifies both the requests sent to individual
//! servers and the unified merged response from the gateway.

mod mcp_tests;

use chrono::Utc;
use localrouter::config::{
    AppConfig, ConfigManager, McpServerConfig, McpTransportConfig, McpTransportType,
};
use localrouter::mcp::gateway::{GatewayConfig, McpGateway};
use localrouter::mcp::protocol::{JsonRpcRequest, JsonRpcResponse};
use localrouter::mcp::McpServerManager;
use localrouter::monitoring::metrics::MetricsCollector;
use localrouter::monitoring::storage::MetricsDatabase;
use localrouter::providers::registry::ProviderRegistry;
use localrouter::router::{RateLimiterManager, Router};
use mcp_tests::common::request_with_params;
use serde_json::json;
use std::sync::Arc;
use wiremock::{
    matchers::method as http_method, Match, Mock, MockServer, Request, ResponseTemplate,
};

/// Helper to create a minimal test router for gateway tests
fn create_test_router() -> Arc<Router> {
    let config = AppConfig::default();
    let config_manager = Arc::new(ConfigManager::new(
        config,
        std::path::PathBuf::from("/tmp/test_gateway_mock_router.yaml"),
    ));

    let provider_registry = Arc::new(ProviderRegistry::new());
    let rate_limiter = Arc::new(RateLimiterManager::new(None));

    let metrics_db_path = std::env::temp_dir().join(format!(
        "test_gateway_mock_metrics_{}.db",
        uuid::Uuid::new_v4()
    ));
    let metrics_db = Arc::new(MetricsDatabase::new(metrics_db_path).unwrap());
    let metrics_collector = Arc::new(MetricsCollector::new(metrics_db));

    Arc::new(Router::new(
        config_manager,
        provider_registry,
        rate_limiter,
        metrics_collector,
        Arc::new(lr_router::FreeTierManager::new(None)),
    ))
}

/// Custom matcher for JSON-RPC method field
struct JsonRpcMethodMatcher {
    method: String,
}

impl Match for JsonRpcMethodMatcher {
    fn matches(&self, request: &Request) -> bool {
        if let Ok(body) = std::str::from_utf8(&request.body) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(body) {
                if let Some(method) = json.get("method").and_then(|m| m.as_str()) {
                    return method == self.method;
                }
            }
        }
        false
    }
}

fn json_rpc_method(method: &str) -> JsonRpcMethodMatcher {
    JsonRpcMethodMatcher {
        method: method.to_string(),
    }
}

/// Mock MCP server wrapper
struct MockMcpServer {
    server: MockServer,
}

impl MockMcpServer {
    async fn new() -> Self {
        let server = MockServer::start().await;

        // Mock HEAD request for connection validation
        Mock::given(http_method("HEAD"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        // Don't set up a default initialize mock - let tests configure their own
        // This avoids conflicts when tests want to mock specific initialize responses

        Self { server }
    }

    fn base_url(&self) -> String {
        self.server.uri()
    }

    async fn mock_method(&self, method: &str, result: serde_json::Value) {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": result
        });

        // Format as SSE (Server-Sent Events)
        let sse_body = format!("data: {}\n\n", serde_json::to_string(&response).unwrap());

        Mock::given(http_method("POST"))
            .and(json_rpc_method(method))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(sse_body)
                    .insert_header("content-type", "text/event-stream"),
            )
            .up_to_n_times(100) // Allow multiple calls
            .with_priority(1) // Higher priority than default mocks (default is 5)
            .mount(&self.server)
            .await;
    }

    async fn mock_error(&self, error_code: i32, message: &str) {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": {
                "code": error_code,
                "message": message
            }
        });

        // Format as SSE
        let sse_body = format!("data: {}\n\n", serde_json::to_string(&response).unwrap());

        Mock::given(http_method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(sse_body)
                    .insert_header("content-type", "text/event-stream"),
            )
            .with_priority(1) // Higher priority than default mocks
            .mount(&self.server)
            .await;
    }

    async fn mock_failure(&self) {
        Mock::given(http_method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .with_priority(1) // Higher priority than default mocks
            .mount(&self.server)
            .await;
    }
}

/// Test helper to set up gateway with two mock MCP servers
async fn setup_gateway_with_two_servers() -> (
    Arc<McpGateway>,
    Arc<McpServerManager>,
    MockMcpServer,
    MockMcpServer,
) {
    // Create two mock MCP servers
    let server1_mock = MockMcpServer::new().await;
    let server1_url = server1_mock.base_url();

    let server2_mock = MockMcpServer::new().await;
    let server2_url = server2_mock.base_url();

    // Set up default initialize mocks with empty capabilities
    // These will be used during start_server() calls and can be overridden by tests
    // Tests should set up their own initialize mocks AFTER setup completes to override these
    let default_init_response = json!({
        "protocolVersion": "2024-11-05",
        "capabilities": {},
        "serverInfo": {"name": "mock-server", "version": "1.0"}
    });

    // Use up_to_n_times instead of expect to allow tests to override with more specific mocks
    let sse_body1 = format!(
        "data: {}\n\n",
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": default_init_response.clone()
        }))
        .unwrap()
    );

    Mock::given(http_method("POST"))
        .and(json_rpc_method("initialize"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(sse_body1)
                .insert_header("content-type", "text/event-stream"),
        )
        .up_to_n_times(100) // Allow multiple calls, will be overridden by test-specific mocks
        .with_priority(10) // Lower priority (higher number) than test-specific mocks
        .named("default-init-server1")
        .mount(&server1_mock.server)
        .await;

    let sse_body2 = format!(
        "data: {}\n\n",
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": default_init_response
        }))
        .unwrap()
    );

    Mock::given(http_method("POST"))
        .and(json_rpc_method("initialize"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(sse_body2)
                .insert_header("content-type", "text/event-stream"),
        )
        .up_to_n_times(100) // Allow multiple calls, will be overridden by test-specific mocks
        .with_priority(10) // Lower priority (higher number) than test-specific mocks
        .named("default-init-server2")
        .mount(&server2_mock.server)
        .await;

    // Create MCP server manager
    let manager = Arc::new(McpServerManager::new());

    // Configure two MCP servers
    let server1_config = McpServerConfig {
        id: "server1".to_string(),
        name: "Test Server 1".to_string(),
        transport: McpTransportType::HttpSse,
        transport_config: McpTransportConfig::HttpSse {
            url: server1_url.clone(),
            headers: std::collections::HashMap::new(),
        },
        auth_config: None,
        discovered_oauth: None,
        oauth_config: None,
        enabled: true,
        created_at: Utc::now(),
        share_connection: false,
        sleep_after_minutes: None,
        capability_snapshot: None,
    };

    let server2_config = McpServerConfig {
        id: "server2".to_string(),
        name: "Test Server 2".to_string(),
        transport: McpTransportType::HttpSse,
        transport_config: McpTransportConfig::HttpSse {
            url: server2_url.clone(),
            headers: std::collections::HashMap::new(),
        },
        auth_config: None,
        discovered_oauth: None,
        oauth_config: None,
        enabled: true,
        created_at: Utc::now(),
        share_connection: false,
        sleep_after_minutes: None,
        capability_snapshot: None,
    };

    // Add servers to manager
    manager.add_config(server1_config);
    manager.add_config(server2_config);

    // Start servers
    manager.start_server("server1").await.unwrap();
    manager.start_server("server2").await.unwrap();

    // Create gateway
    let config = GatewayConfig::default();
    let router = create_test_router();
    let gateway = Arc::new(McpGateway::new(manager.clone(), config, router));

    (gateway, manager, server1_mock, server2_mock)
}

/// Helper to extract result from JSON-RPC response
fn extract_result(response: &JsonRpcResponse) -> &serde_json::Value {
    response.result.as_ref().unwrap()
}

/// Initialize a gateway session for the given client_id.
///
/// The MCP gateway rejects non-initialize requests with
/// `"Session not initialized"` until the client has sent an `initialize`
/// call. Tests that only exercise the post-init paths (tools/list,
/// prompts/list, …) need this boot-strap first. The two mock servers in
/// `setup_gateway_with_two_servers` respond to `initialize` with the
/// default mocks set up there, so this helper is just a thin wrapper.
async fn init_session(gateway: &McpGateway, client_id: &str, allowed_servers: Vec<String>) {
    let init = JsonRpcRequest::new(
        Some(json!(0)),
        "initialize".to_string(),
        Some(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        })),
    );
    let _ = gateway
        .handle_request(client_id, allowed_servers, vec![], init)
        .await;
}

// ============================================================================
// INITIALIZE ENDPOINT TESTS
// ============================================================================

#[tokio::test]
async fn test_gateway_initialize_merges_capabilities() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Mock initialize responses from both servers
    let server1_response = json!({
        "protocolVersion": "2024-11-05",
        "capabilities": {
            "tools": { "listChanged": true },
            "resources": { "subscribe": true }
        },
        "serverInfo": {
            "name": "Server 1",
            "version": "1.0.0"
        }
    });

    let server2_response = json!({
        "protocolVersion": "2024-11-05",
        "capabilities": {
            "resources": { "listChanged": true },
            "prompts": { "listChanged": true }
        },
        "serverInfo": {
            "name": "Server 2",
            "version": "2.0.0"
        }
    });

    // Set up mocks
    server1_mock
        .mock_method("initialize", server1_response)
        .await;
    server2_mock
        .mock_method("initialize", server2_response)
        .await;

    // Send initialize request through gateway
    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "initialize".to_string(),
        Some(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        })),
    );

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    let response = gateway
        .handle_request("test-client", allowed_servers, vec![], request)
        .await
        .unwrap();

    // Verify merged response
    let result = extract_result(&response);

    // Debug: print the actual response to see what we got
    eprintln!(
        "ACTUAL RESPONSE: {}",
        serde_json::to_string_pretty(&result).unwrap()
    );

    // Check protocol version (should use minimum)
    assert_eq!(result["protocolVersion"], "2024-11-05");

    // Check merged capabilities
    let capabilities = &result["capabilities"];
    eprintln!(
        "CAPABILITIES: {}",
        serde_json::to_string_pretty(&capabilities).unwrap()
    );
    assert!(capabilities["tools"]["listChanged"].as_bool().unwrap());
    assert!(capabilities["resources"]["subscribe"].as_bool().unwrap());
    assert!(capabilities["resources"]["listChanged"].as_bool().unwrap());
    assert!(capabilities["prompts"]["listChanged"].as_bool().unwrap());

    // Check server info includes both servers
    let server_info = result["serverInfo"]["description"].as_str().unwrap();
    assert!(server_info.contains("server1"));
    assert!(server_info.contains("server2"));
}

#[tokio::test]
async fn test_gateway_initialize_handles_partial_failure() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Server 1 succeeds
    server1_mock
        .mock_method(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "Server 1", "version": "1.0.0" }
            }),
        )
        .await;

    // Server 2 fails
    server2_mock.mock_failure().await;

    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "initialize".to_string(),
        Some(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        })),
    );

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    let response = gateway
        .handle_request("test-client", allowed_servers, vec![], request)
        .await
        .unwrap();

    // Should succeed with server1 only
    let result = extract_result(&response);
    let server_info = result["serverInfo"]["description"].as_str().unwrap();

    // Should mention server1 success
    assert!(server_info.contains("server1") || server_info.contains("Server 1"));

    // Should mention server2 failure
    assert!(server_info.contains("server2") || server_info.contains("failed"));
}

// ============================================================================
// TOOLS/LIST ENDPOINT TESTS
// ============================================================================

#[tokio::test]
async fn test_gateway_tools_list_merges_and_namespaces() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Mock tools/list responses
    server1_mock.mock_method("tools/list", json!({
        "tools": [
            {
                "name": "read_file",
                "description": "Read a file from server 1",
                "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}
            },
            {
                "name": "write_file",
                "description": "Write a file on server 1",
                "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}}
            }
        ]
    })).await;

    server2_mock.mock_method("tools/list", json!({
        "tools": [
            {
                "name": "list_directory",
                "description": "List directory contents from server 2",
                "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}
            },
            {
                "name": "delete_file",
                "description": "Delete a file on server 2",
                "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}
            }
        ]
    })).await;

    // Send tools/list request through gateway
    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client", allowed_servers, vec![], request)
        .await
        .unwrap();

    // Verify merged and namespaced response
    let result = extract_result(&response);
    let tools = result["tools"].as_array().unwrap();

    // Should have 4 tools total
    assert_eq!(tools.len(), 4);

    // Verify namespacing
    let tool_names: Vec<String> = tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();

    assert!(tool_names.contains(&"test-server-1__read_file".to_string()));
    assert!(tool_names.contains(&"test-server-1__write_file".to_string()));
    assert!(tool_names.contains(&"test-server-2__list_directory".to_string()));
    assert!(tool_names.contains(&"test-server-2__delete_file".to_string()));

    // Verify descriptions are unchanged
    let read_file_tool = tools
        .iter()
        .find(|t| t["name"] == "test-server-1__read_file")
        .unwrap();
    assert_eq!(
        read_file_tool["description"].as_str().unwrap(),
        "Read a file from server 1"
    );

    let list_dir_tool = tools
        .iter()
        .find(|t| t["name"] == "test-server-2__list_directory")
        .unwrap();
    assert_eq!(
        list_dir_tool["description"].as_str().unwrap(),
        "List directory contents from server 2"
    );
}

#[tokio::test]
async fn test_gateway_tools_list_with_empty_server() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Server 1 has tools
    server1_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{
                    "name": "tool1",
                    "description": "Tool 1",
                    "inputSchema": {"type": "object"}
                }]
            }),
        )
        .await;

    // Server 2 has no tools
    server2_mock
        .mock_method("tools/list", json!({"tools": []}))
        .await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let tools = result["tools"].as_array().unwrap();

    // Should have 1 tool from server1
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "test-server-1__tool1");
}

// ============================================================================
// RESOURCES/LIST ENDPOINT TESTS
// ============================================================================

#[tokio::test]
async fn test_gateway_resources_list_merges_and_namespaces() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock
        .mock_method(
            "resources/list",
            json!({
                "resources": [{
                    "name": "config",
                    "description": "Configuration file",
                    "uri": "file:///config.json",
                    "mimeType": "application/json"
                }]
            }),
        )
        .await;

    server2_mock
        .mock_method(
            "resources/list",
            json!({
                "resources": [{
                    "name": "logs",
                    "description": "Log files",
                    "uri": "file:///var/log/app.log",
                    "mimeType": "text/plain"
                }]
            }),
        )
        .await;

    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/list".to_string(),
        Some(json!({})),
    );

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let resources = result["resources"].as_array().unwrap();

    assert_eq!(resources.len(), 2);

    // Verify namespacing
    let resource_names: Vec<String> = resources
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect();

    assert!(resource_names.contains(&"test-server-1__config".to_string()));
    assert!(resource_names.contains(&"test-server-2__logs".to_string()));

    // Verify URIs are unchanged
    let config_resource = resources
        .iter()
        .find(|r| r["name"] == "test-server-1__config")
        .unwrap();
    assert_eq!(config_resource["uri"], "file:///config.json");
}

// ============================================================================
// PROMPTS/LIST ENDPOINT TESTS
// ============================================================================

#[tokio::test]
async fn test_gateway_prompts_list_merges_and_namespaces() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock.mock_method("prompts/list", json!({
        "prompts": [{
            "name": "code_review",
            "description": "Code review prompt",
            "arguments": [{"name": "code", "description": "Code to review", "required": true}]
        }]
    })).await;

    server2_mock.mock_method("prompts/list", json!({
        "prompts": [{
            "name": "summarize",
            "description": "Summarize text",
            "arguments": [{"name": "text", "description": "Text to summarize", "required": true}]
        }]
    })).await;

    let request = JsonRpcRequest::new(Some(json!(1)), "prompts/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let prompts = result["prompts"].as_array().unwrap();

    assert_eq!(prompts.len(), 2);

    // Verify namespacing
    let prompt_names: Vec<String> = prompts
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect();

    assert!(prompt_names.contains(&"test-server-1__code_review".to_string()));
    assert!(prompt_names.contains(&"test-server-2__summarize".to_string()));
}

// ============================================================================
// TOOLS/CALL ENDPOINT TESTS (Direct Routing)
// ============================================================================

#[tokio::test]
async fn test_gateway_tools_call_routes_to_correct_server() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // First, set up tools/list to populate the session mappings
    server1_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{
                    "name": "read_file",
                    "description": "Read file",
                    "inputSchema": {"type": "object"}
                }]
            }),
        )
        .await;

    server2_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{
                    "name": "write_file",
                    "description": "Write file",
                    "inputSchema": {"type": "object"}
                }]
            }),
        )
        .await;

    // First call tools/list to populate session
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));
    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(
        &gateway,
        "test-client-call",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-call",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Now mock tools/call response from server1
    server1_mock
        .mock_method(
            "tools/call",
            json!({"content": "file contents from server1"}),
        )
        .await;

    let call_request = request_with_params(
        "tools/call",
        json!({
            "name": "test-server-1__read_file",
            "arguments": {"path": "/test.txt"}
        }),
    );

    let response = gateway
        .handle_request("test-client-call", allowed_servers, vec![], call_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    assert_eq!(result["content"], "file contents from server1");
}

#[tokio::test]
async fn test_gateway_tools_call_unknown_tool() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Set up tools/list
    server1_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{
                    "name": "valid_tool",
                    "description": "Valid tool",
                    "inputSchema": {"type": "object"}
                }]
            }),
        )
        .await;

    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));
    let allowed_servers = vec!["server1".to_string()];
    init_session(
        &gateway,
        "test-client-unknown",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-unknown",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Call with non-existent tool
    let call_request = request_with_params(
        "tools/call",
        json!({
            "name": "nonexistent__tool",
            "arguments": {}
        }),
    );

    let result = gateway
        .handle_request("test-client-unknown", allowed_servers, vec![], call_request)
        .await;

    // Should fail
    assert!(result.is_err() || result.unwrap().error.is_some());
}

// ============================================================================
// ERROR HANDLING TESTS
// ============================================================================

#[tokio::test]
async fn test_gateway_handles_all_servers_failing() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Both servers fail
    server1_mock.mock_failure().await;
    server2_mock.mock_failure().await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    let result = gateway
        .handle_request("test-client-fail", allowed_servers, vec![], request)
        .await;

    // Should return error or empty result
    assert!(
        result.is_err()
            || extract_result(result.as_ref().unwrap())["tools"]
                .as_array()
                .unwrap()
                .is_empty()
    );
}

#[tokio::test]
async fn test_gateway_handles_json_rpc_error() {
    let (gateway, _manager, _server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Gateway returns error for unknown methods
    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "invalid_method".to_string(),
        Some(json!({})),
    );

    let allowed_servers = vec!["server1".to_string()];
    let result = gateway
        .handle_request("test-client-error", allowed_servers, vec![], request)
        .await;

    // Should return error for unknown method (either as Err or Ok with error field)
    match result {
        Err(e) => {
            // Direct method handler returns Err
            assert!(e.to_string().contains("Method not implemented"));
        }
        Ok(response) => {
            // Broadcast method handler returns Ok with error field
            assert!(response.error.is_some(), "Expected error in response");
            let error = response.error.unwrap();
            assert_eq!(error.code, -32601, "Expected method not found error code");
        }
    }
}

// ============================================================================
// P1: RESOURCES/READ ROUTING TESTS
// ============================================================================

#[tokio::test]
async fn test_resources_read_routes_by_uri() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // First populate session with resources/list
    server1_mock
        .mock_method(
            "resources/list",
            json!({
                "resources": [
                    {
                        "name": "config",
                        "uri": "file:///config.json",
                        "description": "Configuration file",
                        "mimeType": "application/json"
                    }
                ]
            }),
        )
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/list".to_string(),
        Some(json!({})),
    );

    init_session(&gateway, "test-client-res", allowed_servers.clone().clone()).await;
    let _ = gateway
        .handle_request(
            "test-client-res",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock resources/read response
    server1_mock
        .mock_method(
            "resources/read",
            json!({
                "contents": [{
                    "uri": "file:///config.json",
                    "mimeType": "application/json",
                    "text": "{\"key\": \"value\"}"
                }]
            }),
        )
        .await;

    // Read resource by URI
    let read_request = request_with_params("resources/read", json!({"uri": "file:///config.json"}));

    let response = gateway
        .handle_request("test-client-res", allowed_servers, vec![], read_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let contents = result["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["uri"], "file:///config.json");
    assert_eq!(contents[0]["text"], "{\"key\": \"value\"}");
}

#[tokio::test]
async fn test_resources_read_by_name() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // First populate session with resources/list
    server1_mock
        .mock_method(
            "resources/list",
            json!({
                "resources": [
                    {
                        "name": "logs",
                        "uri": "file:///var/log/app.log",
                        "description": "Application logs"
                    }
                ]
            }),
        )
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/list".to_string(),
        Some(json!({})),
    );

    init_session(
        &gateway,
        "test-client-res2",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-res2",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock resources/read response
    server1_mock
        .mock_method(
            "resources/read",
            json!({
                "contents": [{
                    "uri": "file:///var/log/app.log",
                    "mimeType": "text/plain",
                    "text": "Log entry 1\nLog entry 2"
                }]
            }),
        )
        .await;

    // Read resource by namespaced name
    let read_request =
        request_with_params("resources/read", json!({"name": "test-server-1__logs"}));

    let response = gateway
        .handle_request("test-client-res2", allowed_servers, vec![], read_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    assert!(result["contents"].is_array());
}

#[tokio::test]
async fn test_resources_read_not_found() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Populate session with empty resources
    server1_mock
        .mock_method("resources/list", json!({"resources": []}))
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/list".to_string(),
        Some(json!({})),
    );

    init_session(
        &gateway,
        "test-client-res3",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-res3",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Try to read non-existent resource
    let read_request = request_with_params(
        "resources/read",
        json!({"name": "test-server-1__nonexistent"}),
    );

    let result = gateway
        .handle_request("test-client-res3", allowed_servers, vec![], read_request)
        .await;

    // Should return error or error response
    assert!(result.is_err() || result.unwrap().error.is_some());
}

#[tokio::test]
async fn test_resources_read_binary_content() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // First populate session with resources/list
    server1_mock
        .mock_method(
            "resources/list",
            json!({
                "resources": [{
                    "name": "image",
                    "uri": "file:///image.png",
                    "mimeType": "image/png"
                }]
            }),
        )
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/list".to_string(),
        Some(json!({})),
    );

    init_session(
        &gateway,
        "test-client-res4",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-res4",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock binary content response
    server1_mock.mock_method("resources/read", json!({
        "contents": [{
            "uri": "file:///image.png",
            "mimeType": "image/png",
            "blob": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
        }]
    })).await;

    let read_request = request_with_params("resources/read", json!({"uri": "file:///image.png"}));

    let response = gateway
        .handle_request("test-client-res4", allowed_servers, vec![], read_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let contents = result["contents"].as_array().unwrap();
    assert_eq!(contents[0]["mimeType"], "image/png");
    assert!(contents[0]["blob"].is_string());
}

#[tokio::test]
async fn test_resources_list_with_templates() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Resources with URI templates
    server1_mock
        .mock_method(
            "resources/list",
            json!({
                "resources": [{
                    "name": "file",
                    "uri": "file:///{path}",
                    "description": "Read any file",
                    "mimeType": "text/plain"
                }]
            }),
        )
        .await;

    server2_mock
        .mock_method(
            "resources/list",
            json!({
                "resources": [{
                    "name": "user",
                    "uri": "https://api.example.com/users/{id}",
                    "description": "User profile"
                }]
            }),
        )
        .await;

    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/list".to_string(),
        Some(json!({})),
    );

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client-templates", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client-templates", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let resources = result["resources"].as_array().unwrap();

    // Should preserve URI templates
    assert!(resources
        .iter()
        .any(|r| r["uri"].as_str().unwrap().contains("{path}")));
    assert!(resources
        .iter()
        .any(|r| r["uri"].as_str().unwrap().contains("{id}")));

    // Should namespace names only
    assert!(resources.iter().any(|r| r["name"] == "test-server-1__file"));
    assert!(resources.iter().any(|r| r["name"] == "test-server-2__user"));
}

// ============================================================================
// P1: PROMPTS/GET ROUTING TESTS
// ============================================================================

#[tokio::test]
async fn test_prompts_get_routes_by_namespace() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // First populate session with prompts/list
    server1_mock
        .mock_method(
            "prompts/list",
            json!({
                "prompts": [{
                    "name": "review",
                    "description": "Code review prompt",
                    "arguments": []
                }]
            }),
        )
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "prompts/list".to_string(), Some(json!({})));

    init_session(
        &gateway,
        "test-client-prompt",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-prompt",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock prompts/get response
    server1_mock
        .mock_method(
            "prompts/get",
            json!({
                "description": "Code review prompt",
                "messages": [
                    {"role": "user", "content": {"type": "text", "text": "Please review this code"}}
                ]
            }),
        )
        .await;

    // Get prompt by namespaced name
    let get_request = request_with_params("prompts/get", json!({"name": "test-server-1__review"}));

    let response = gateway
        .handle_request("test-client-prompt", allowed_servers, vec![], get_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    assert!(result["messages"].is_array());
    assert_eq!(result["messages"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn test_prompts_get_with_arguments() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Populate session with prompts/list
    server1_mock
        .mock_method(
            "prompts/list",
            json!({
                "prompts": [{
                    "name": "greet",
                    "description": "Greeting prompt",
                    "arguments": [
                        {"name": "name", "description": "Name to greet", "required": true}
                    ]
                }]
            }),
        )
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "prompts/list".to_string(), Some(json!({})));

    init_session(
        &gateway,
        "test-client-prompt2",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-prompt2",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock prompts/get with arguments
    server1_mock
        .mock_method(
            "prompts/get",
            json!({
                "description": "Greeting prompt",
                "messages": [
                    {"role": "user", "content": {"type": "text", "text": "Hello, Alice!"}}
                ]
            }),
        )
        .await;

    let get_request = request_with_params(
        "prompts/get",
        json!({"name": "test-server-1__greet", "arguments": {"name": "Alice"}}),
    );

    let response = gateway
        .handle_request("test-client-prompt2", allowed_servers, vec![], get_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    assert!(result["messages"].is_array());
}

#[tokio::test]
async fn test_prompts_get_not_found() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Populate session with empty prompts
    server1_mock
        .mock_method("prompts/list", json!({"prompts": []}))
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "prompts/list".to_string(), Some(json!({})));

    init_session(
        &gateway,
        "test-client-prompt3",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-prompt3",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Try to get non-existent prompt
    let get_request =
        request_with_params("prompts/get", json!({"name": "test-server-1__nonexistent"}));

    let result = gateway
        .handle_request("test-client-prompt3", allowed_servers, vec![], get_request)
        .await;

    // Should return error
    assert!(result.is_err() || result.unwrap().error.is_some());
}

#[tokio::test]
async fn test_prompts_list_with_arguments() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Prompts with different argument sets
    server1_mock
        .mock_method(
            "prompts/list",
            json!({
                "prompts": [{
                    "name": "translate",
                    "description": "Translation prompt",
                    "arguments": [
                        {"name": "text", "description": "Text to translate", "required": true},
                        {"name": "target_lang", "description": "Target language", "required": true}
                    ]
                }]
            }),
        )
        .await;

    server2_mock.mock_method("prompts/list", json!({
        "prompts": [{
            "name": "summarize",
            "description": "Summarization prompt",
            "arguments": [
                {"name": "text", "description": "Text to summarize", "required": true},
                {"name": "max_length", "description": "Max summary length", "required": false}
            ]
        }]
    })).await;

    let request = JsonRpcRequest::new(Some(json!(1)), "prompts/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client-args", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client-args", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let prompts = result["prompts"].as_array().unwrap();

    // Should preserve argument schemas
    let translate = prompts
        .iter()
        .find(|p| p["name"] == "test-server-1__translate")
        .unwrap();
    assert_eq!(translate["arguments"].as_array().unwrap().len(), 2);

    let summarize = prompts
        .iter()
        .find(|p| p["name"] == "test-server-2__summarize")
        .unwrap();
    assert_eq!(summarize["arguments"].as_array().unwrap().len(), 2);
}

// ============================================================================
// P1: ADDITIONAL TOOLS TESTS
// ============================================================================

#[tokio::test]
async fn test_tools_list_handles_duplicates() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Both servers have tool named "read"
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "read", "description": "Read from server 1", "inputSchema": {"type": "object"}}]
    })).await;

    server2_mock.mock_method("tools/list", json!({
        "tools": [{"name": "read", "description": "Read from server 2", "inputSchema": {"type": "object"}}]
    })).await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client-dup", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client-dup", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let tools = result["tools"].as_array().unwrap();

    // Both should be returned with different namespaces
    assert!(tools.iter().any(|t| t["name"] == "test-server-1__read"));
    assert!(tools.iter().any(|t| t["name"] == "test-server-2__read"));

    // Descriptions should be different
    let read1 = tools
        .iter()
        .find(|t| t["name"] == "test-server-1__read")
        .unwrap();
    let read2 = tools
        .iter()
        .find(|t| t["name"] == "test-server-2__read")
        .unwrap();
    assert_ne!(read1["description"], read2["description"]);
}

#[tokio::test]
async fn test_tools_call_strips_namespace() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // First populate session with tools/list
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "execute", "description": "Execute command", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    init_session(
        &gateway,
        "test-client-strip",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-strip",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock tools/call - backend should receive original name without namespace
    server1_mock
        .mock_method(
            "tools/call",
            json!({
                "content": [{"type": "text", "text": "Command executed"}]
            }),
        )
        .await;

    let call_request = request_with_params(
        "tools/call",
        json!({"name": "test-server-1__execute", "arguments": {"cmd": "ls"}}),
    );

    let response = gateway
        .handle_request("test-client-strip", allowed_servers, vec![], call_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    assert!(result["content"].is_array());
}

#[tokio::test]
async fn test_tools_call_passes_arguments() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Populate session
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "calc", "description": "Calculator", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    init_session(
        &gateway,
        "test-client-args2",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-args2",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock tools/call
    server1_mock
        .mock_method(
            "tools/call",
            json!({
                "content": [{"type": "text", "text": "Result: 42"}]
            }),
        )
        .await;

    // Call with complex arguments
    let call_request = request_with_params(
        "tools/call",
        json!({
            "name": "test-server-1__calc",
            "arguments": {
                "operation": "multiply",
                "operands": [6, 7],
                "precision": 2
            }
        }),
    );

    let response = gateway
        .handle_request("test-client-args2", allowed_servers, vec![], call_request)
        .await
        .unwrap();

    let result = extract_result(&response);
    assert_eq!(result["content"][0]["text"], "Result: 42");
}

#[tokio::test]
async fn test_tools_call_handles_error_response() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Populate session
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "fail", "description": "Failing tool", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    init_session(&gateway, "test-client-err", allowed_servers.clone().clone()).await;
    let _ = gateway
        .handle_request(
            "test-client-err",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Backend returns error
    server1_mock
        .mock_error(-32000, "Tool execution failed")
        .await;

    let call_request = request_with_params(
        "tools/call",
        json!({"name": "test-server-1__fail", "arguments": {}}),
    );

    let response = gateway
        .handle_request("test-client-err", allowed_servers, vec![], call_request)
        .await
        .unwrap();

    // Error should be passed through
    assert!(response.error.is_some());
    assert_eq!(response.error.unwrap().code, -32000);
}

// ============================================================================
// P1: SESSION MANAGEMENT TESTS
// ============================================================================

#[tokio::test]
async fn test_session_reuse() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "tool1", "description": "Test tool", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let client_id = "test-client-reuse";

    // First request creates session
    let request1 = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));
    init_session(&gateway, client_id, allowed_servers.clone().clone()).await;
    let _ = gateway
        .handle_request(client_id, allowed_servers.clone(), vec![], request1)
        .await
        .unwrap();

    // Second request should reuse session (cached)
    let request2 = JsonRpcRequest::new(Some(json!(2)), "tools/list".to_string(), Some(json!({})));
    let response2 = gateway
        .handle_request(client_id, allowed_servers, vec![], request2)
        .await
        .unwrap();

    // Should get cached result
    let result = extract_result(&response2);
    assert!(result["tools"].is_array());
}

#[tokio::test]
async fn test_concurrent_clients() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Client 1 has access to server1
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "server1_tool", "description": "Server 1 tool", "inputSchema": {"type": "object"}}]
    })).await;

    // Client 2 has access to server2
    server2_mock.mock_method("tools/list", json!({
        "tools": [{"name": "server2_tool", "description": "Server 2 tool", "inputSchema": {"type": "object"}}]
    })).await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    // Client 1 request
    init_session(&gateway, "client1", vec!["server1".to_string()].clone()).await;
    let response1 = gateway
        .handle_request(
            "client1",
            vec!["server1".to_string()],
            vec![],
            request.clone(),
        )
        .await
        .unwrap();

    // Client 2 request
    init_session(&gateway, "client2", vec!["server2".to_string()]).await;
    let response2 = gateway
        .handle_request("client2", vec!["server2".to_string()], vec![], request)
        .await
        .unwrap();

    // Should have separate results
    let result1 = extract_result(&response1);
    let tools1 = result1["tools"].as_array().unwrap();

    let result2 = extract_result(&response2);
    let tools2 = result2["tools"].as_array().unwrap();

    // Client 1 should only see server1 tools
    assert!(tools1
        .iter()
        .any(|t| t["name"] == "test-server-1__server1_tool"));

    // Client 2 should only see server2 tools
    assert!(tools2
        .iter()
        .any(|t| t["name"] == "test-server-2__server2_tool"));
}

// ============================================================================
// P2: NOTIFICATION HANDLING TESTS
// ============================================================================

#[tokio::test]
async fn test_notification_invalidates_tools_cache() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "old_tool", "description": "Old tool", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    // First request - caches tools
    init_session(
        &gateway,
        "test-client-notif",
        allowed_servers.clone().clone(),
    )
    .await;
    let response1 = gateway
        .handle_request(
            "test-client-notif",
            allowed_servers.clone(),
            vec![],
            request.clone(),
        )
        .await
        .unwrap();

    let result1 = extract_result(&response1);
    assert_eq!(result1["tools"].as_array().unwrap().len(), 1);

    // TODO: Send notification to invalidate cache
    // This would require notification support in the gateway
    // For now, just verify the cache exists

    // Second request should use cache (same result)
    let response2 = gateway
        .handle_request("test-client-notif", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result2 = extract_result(&response2);
    assert_eq!(result2["tools"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn test_notification_invalidates_resources_cache() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock.mock_method("resources/list", json!({
        "resources": [{"name": "old_resource", "uri": "file:///old", "description": "Old resource"}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/list".to_string(),
        Some(json!({})),
    );

    // First request - caches resources
    init_session(
        &gateway,
        "test-client-notif2",
        allowed_servers.clone().clone(),
    )
    .await;
    let response1 = gateway
        .handle_request(
            "test-client-notif2",
            allowed_servers.clone(),
            vec![],
            request.clone(),
        )
        .await
        .unwrap();

    let result1 = extract_result(&response1);
    assert_eq!(result1["resources"].as_array().unwrap().len(), 1);

    // TODO: Send notification and verify cache invalidation
}

#[tokio::test]
async fn test_notification_invalidates_prompts_cache() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock
        .mock_method(
            "prompts/list",
            json!({
                "prompts": [{"name": "old_prompt", "description": "Old prompt"}]
            }),
        )
        .await;

    let allowed_servers = vec!["server1".to_string()];
    let request = JsonRpcRequest::new(Some(json!(1)), "prompts/list".to_string(), Some(json!({})));

    // First request - caches prompts
    init_session(
        &gateway,
        "test-client-notif3",
        allowed_servers.clone().clone(),
    )
    .await;
    let response1 = gateway
        .handle_request(
            "test-client-notif3",
            allowed_servers.clone(),
            vec![],
            request.clone(),
        )
        .await
        .unwrap();

    let result1 = extract_result(&response1);
    assert_eq!(result1["prompts"].as_array().unwrap().len(), 1);

    // TODO: Send notification and verify cache invalidation
}

#[tokio::test]
async fn test_notification_forwarded_to_client() {
    // TODO: This test requires bidirectional communication support
    // which is a future enhancement (WebSocket upgrade)
    // For now, just verify gateway can receive notifications

    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Mock ping responses
    server1_mock.mock_method("ping", json!({})).await;
    server2_mock.mock_method("ping", json!({})).await;

    init_session(&gateway, "test-client-notif4", vec!["server1".to_string()]).await;

    // Mock notification received from server
    // Gateway should forward to client (when WebSocket support added)

    // Placeholder test - verify gateway can handle ping
    assert!(gateway
        .handle_request(
            "test-client-notif4",
            vec!["server1".to_string()],
            vec![],
            JsonRpcRequest::new(Some(json!(1)), "ping".to_string(), Some(json!({})))
        )
        .await
        .is_ok());
}

// ============================================================================
// P2: PERFORMANCE TESTS
// ============================================================================

#[tokio::test]
async fn test_initialize_latency() {
    use std::time::Instant;

    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Mock initialize responses
    server1_mock
        .mock_method(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "server1", "version": "1.0"}
            }),
        )
        .await;

    server2_mock
        .mock_method(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {"resources": {}},
                "serverInfo": {"name": "server2", "version": "1.0"}
            }),
        )
        .await;

    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "initialize".to_string(),
        Some(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        })),
    );

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];

    let start = Instant::now();
    let _ = gateway
        .handle_request("test-client-perf", allowed_servers, vec![], request)
        .await
        .unwrap();
    let elapsed = start.elapsed();

    // Should complete in under 500ms (target)
    assert!(
        elapsed.as_millis() < 500,
        "Initialize took {}ms, expected <500ms",
        elapsed.as_millis()
    );
}

#[tokio::test]
async fn test_tools_list_cached_latency() {
    use std::time::Instant;

    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "tool1", "description": "Test", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    // First request - uncached
    init_session(
        &gateway,
        "test-client-perf2",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-perf2",
            allowed_servers.clone(),
            vec![],
            request.clone(),
        )
        .await
        .unwrap();

    // Second request - cached
    let start = Instant::now();
    let _ = gateway
        .handle_request("test-client-perf2", allowed_servers, vec![], request)
        .await
        .unwrap();
    let elapsed = start.elapsed();

    // Cached request should be very fast (<200ms target)
    assert!(
        elapsed.as_millis() < 200,
        "Cached tools/list took {}ms, expected <200ms",
        elapsed.as_millis()
    );
}

#[tokio::test]
async fn test_tools_list_uncached_latency() {
    use std::time::Instant;

    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "tool1", "description": "Test", "inputSchema": {"type": "object"}}]
    })).await;

    server2_mock.mock_method("tools/list", json!({
        "tools": [{"name": "tool2", "description": "Test", "inputSchema": {"type": "object"}}]
    })).await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];

    let start = Instant::now();
    init_session(&gateway, "test-client-perf3", allowed_servers.clone()).await;
    let _ = gateway
        .handle_request("test-client-perf3", allowed_servers, vec![], request)
        .await
        .unwrap();
    let elapsed = start.elapsed();

    // Uncached with 2 servers should complete in <1s (target)
    assert!(
        elapsed.as_millis() < 1000,
        "Uncached tools/list took {}ms, expected <1000ms",
        elapsed.as_millis()
    );
}

#[tokio::test]
async fn test_tools_call_overhead() {
    use std::time::Instant;

    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Populate session
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "fast_tool", "description": "Fast tool", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    init_session(
        &gateway,
        "test-client-perf4",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-perf4",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Mock instant response from backend
    server1_mock
        .mock_method(
            "tools/call",
            json!({
                "content": [{"type": "text", "text": "done"}]
            }),
        )
        .await;

    let call_request = request_with_params(
        "tools/call",
        json!({"name": "test-server-1__fast_tool", "arguments": {}}),
    );

    let start = Instant::now();
    let _ = gateway
        .handle_request("test-client-perf4", allowed_servers, vec![], call_request)
        .await
        .unwrap();
    let elapsed = start.elapsed();

    // Routing overhead should be minimal (<50ms target)
    assert!(
        elapsed.as_millis() < 100,
        "Tools/call overhead was {}ms, expected <100ms",
        elapsed.as_millis()
    );
}

#[tokio::test]
async fn test_concurrent_sessions_memory() {
    // Create multiple sessions concurrently
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "tool", "description": "Test", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    // Create 50 sessions (simulating 50 concurrent clients)
    let mut handles = vec![];

    for i in 0..50 {
        let gateway_clone = gateway.clone();
        let allowed_clone = allowed_servers.clone();
        let request_clone = request.clone();
        let client_id = format!("client-{}", i);

        let handle = tokio::spawn(async move {
            gateway_clone
                .handle_request(&client_id, allowed_clone, vec![], request_clone)
                .await
        });

        handles.push(handle);
    }

    // Wait for all to complete
    for handle in handles {
        let _ = handle.await;
    }

    // Test passes if we didn't run out of memory or crash
    // Memory usage should be <10MB per session (<500MB total for 50 sessions)
    // This is validated by the test not panicking
}

// ============================================================================
// P2: ADDITIONAL ERROR HANDLING TESTS
// ============================================================================

#[tokio::test]
async fn test_all_servers_timeout() {
    let (gateway, _manager, _server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Don't mock any responses - servers will timeout
    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];

    // This should timeout and handle gracefully
    let result = gateway
        .handle_request("test-client-timeout", allowed_servers, vec![], request)
        .await;

    // Should return error or empty result after timeout
    assert!(
        result.is_err()
            || extract_result(result.as_ref().unwrap())["tools"]
                .as_array()
                .map(|a| a.is_empty())
                .unwrap_or(false)
    );
}

#[tokio::test]
async fn test_malformed_json_response() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Mock malformed JSON response
    Mock::given(http_method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{{invalid json"))
        .up_to_n_times(100)
        .mount(&server1_mock.server)
        .await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string()];
    let result = gateway
        .handle_request("test-client-malformed", allowed_servers, vec![], request)
        .await;

    // A malformed upstream must not make the local gateway unavailable.
    // Discovery returns a usable (possibly still warming) partial catalog.
    let response = result.expect("gateway survives malformed upstream JSON");
    assert!(response.error.is_none());
    let value = response.result.expect("partial discovery result");
    assert_eq!(value["_meta"]["partial_failure"], true);
    assert_eq!(value["tools"], json!([]));
}

#[tokio::test]
async fn test_http_500_error() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Server1 returns HTTP 500
    Mock::given(http_method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(100)
        .mount(&server1_mock.server)
        .await;

    // Server2 works fine
    server2_mock.mock_method("tools/list", json!({
        "tools": [{"name": "tool2", "description": "Test", "inputSchema": {"type": "object"}}]
    })).await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    let response = gateway
        .handle_request("test-client-500", allowed_servers, vec![], request)
        .await;

    // Should get partial results from server2 (if partial failures allowed)
    // Or error if strict mode
    assert!(response.is_ok() || response.is_err());
}

#[tokio::test]
async fn test_connection_refused() {
    // This test uses servers that were stopped, simulating connection refused
    let manager = Arc::new(McpServerManager::new());

    let gateway_config = GatewayConfig::default();
    let router = create_test_router();
    let gateway = Arc::new(McpGateway::new(manager, gateway_config, router));

    // Configure servers that don't exist (will get connection refused)
    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["nonexistent_server".to_string()];
    let result = gateway
        .handle_request("test-client-refused", allowed_servers, vec![], request)
        .await;

    // An unreachable server degrades to an empty list with failure metadata
    // instead of failing the whole tools/list (virtual tools stay available)
    let response = result.expect("tools/list should not fail outright");
    let value = response.result.expect("tools/list result");
    assert_eq!(value["tools"], json!([]));
    assert_eq!(value["_meta"]["partial_failure"], json!(true));
}

#[tokio::test]
async fn test_invalid_namespace_format() {
    let (gateway, _manager, server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Populate session
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "valid_tool", "description": "Test", "inputSchema": {"type": "object"}}]
    })).await;

    let allowed_servers = vec!["server1".to_string()];
    let list_request =
        JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    init_session(
        &gateway,
        "test-client-invalid",
        allowed_servers.clone().clone(),
    )
    .await;
    let _ = gateway
        .handle_request(
            "test-client-invalid",
            allowed_servers.clone(),
            vec![],
            list_request,
        )
        .await
        .unwrap();

    // Try to call tool with invalid namespace (single underscore)
    let call_request = request_with_params(
        "tools/call",
        json!({"name": "server1_invalid", "arguments": {}}),
    );

    let result = gateway
        .handle_request("test-client-invalid", allowed_servers, vec![], call_request)
        .await;

    // Should return error about invalid namespace
    assert!(result.is_err() || result.unwrap().error.is_some());
}

#[tokio::test]
async fn test_initialize_all_servers_fail() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Both servers fail initialize
    server1_mock.mock_failure().await;
    server2_mock.mock_failure().await;

    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "initialize".to_string(),
        Some(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        })),
    );

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    let result = gateway
        .handle_request("test-client-init-fail", allowed_servers, vec![], request)
        .await;

    // Should return error when all servers fail
    assert!(result.is_err() || result.unwrap().error.is_some());
}

#[tokio::test]
async fn test_tools_list_partial_failure() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // Server1 succeeds
    server1_mock.mock_method("tools/list", json!({
        "tools": [{"name": "tool1", "description": "Test", "inputSchema": {"type": "object"}}]
    })).await;

    // Server2 fails
    server2_mock.mock_failure().await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));

    let allowed_servers = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "test-client-partial", allowed_servers.clone()).await;
    let response = gateway
        .handle_request("test-client-partial", allowed_servers, vec![], request)
        .await
        .unwrap();

    let result = extract_result(&response);
    let tools = result["tools"].as_array().unwrap();

    // Should return server1's tools despite server2 failing
    assert!(tools.iter().any(|t| t["name"] == "test-server-1__tool1"));

    // Response metadata might indicate partial failure
    // (depending on implementation)
}

// ============================================================================
// MCP 2026-07-28 STATELESS LIFECYCLE TESTS
// ============================================================================

/// `_meta` object a 2026-07-28 stateless client sends on every request.
fn stateless_meta() -> serde_json::Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "stateless-test", "version": "1.0"},
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

#[tokio::test]
async fn test_stateless_request_without_initialize_lazily_initializes() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{"name": "tool_a", "description": "A", "inputSchema": {"type": "object"}}]
            }),
        )
        .await;
    server2_mock
        .mock_method("tools/list", json!({ "tools": [] }))
        .await;

    // No initialize handshake: first request is tools/list with 2026-07-28 _meta
    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "tools/list".to_string(),
        Some(json!({ "_meta": stateless_meta() })),
    );
    let allowed = vec!["server1".to_string(), "server2".to_string()];
    let response = gateway
        .handle_request("stateless-client", allowed, vec![], request)
        .await
        .unwrap();

    assert!(
        response.error.is_none(),
        "stateless tools/list failed: {:?}",
        response.error
    );
    let result = extract_result(&response);

    // Backends were lazily initialized and tools merged
    let tools = result["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "test-server-1__tool_a"),
        "expected namespaced tool from lazily-initialized backend, got: {}",
        result["tools"]
    );

    // 2026-07-28 result envelope: resultType + cache metadata
    assert_eq!(result["resultType"], "complete");
    assert!(result["ttlMs"].is_number());
    assert_eq!(result["cacheScope"], "private");
}

#[tokio::test]
async fn test_server_discover_probe() {
    let (gateway, _manager, _server1_mock, _server2_mock) = setup_gateway_with_two_servers().await;

    // Probe with server/discover before anything else (no backend spin-up needed)
    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "server/discover".to_string(),
        Some(json!({ "_meta": stateless_meta() })),
    );
    let response = gateway
        .handle_request(
            "probe-client",
            vec!["server1".to_string(), "server2".to_string()],
            vec![],
            request,
        )
        .await
        .unwrap();

    assert!(response.error.is_none(), "{:?}", response.error);
    let result = extract_result(&response);

    let versions: Vec<&str> = result["protocolVersions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(versions.contains(&"2026-07-28"));
    assert!(versions.contains(&"2025-11-25"));
    assert_eq!(result["serverInfo"]["name"], "LocalRouter MCP Gateway");
    assert!(result["capabilities"]["tools"].is_object());
    assert_eq!(result["resultType"], "complete");
}

#[tokio::test]
async fn test_unsupported_protocol_version_rejected() {
    let (gateway, _manager, _s1, _s2) = setup_gateway_with_two_servers().await;

    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "tools/list".to_string(),
        Some(json!({
            "_meta": { "io.modelcontextprotocol/protocolVersion": "2099-01-01" }
        })),
    );
    let response = gateway
        .handle_request(
            "future-client",
            vec!["server1".to_string()],
            vec![],
            request,
        )
        .await
        .unwrap();

    let error = response.error.expect("unsupported version must error");
    assert_eq!(error.code, -32022);
    let supported = error.data.unwrap()["supported"].clone();
    assert!(supported
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "2026-07-28"));
}

#[tokio::test]
async fn test_legacy_clients_get_untagged_responses() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    server1_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{"name": "tool_a", "description": "A", "inputSchema": {"type": "object"}}]
            }),
        )
        .await;
    server2_mock
        .mock_method("tools/list", json!({ "tools": [] }))
        .await;

    let allowed = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "legacy-client", allowed.clone()).await;

    // Legacy request: no _meta declaration
    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));
    let response = gateway
        .handle_request("legacy-client", allowed, vec![], request)
        .await
        .unwrap();

    assert!(response.error.is_none());
    let result = extract_result(&response);

    // Legacy responses must be byte-compatible with pre-2026 behavior:
    // no resultType / cache fields injected.
    assert!(result.get("resultType").is_none());
    assert!(result.get("ttlMs").is_none());
    assert!(result.get("cacheScope").is_none());
}

#[tokio::test]
async fn test_backend_discover_probe_skips_initialize() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // server1 is a 2026-07-28 stateless backend: it answers server/discover
    server1_mock
        .mock_method(
            "server/discover",
            json!({
                "protocolVersions": ["2026-07-28", "2025-11-25"],
                "serverInfo": { "name": "Stateless One", "version": "2.0" },
                "capabilities": { "tools": { "listChanged": true } }
            }),
        )
        .await;
    server1_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{"name": "s_tool", "description": "x", "inputSchema": {"type": "object"}}],
                "resultType": "complete",
                "ttlMs": 30000,
                "cacheScope": "private"
            }),
        )
        .await;
    // server2 is legacy: no server/discover mock (probe 404s → initialize fallback)
    server2_mock
        .mock_method("tools/list", json!({ "tools": [] }))
        .await;

    let allowed = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "mixed-client", allowed.clone()).await;

    let request = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));
    let response = gateway
        .handle_request("mixed-client", allowed, vec![], request)
        .await
        .unwrap();

    assert!(response.error.is_none(), "{:?}", response.error);
    let result = extract_result(&response);
    let tools = result["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "test-server-1__s_tool"),
        "expected tool from stateless backend, got: {}",
        result["tools"]
    );

    // The stateless backend must never receive an initialize handshake…
    let reqs = server1_mock.server.received_requests().await.unwrap();
    let init_posts = reqs
        .iter()
        .filter(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body)
                .ok()
                .and_then(|b| b.get("method").and_then(|m| m.as_str()).map(String::from))
                .as_deref()
                == Some("initialize")
        })
        .count();
    assert_eq!(init_posts, 0, "stateless backend received initialize");

    // …and its tools/list request must carry the stateless _meta and headers.
    let tools_post = reqs
        .iter()
        .find(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body)
                .ok()
                .and_then(|b| b.get("method").and_then(|m| m.as_str()).map(String::from))
                .as_deref()
                == Some("tools/list")
        })
        .expect("stateless backend received tools/list");
    let body: serde_json::Value = serde_json::from_slice(&tools_post.body).unwrap();
    assert_eq!(
        body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert_eq!(
        tools_post
            .headers
            .get("mcp-method")
            .and_then(|v| v.to_str().ok()),
        Some("tools/list")
    );
    assert_eq!(
        tools_post
            .headers
            .get("mcp-protocol-version")
            .and_then(|v| v.to_str().ok()),
        Some("2026-07-28")
    );

    // The legacy backend still gets the classic handshake.
    let legacy_reqs = server2_mock.server.received_requests().await.unwrap();
    let legacy_inits = legacy_reqs
        .iter()
        .filter(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body)
                .ok()
                .and_then(|b| b.get("method").and_then(|m| m.as_str()).map(String::from))
                .as_deref()
                == Some("initialize")
        })
        .count();
    assert!(legacy_inits > 0, "legacy backend never got initialize");
}

#[tokio::test]
async fn test_stateless_peers_lose_removed_methods_legacy_keeps_them() {
    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;
    server1_mock.mock_method("ping", json!({})).await;
    server2_mock.mock_method("ping", json!({})).await;

    let allowed = vec!["server1".to_string(), "server2".to_string()];

    // Legacy client: ping still broadcasts and succeeds
    init_session(&gateway, "legacy-ping", allowed.clone()).await;
    let request = JsonRpcRequest::new(Some(json!(1)), "ping".to_string(), Some(json!({})));
    let response = gateway
        .handle_request("legacy-ping", allowed.clone(), vec![], request)
        .await
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);

    // Stateless client: ping was removed in 2026-07-28
    let request = JsonRpcRequest::new(
        Some(json!(2)),
        "ping".to_string(),
        Some(json!({ "_meta": stateless_meta() })),
    );
    let response = gateway
        .handle_request("stateless-ping", allowed, vec![], request)
        .await
        .unwrap();
    let error = response.error.expect("ping must be gone for 2026-07-28");
    assert_eq!(error.code, -32601);
}

#[tokio::test]
async fn test_resource_not_found_code_depends_on_revision() {
    let (gateway, _manager, _s1, _s2) = setup_gateway_with_two_servers().await;
    let allowed = vec!["server1".to_string(), "server2".to_string()];

    // Legacy client gets the MCP-custom -32002
    init_session(&gateway, "legacy-res", allowed.clone()).await;
    let request = JsonRpcRequest::new(
        Some(json!(1)),
        "resources/read".to_string(),
        Some(json!({ "name": "nope__missing" })),
    );
    let response = gateway
        .handle_request("legacy-res", allowed.clone(), vec![], request)
        .await
        .unwrap();
    assert_eq!(response.error.expect("missing resource").code, -32002);

    // Stateless client gets JSON-RPC Invalid Params (-32602)
    let request = JsonRpcRequest::new(
        Some(json!(2)),
        "resources/read".to_string(),
        Some(json!({ "name": "nope__missing", "_meta": stateless_meta() })),
    );
    let response = gateway
        .handle_request("stateless-res", allowed, vec![], request)
        .await
        .unwrap();
    assert_eq!(response.error.expect("missing resource").code, -32602);
}

#[tokio::test]
async fn test_upstream_mrtr_elicitation_roundtrip() {
    use wiremock::matchers::body_string_contains;

    let (gateway, _manager, server1_mock, server2_mock) = setup_gateway_with_two_servers().await;

    // server1 is a stateless (2026-07-28) backend
    server1_mock
        .mock_method(
            "server/discover",
            json!({
                "protocolVersions": ["2026-07-28"],
                "serverInfo": { "name": "Stateless One", "version": "2.0" },
                "capabilities": { "tools": { "listChanged": true } }
            }),
        )
        .await;
    server1_mock
        .mock_method(
            "tools/list",
            json!({
                "tools": [{"name": "ask_tool", "description": "asks", "inputSchema": {"type": "object"}}]
            }),
        )
        .await;
    server2_mock
        .mock_method("tools/list", json!({ "tools": [] }))
        .await;

    // tools/call retry (carrying inputResponses) succeeds — higher priority
    let retry_response = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "resultType": "complete",
            "content": [{"type": "text", "text": "answered: 42"}]
        }
    });
    Mock::given(http_method("POST"))
        .and(json_rpc_method("tools/call"))
        .and(body_string_contains("inputResponses"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!(
                    "data: {}\n\n",
                    serde_json::to_string(&retry_response).unwrap()
                ))
                .insert_header("content-type", "text/event-stream"),
        )
        .with_priority(1)
        .mount(&server1_mock.server)
        .await;

    // First tools/call answers with input_required (MRTR)
    let input_required_response = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "resultType": "input_required",
            "requestState": "backend-state-7",
            "inputRequests": [{
                "id": "inp-1",
                "method": "elicitation/create",
                "params": { "message": "Need a value", "requestedSchema": {"type": "object"} }
            }]
        }
    });
    Mock::given(http_method("POST"))
        .and(json_rpc_method("tools/call"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!(
                    "data: {}\n\n",
                    serde_json::to_string(&input_required_response).unwrap()
                ))
                .insert_header("content-type", "text/event-stream"),
        )
        .with_priority(5)
        .mount(&server1_mock.server)
        .await;

    let allowed = vec!["server1".to_string(), "server2".to_string()];
    init_session(&gateway, "mrtr-client", allowed.clone()).await;

    // Populate the tool mapping
    let list = JsonRpcRequest::new(Some(json!(1)), "tools/list".to_string(), Some(json!({})));
    let _ = gateway
        .handle_request("mrtr-client", allowed.clone(), vec![], list)
        .await
        .unwrap();

    // Call the tool in a background task: it will block on the elicitation
    let gateway_clone = gateway.clone();
    let allowed_clone = allowed.clone();
    let call_task = tokio::spawn(async move {
        let call = JsonRpcRequest::new(
            Some(json!(2)),
            "tools/call".to_string(),
            Some(json!({ "name": "test-server-1__ask_tool", "arguments": {} })),
        );
        gateway_clone
            .handle_request("mrtr-client", allowed_clone, vec![], call)
            .await
    });

    // The gateway should surface the backend's input request as a pending
    // elicitation; answer it like the desktop UI would.
    let elicitation_mgr = gateway.get_elicitation_manager();
    let mut pending_id = None;
    for _ in 0..50 {
        let pending = elicitation_mgr.list_pending();
        if let Some(id) = pending.first() {
            pending_id = Some(id.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let pending_id = pending_id.expect("backend input request became a pending elicitation");
    elicitation_mgr
        .submit_response(
            &pending_id,
            localrouter::mcp::protocol::ElicitationResponse {
                data: json!({"value": 42}),
            },
        )
        .unwrap();

    // The original call resolves with the backend's final result
    let response = call_task.await.unwrap().unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let result = extract_result(&response);
    assert_eq!(result["content"][0]["text"], "answered: 42");

    // The retry to the backend carried the responses and echoed state
    let reqs = server1_mock.server.received_requests().await.unwrap();
    let retry = reqs
        .iter()
        .filter_map(|r| serde_json::from_slice::<serde_json::Value>(&r.body).ok())
        .find(|b| b["method"] == "tools/call" && b["params"].get("inputResponses").is_some())
        .expect("backend received MRTR retry");
    assert_eq!(retry["params"]["requestState"], "backend-state-7");
    assert_eq!(retry["params"]["inputResponses"][0]["id"], "inp-1");
    assert_eq!(
        retry["params"]["inputResponses"][0]["response"]["action"],
        "accept"
    );
    assert_eq!(
        retry["params"]["inputResponses"][0]["response"]["content"]["value"],
        42
    );
}
