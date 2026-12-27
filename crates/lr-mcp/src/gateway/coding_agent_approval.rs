//! Asks the user about the tools of supervised coding agents.
//!
//! The questions are firewall approvals under a reserved server name: every
//! UI that shows firewall approvals shows them, and each answer is for one
//! tool call.

use super::firewall::{
    truncate_arguments_preview, FirewallApprovalAction, FirewallManager, CODING_AGENT_TOOLS_ID,
};
use async_trait::async_trait;
use lr_coding_agents::approval::{AgentToolRequest, ToolApprover};
use lr_config::{CodingAgentApprovalMode, ConfigManager};
use std::sync::Arc;

/// Length of the tool input in the preview; the popup shows all of it.
const PREVIEW_LENGTH: usize = 2000;

pub struct FirewallToolApprover {
    firewall: Arc<FirewallManager>,
    config: ConfigManager,
}

impl FirewallToolApprover {
    pub fn new(firewall: Arc<FirewallManager>, config: ConfigManager) -> Self {
        Self { firewall, config }
    }
}

#[async_trait]
impl ToolApprover for FirewallToolApprover {
    fn mode(&self) -> CodingAgentApprovalMode {
        self.config.get().coding_agents.approval_mode
    }

    async fn ask(&self, request: AgentToolRequest) -> bool {
        let title = request.title();
        let config = self.config.get();
        let client = config.clients.iter().find(|c| c.id == request.client_id);
        let client_name = client.map_or_else(|| request.client_id.clone(), |c| c.name.clone());
        let preview = request
            .tool_input
            .as_ref()
            .map(|input| truncate_arguments_preview(input, PREVIEW_LENGTH));
        let answer = self
            .firewall
            .request_approval(
                request.client_id,
                client_name,
                title,
                CODING_AGENT_TOOLS_ID.to_string(),
                preview.unwrap_or_default(),
                None,
                request.tool_input,
            )
            .await;
        matches!(answer, Ok(answer) if answer.action == FirewallApprovalAction::AllowOnce)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_config::{AppConfig, CodingAgentType};
    use std::time::Duration;

    fn approver(mode: CodingAgentApprovalMode) -> (Arc<FirewallToolApprover>, ConfigManager) {
        let mut config = AppConfig::default();
        config.coding_agents.approval_mode = mode;
        let config = ConfigManager::new(config, std::env::temp_dir().join("unused.yaml"));
        let approver = FirewallToolApprover::new(Arc::default(), config.clone());
        (Arc::new(approver), config)
    }

    fn request() -> AgentToolRequest {
        AgentToolRequest {
            client_id: "client".to_string(),
            agent_type: CodingAgentType::ClaudeCode,
            tool_name: "Bash".to_string(),
            tool_input: Some(serde_json::json!({ "command": "ls" })),
        }
    }

    async fn pending(firewall: &FirewallManager) -> super::super::firewall::PendingApprovalInfo {
        loop {
            if let Some(pending) = firewall.list_pending().into_iter().next() {
                return pending;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn only_allow_once_allows_a_tool() {
        for (action, allowed) in [
            (FirewallApprovalAction::AllowOnce, true),
            (FirewallApprovalAction::Deny, false),
            (FirewallApprovalAction::AllowPermanent, false),
        ] {
            let (approver, _config) = approver(CodingAgentApprovalMode::Ask);
            let firewall = approver.firewall.clone();
            let task = tokio::spawn(async move { approver.ask(request()).await });
            let asked = pending(&firewall).await;
            assert_eq!(asked.server_name, CODING_AGENT_TOOLS_ID);
            assert_eq!(asked.tool_name, "Claude Code: Bash");
            assert_eq!(asked.full_arguments.as_deref(), Some(r#"{"command":"ls"}"#));
            firewall
                .submit_response(&asked.request_id, action, None)
                .unwrap();
            assert_eq!(task.await.unwrap(), allowed);
        }
    }

    #[tokio::test]
    async fn dropping_the_question_withdraws_the_popup() {
        let (approver, _config) = approver(CodingAgentApprovalMode::Ask);
        let firewall = approver.firewall.clone();
        let task = tokio::spawn(async move { approver.ask(request()).await });
        pending(&firewall).await;
        task.abort();
        let _ = task.await;
        assert!(firewall.list_pending().is_empty());
    }

    #[test]
    fn the_mode_follows_the_configuration() {
        let (approver, config) = approver(CodingAgentApprovalMode::Ask);
        assert_eq!(approver.mode(), CodingAgentApprovalMode::Ask);
        config
            .update(|c| c.coding_agents.approval_mode = CodingAgentApprovalMode::Allow)
            .unwrap();
        assert_eq!(approver.mode(), CodingAgentApprovalMode::Allow);
    }
}
