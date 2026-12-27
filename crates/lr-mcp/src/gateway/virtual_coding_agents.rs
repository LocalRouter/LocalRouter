//! Coding agents virtual MCP server implementation.

use std::any::Any;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::access_control::{self, AccessDecision, FirewallCheckResult};
use super::virtual_server::*;
use crate::protocol::McpTool;
use lr_coding_agents::manager::CodingAgentManager;
use lr_coding_agents::mcp_tools;

/// Virtual MCP server for AI coding agent orchestration.
pub struct CodingAgentVirtualServer {
    manager: Arc<CodingAgentManager>,
}

impl CodingAgentVirtualServer {
    pub fn new(manager: Arc<CodingAgentManager>) -> Self {
        Self { manager }
    }

    /// Get the configured tool prefix.
    fn tool_prefix(&self) -> &str {
        &self.manager.config().tool_prefix
    }
}

/// Per-session state for coding agents.
#[derive(Clone)]
pub struct CodingAgentSessionState {
    pub client_id: String,
    pub permission: lr_config::PermissionState,
    pub agent_type: Option<lr_config::CodingAgentType>,
    pub tool_prefix: String,
}

impl VirtualSessionState for CodingAgentSessionState {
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

#[async_trait]
impl VirtualMcpServer for CodingAgentVirtualServer {
    fn id(&self) -> &str {
        "_coding_agents"
    }

    fn display_name(&self) -> &str {
        "Coding Agents"
    }

    fn owns_tool(&self, tool_name: &str) -> bool {
        mcp_tools::is_coding_agent_tool(tool_name, self.tool_prefix())
    }

    fn is_enabled(&self, client: &lr_config::Client) -> bool {
        client.coding_agent_permission.is_enabled() && client.coding_agent_type.is_some()
    }

    fn list_tools(&self, state: &dyn VirtualSessionState) -> Vec<McpTool> {
        let state = state
            .as_any()
            .downcast_ref::<CodingAgentSessionState>()
            .expect("wrong state type for CodingAgentVirtualServer");

        if !state.permission.is_enabled() {
            return Vec::new();
        }

        mcp_tools::build_coding_agent_tools(
            &self.manager,
            &state.permission,
            state.agent_type,
            &state.tool_prefix,
        )
    }

    fn check_permissions(
        &self,
        state: &dyn VirtualSessionState,
        tool_name: &str,
        arguments: Option<&Value>,
        session_approved: bool,
        session_denied: bool,
    ) -> VirtualFirewallResult {
        let state = state
            .as_any()
            .downcast_ref::<CodingAgentSessionState>()
            .expect("wrong state type for CodingAgentVirtualServer");

        let decision = access_control::check_coding_agent_access(&state.permission);

        if state.agent_type.is_none() {
            return VirtualFirewallResult::Standard(FirewallCheckResult::Deny);
        }

        // Session creation (start tool) requires an approval popup, and so
        // does a message that frees a session from the mode it was approved
        // with. All other calls (say, status, list) proceed freely.
        let start_name = mcp_tools::tool_name(&state.tool_prefix, "start");
        let say_name = mcp_tools::tool_name(&state.tool_prefix, "say");
        let raises_mode = tool_name == say_name
            && arguments.is_some_and(|arguments| {
                mcp_tools::say_raises_permission_mode(&self.manager, &state.client_id, arguments)
            });
        if tool_name != start_name && !raises_mode {
            let result = match decision {
                AccessDecision::Deny => FirewallCheckResult::Deny,
                _ => FirewallCheckResult::Allow,
            };
            return VirtualFirewallResult::Standard(result);
        }

        // These go through the normal permission flow
        let result = match decision {
            AccessDecision::Allow => FirewallCheckResult::Allow,
            AccessDecision::Deny => FirewallCheckResult::Deny,
            AccessDecision::Ask => {
                if session_denied {
                    FirewallCheckResult::Deny
                } else if session_approved {
                    FirewallCheckResult::Allow
                } else {
                    FirewallCheckResult::Ask
                }
            }
        };
        VirtualFirewallResult::Standard(result)
    }

    async fn handle_tool_call(
        &self,
        state: Box<dyn VirtualSessionState>,
        tool_name: &str,
        arguments: Value,
        client_id: &str,
        _client_name: &str,
    ) -> VirtualToolCallResult {
        let state = state
            .as_any()
            .downcast_ref::<CodingAgentSessionState>()
            .expect("wrong state type for CodingAgentVirtualServer");

        let agent_type = match state.agent_type {
            Some(at) => at,
            None => {
                return VirtualToolCallResult::ToolError(
                    "No coding agent type selected for this client".to_string(),
                );
            }
        };

        match mcp_tools::handle_coding_agent_tool_call(
            tool_name,
            &arguments,
            &self.manager,
            client_id,
            agent_type,
            &state.tool_prefix,
        )
        .await
        {
            Ok(Some(response)) => VirtualToolCallResult::Success(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&response)
                        .unwrap_or_else(|_| response.to_string())
                }]
            })),
            Ok(None) => VirtualToolCallResult::NotHandled,
            Err(e) => VirtualToolCallResult::ToolError(e),
        }
    }

    fn deferrable_tools(&self, _state: &dyn VirtualSessionState) -> Vec<String> {
        // Only defer start and list — say and status are primary interaction tools
        let prefix = self.tool_prefix();
        vec![
            mcp_tools::tool_name(prefix, "start"),
            mcp_tools::tool_name(prefix, "list"),
        ]
    }

    fn build_instructions(&self, state: &dyn VirtualSessionState) -> Option<VirtualInstructions> {
        let state = state
            .as_any()
            .downcast_ref::<CodingAgentSessionState>()
            .expect("wrong state type for CodingAgentVirtualServer");

        if !state.permission.is_enabled() {
            return None;
        }

        let agent_type = state.agent_type?;

        if !self.manager.is_agent_enabled(agent_type) {
            return None;
        }

        let prefix = &state.tool_prefix;
        let start = mcp_tools::tool_name(prefix, "start");
        let say = mcp_tools::tool_name(prefix, "say");
        let status = mcp_tools::tool_name(prefix, "status");
        let list = mcp_tools::tool_name(prefix, "list");

        let content = format!(
            "You have access to **{}** as a coding agent. Use the unified tools: \
             `{start}`, `{say}`, `{status}`, `{list}`.\n\n\
             Workflow: Start a session → poll status → get results.\n\
             Use `wait: true` with `{status}` to block until the agent needs attention, \
             instead of polling in a loop.\n",
            agent_type.display_name(),
        );

        Some(VirtualInstructions {
            section_title: "Coding Agents".to_string(),
            content,
            tool_names: Vec::new(), // populated by gateway
            priority: 10,
        })
    }

    fn create_session_state(&self, client: &lr_config::Client) -> Box<dyn VirtualSessionState> {
        Box::new(CodingAgentSessionState {
            client_id: client.id.clone(),
            permission: client.coding_agent_permission.clone(),
            agent_type: client.coding_agent_type,
            tool_prefix: self.manager.config().tool_prefix.clone(),
        })
    }

    fn update_session_state(
        &self,
        state: &mut dyn VirtualSessionState,
        client: &lr_config::Client,
    ) {
        if let Some(s) = state.as_any_mut().downcast_mut::<CodingAgentSessionState>() {
            s.permission = client.coding_agent_permission.clone();
            s.agent_type = client.coding_agent_type;
            s.tool_prefix = self.manager.config().tool_prefix.clone();
        }
    }

    fn all_tool_names(&self) -> Vec<String> {
        mcp_tools::all_tool_names(self.tool_prefix())
    }

    fn is_tool_indexable(&self, tool_name: &str) -> bool {
        let prefix = self.tool_prefix();
        let status_name = mcp_tools::tool_name(prefix, "status");
        let list_name = mcp_tools::tool_name(prefix, "list");
        tool_name == status_name || tool_name == list_name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_coding_agents::types::{CodingSession, SessionConfig};
    use lr_config::{CodingAgentType, CodingPermissionMode, PermissionState};

    #[tokio::test]
    async fn a_message_that_raises_the_mode_needs_the_same_approval_as_a_start() {
        let manager = Arc::new(CodingAgentManager::new(Default::default()));
        let server = CodingAgentVirtualServer::new(manager.clone());
        let mut client = lr_config::Client::new_with_strategy("c".to_string(), "s".to_string());
        client.coding_agent_type = Some(CodingAgentType::ClaudeCode);
        client.coding_agent_permission = PermissionState::Ask;
        manager.insert_session(CodingSession::new(
            "session".to_string(),
            CodingAgentType::ClaudeCode,
            client.id.clone(),
            std::path::PathBuf::new(),
            SessionConfig {
                model: None,
                permission_mode: CodingPermissionMode::Plan,
                env: Default::default(),
            },
            "test".to_string(),
            10,
        ));
        let say = mcp_tools::tool_name(server.tool_prefix(), "say");
        let mut state = server.create_session_state(&client);
        let check = |state: &dyn VirtualSessionState, mode: Option<&str>, approved, denied| {
            let mut arguments = json!({ "sessionId": "session", "message": "go on" });
            if let Some(mode) = mode {
                arguments["permissionMode"] = json!(mode);
            }
            match server.check_permissions(state, &say, Some(&arguments), approved, denied) {
                VirtualFirewallResult::Standard(result) => result,
                VirtualFirewallResult::Handled(_) => panic!("not decided by the firewall"),
            }
        };

        for (mode, expected) in [
            (None, FirewallCheckResult::Allow),
            (Some("plan"), FirewallCheckResult::Allow),
            (Some("supervised"), FirewallCheckResult::Ask),
            (Some("auto"), FirewallCheckResult::Ask),
        ] {
            assert_eq!(
                check(state.as_ref(), mode, false, false),
                expected,
                "{mode:?}"
            );
        }
        let auto = Some("auto");
        assert_eq!(
            check(state.as_ref(), auto, true, false),
            FirewallCheckResult::Allow
        );
        assert_eq!(
            check(state.as_ref(), auto, false, true),
            FirewallCheckResult::Deny
        );

        client.coding_agent_permission = PermissionState::Allow;
        server.update_session_state(state.as_mut(), &client);
        assert_eq!(
            check(state.as_ref(), auto, false, false),
            FirewallCheckResult::Allow
        );
    }
}
