//! Skills virtual MCP server implementation.

use std::any::Any;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::access_control::{self, FirewallCheckContext};
use super::gateway_tools::FirewallDecisionResult;
use super::virtual_server::*;
use crate::protocol::McpTool;
use lr_skills::manager::SkillManager;

/// Virtual MCP server for AgentSkills.io skills.
pub struct SkillsVirtualServer {
    skill_manager: Arc<SkillManager>,
    /// Global context management config (read at session creation time).
    config: std::sync::RwLock<lr_config::ContextManagementConfig>,
    /// Skills config with configurable tool names.
    skills_config: std::sync::RwLock<lr_config::SkillsConfig>,
}

impl SkillsVirtualServer {
    pub fn new(
        skill_manager: Arc<SkillManager>,
        config: lr_config::ContextManagementConfig,
        skills_config: lr_config::SkillsConfig,
    ) -> Self {
        Self {
            skill_manager,
            config: std::sync::RwLock::new(config),
            skills_config: std::sync::RwLock::new(skills_config),
        }
    }

    /// Update the global context management config (called when settings change).
    pub fn update_config(&self, config: lr_config::ContextManagementConfig) {
        *self.config.write().unwrap() = config;
    }

    /// Update the skills config (called when settings change).
    pub fn update_skills_config(&self, config: lr_config::SkillsConfig) {
        *self.skills_config.write().unwrap() = config;
    }
}

/// Per-session state for skills.
#[derive(Clone)]
pub struct SkillsSessionState {
    pub permissions: lr_config::SkillsPermissions,
    /// Whether skill descriptions are in the session's catalog index
    /// (`catalog:skills/*`). Only then may a long skill list be shortened to
    /// names plus a search hint — the hint would otherwise find nothing.
    pub catalog_indexed: bool,
    /// Configured tool name for the skill-read meta-tool.
    pub tool_name: String,
    /// Configured search tool name (e.g. "IndexSearch") for catalog hints.
    pub search_tool_name: String,
    /// How skill file locations are shown: absolute disk paths for clients
    /// with their own shell, virtual paths for MCP via LLM.
    pub path_style: lr_skills::mcp_tools::SkillPathStyle,
}

fn path_style_for(client: &lr_config::Client) -> lr_skills::mcp_tools::SkillPathStyle {
    if client.mcp_mode == lr_config::McpMode::ViaLlm {
        lr_skills::mcp_tools::SkillPathStyle::Virtual
    } else {
        lr_skills::mcp_tools::SkillPathStyle::Disk
    }
}

impl VirtualSessionState for SkillsSessionState {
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

/// Extract skill name from tool call arguments for firewall rule matching.
///
/// With the meta-tool pattern, the skill name comes from the `name`
/// argument rather than being encoded in the tool name.
fn extract_skill_name_from_arguments(arguments: Option<&Value>) -> Option<String> {
    arguments
        .and_then(|args| args.get("name").or_else(|| args.get("skill")))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

#[async_trait]
impl VirtualMcpServer for SkillsVirtualServer {
    fn id(&self) -> &str {
        "_skills"
    }

    fn display_name(&self) -> &str {
        "Skills"
    }

    fn owns_tool(&self, tool_name: &str) -> bool {
        let skills_config = self.skills_config.read().unwrap();
        tool_name == skills_config.tool_name
    }

    fn is_enabled(&self, client: &lr_config::Client) -> bool {
        client.skills_permissions.has_any_access()
    }

    fn list_tools(&self, state: &dyn VirtualSessionState) -> Vec<McpTool> {
        let state = state
            .as_any()
            .downcast_ref::<SkillsSessionState>()
            .expect("wrong state type for SkillsVirtualServer");

        lr_skills::mcp_tools::build_skill_tools(
            &self.skill_manager,
            &state.permissions,
            &state.tool_name,
            state.path_style,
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
        // Extract skill name from the `name` argument of the meta-tool
        let skill_name = match extract_skill_name_from_arguments(arguments) {
            Some(name) => name,
            None => {
                // No skill specified — allow the call through; handle_tool_call
                // will return a proper error for the missing parameter.
                return VirtualFirewallResult::Handled(FirewallDecisionResult::Proceed);
            }
        };

        let state = state
            .as_any()
            .downcast_ref::<SkillsSessionState>()
            .expect("wrong state type for SkillsVirtualServer");

        // The permission of the skill that will answer, which for a slightly
        // wrong name is the closest one
        let (skill_name, skill_source) = match self.skill_manager.resolve(&skill_name) {
            Some((skill, _)) => (skill.metadata.name, skill.source_path),
            None => (skill_name, String::new()),
        };
        let ctx = FirewallCheckContext::SkillTool {
            permissions: &state.permissions,
            skill_source: &skill_source,
            skill_name: &skill_name,
            tool_name,
            session_approved,
            session_denied,
        };
        VirtualFirewallResult::Standard(access_control::check_needs_approval(&ctx))
    }

    async fn name_what_is_asked(&self, arguments: &mut Value) {
        let Some(asked) = extract_skill_name_from_arguments(Some(arguments)) else {
            return;
        };
        let Some((skill, _)) = self.skill_manager.resolve(&asked) else {
            return;
        };
        let key = if arguments.get("name").is_some() {
            "name"
        } else {
            "skill"
        };
        arguments[key] = Value::String(skill.metadata.name);
    }

    async fn handle_tool_call(
        &self,
        state: Box<dyn VirtualSessionState>,
        tool_name: &str,
        arguments: Value,
        _client_id: &str,
        _client_name: &str,
    ) -> VirtualToolCallResult {
        let state = state
            .as_any()
            .downcast_ref::<SkillsSessionState>()
            .expect("wrong state type for SkillsVirtualServer");

        // Handle skill read meta-tool (includes file reading via optional `path` param)
        match lr_skills::mcp_tools::handle_skill_tool_call(
            tool_name,
            &arguments,
            &self.skill_manager,
            &state.permissions,
            &state.tool_name,
            state.path_style,
        )
        .await
        {
            Ok(Some(result)) => {
                use lr_skills::mcp_tools::SkillToolResult;
                match result {
                    SkillToolResult::Response(response) => VirtualToolCallResult::Success(response),
                }
            }
            Ok(None) => VirtualToolCallResult::NotHandled,
            Err(e) => VirtualToolCallResult::ToolError(e),
        }
    }

    fn build_instructions(&self, state: &dyn VirtualSessionState) -> Option<VirtualInstructions> {
        let state = state
            .as_any()
            .downcast_ref::<SkillsSessionState>()
            .expect("wrong state type for SkillsVirtualServer");

        if !state.permissions.has_any_access() {
            return None;
        }

        // Build skill catalog using the shared function from lr_skills
        let catalog = lr_skills::mcp_tools::build_skill_catalog(
            &self.skill_manager,
            &state.permissions,
            state.catalog_indexed,
            &state.tool_name,
            &state.search_tool_name,
            state.path_style,
        );

        Some(VirtualInstructions {
            section_title: "Skills".to_string(),
            content: catalog?,
            tool_names: Vec::new(), // populated by gateway
            priority: 30,
        })
    }

    fn catalog_index_entries(&self, state: &dyn VirtualSessionState) -> Vec<(String, String)> {
        let state = state
            .as_any()
            .downcast_ref::<SkillsSessionState>()
            .expect("wrong state type for SkillsVirtualServer");

        lr_skills::mcp_tools::build_skill_index_entries(
            &self.skill_manager,
            &state.permissions,
            state.path_style,
        )
    }

    fn create_session_state(&self, client: &lr_config::Client) -> Box<dyn VirtualSessionState> {
        let config = self.config.read().unwrap();
        let skills_config = self.skills_config.read().unwrap();
        Box::new(SkillsSessionState {
            permissions: client.skills_permissions.clone(),
            catalog_indexed: client.is_catalog_compression_enabled(&config),
            tool_name: skills_config.tool_name.clone(),
            search_tool_name: config.search_tool_name.clone(),
            path_style: path_style_for(client),
        })
    }

    fn update_session_state(
        &self,
        state: &mut dyn VirtualSessionState,
        client: &lr_config::Client,
    ) {
        let config = self.config.read().unwrap();
        let skills_config = self.skills_config.read().unwrap();
        if let Some(s) = state.as_any_mut().downcast_mut::<SkillsSessionState>() {
            s.permissions = client.skills_permissions.clone();
            s.catalog_indexed = client.is_catalog_compression_enabled(&config);
            s.tool_name = skills_config.tool_name.clone();
            s.search_tool_name = config.search_tool_name.clone();
            s.path_style = path_style_for(client);
        }
    }

    fn all_tool_names(&self) -> Vec<String> {
        let skills_config = self.skills_config.read().unwrap();
        vec![skills_config.tool_name.clone()]
    }

    fn is_tool_indexable(&self, tool_name: &str) -> bool {
        let skills_config = self.skills_config.read().unwrap();
        tool_name == skills_config.tool_name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(catalog_compression: bool) -> SkillsVirtualServer {
        let config = lr_config::ContextManagementConfig {
            catalog_compression,
            ..Default::default()
        };
        SkillsVirtualServer::new(
            Arc::new(SkillManager::new()),
            config,
            lr_config::SkillsConfig::default(),
        )
    }

    fn catalog_indexed(vs: &SkillsVirtualServer) -> bool {
        let client = lr_config::Client::new_with_strategy("c".to_string(), "s".to_string());
        let state = vs.create_session_state(&client);
        state
            .as_any()
            .downcast_ref::<SkillsSessionState>()
            .unwrap()
            .catalog_indexed
    }

    #[tokio::test]
    async fn a_nearly_right_name_needs_the_approval_of_the_skill_it_finds() {
        use crate::gateway::access_control::FirewallCheckResult;
        use lr_config::PermissionState;

        let root = tempfile::tempdir().unwrap();
        for name in ["deploy-prod", "write-notes"] {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: d\n---\nBody"),
            )
            .unwrap();
        }
        let vs = server(false);
        vs.skill_manager
            .initial_scan(&[root.path().display().to_string()], &[]);

        let check = |global: PermissionState, skill: PermissionState, name: &str| {
            let mut client = lr_config::Client::new_with_strategy("c".to_string(), "s".to_string());
            client.skills_permissions.global = global;
            client
                .skills_permissions
                .skills
                .insert("deploy-prod".to_string(), skill);
            let state = vs.create_session_state(&client);
            let arguments = serde_json::json!({ "name": name, "path": "scripts/run.sh" });
            let tool = vs.all_tool_names().remove(0);
            match vs.check_permissions(state.as_ref(), &tool, Some(&arguments), false, false) {
                VirtualFirewallResult::Standard(result) => result,
                VirtualFirewallResult::Handled(_) => panic!("not decided by the firewall"),
            }
        };
        for name in ["deploy-prod", "Deploy-Prod", "deploy_prod", "deploy-prd"] {
            assert_eq!(
                check(PermissionState::Allow, PermissionState::Ask, name),
                FirewallCheckResult::Ask,
                "{name}"
            );
            assert_eq!(
                check(PermissionState::Ask, PermissionState::Allow, name),
                FirewallCheckResult::Allow,
                "{name}"
            );
        }
        assert_eq!(
            check(PermissionState::Allow, PermissionState::Ask, "write_notes"),
            FirewallCheckResult::Allow
        );

        // The popup names the skill that will be read
        for (mut shown, expected) in [
            (
                serde_json::json!({ "name": "deploy_prod", "path": "a" }),
                serde_json::json!({ "name": "deploy-prod", "path": "a" }),
            ),
            (
                serde_json::json!({ "skill": "Deploy-Prod" }),
                serde_json::json!({ "skill": "deploy-prod" }),
            ),
            (
                serde_json::json!({ "name": "unrelated" }),
                serde_json::json!({ "name": "unrelated" }),
            ),
        ] {
            vs.name_what_is_asked(&mut shown).await;
            assert_eq!(shown, expected);
        }
    }

    /// Response indexing is on by default; it must not shorten the skill
    /// list into a `catalog:skills` search hint unless that source exists.
    #[test]
    fn skill_list_shortening_follows_catalog_indexing() {
        assert!(!catalog_indexed(&server(false)));
        assert!(catalog_indexed(&server(true)));
    }
}
