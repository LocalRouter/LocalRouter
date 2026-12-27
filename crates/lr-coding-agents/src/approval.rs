//! Approvals for the tools a coding agent wants to use.
//!
//! The `executors` crate asks an [`ExecutorApprovalService`] before an agent
//! runs a tool. [`AgentApprovals`] is the one LocalRouter installs: it follows
//! the configured [`CodingAgentApprovalMode`] and asks the user through a
//! [`ToolApprover`], which the MCP gateway implements.

use async_trait::async_trait;
use dashmap::DashMap;
use executors::approvals::{ExecutorApprovalError, ExecutorApprovalService};
use lr_config::{CodingAgentApprovalMode, CodingAgentType};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};
use workspace_utils::approvals::{ApprovalStatus, QuestionStatus};

/// Claude Code's tool for leaving plan mode. Approving it lets the agent use
/// every further tool of the session without asking.
const EXIT_PLAN_MODE: &str = "ExitPlanMode";

/// A tool a coding agent wants to use.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentToolRequest {
    /// Client that owns the session.
    pub client_id: String,
    pub agent_type: CodingAgentType,
    /// The tool as the agent names it.
    pub tool_name: String,
    /// What the agent passes to the tool, if it says.
    pub tool_input: Option<serde_json::Value>,
}

impl AgentToolRequest {
    /// What the user is asked to allow.
    pub fn title(&self) -> String {
        let agent = self.agent_type.display_name();
        if self.tool_name == EXIT_PLAN_MODE {
            format!("{agent}: carry out its plan without asking again")
        } else {
            format!("{agent}: {}", self.tool_name)
        }
    }
}

/// Decides about the tools of supervised sessions.
#[async_trait]
pub trait ToolApprover: Send + Sync {
    /// The approval mode in effect now.
    fn mode(&self) -> CodingAgentApprovalMode;

    /// Ask the user. Anything but a clear yes is `false`. Dropping the future
    /// withdraws the question.
    async fn ask(&self, request: AgentToolRequest) -> bool;
}

/// Approvals of one session.
pub struct AgentApprovals {
    approver: Arc<dyn ToolApprover>,
    client_id: String,
    agent_type: CodingAgentType,
    /// Requests between `create_tool_approval` and `wait_tool_approval`.
    pending: DashMap<String, AgentToolRequest>,
}

impl AgentApprovals {
    pub fn new(
        approver: Arc<dyn ToolApprover>,
        client_id: String,
        agent_type: CodingAgentType,
    ) -> Self {
        Self {
            approver,
            client_id,
            agent_type,
            pending: DashMap::new(),
        }
    }
}

#[async_trait]
impl ExecutorApprovalService for AgentApprovals {
    async fn create_tool_approval(
        &self,
        tool_name: &str,
        tool_input: Option<&serde_json::Value>,
    ) -> Result<String, ExecutorApprovalError> {
        let approval_id = uuid::Uuid::new_v4().to_string();
        self.pending.insert(
            approval_id.clone(),
            AgentToolRequest {
                client_id: self.client_id.clone(),
                agent_type: self.agent_type,
                tool_name: tool_name.to_string(),
                tool_input: tool_input.cloned(),
            },
        );
        Ok(approval_id)
    }

    async fn create_question_approval(
        &self,
        _tool_name: &str,
        _question_count: usize,
    ) -> Result<String, ExecutorApprovalError> {
        Ok(uuid::Uuid::new_v4().to_string())
    }

    async fn wait_tool_approval(
        &self,
        approval_id: &str,
        cancel: CancellationToken,
    ) -> Result<ApprovalStatus, ExecutorApprovalError> {
        let (_, request) = self.pending.remove(approval_id).ok_or_else(|| {
            ExecutorApprovalError::RequestFailed(format!("unknown approval {approval_id}"))
        })?;

        let allowed = match self.approver.mode() {
            CodingAgentApprovalMode::Allow => true,
            // Requests are not forwarded to the MCP client: the session goes
            // on after the client's call has returned, so there is no request
            // an elicitation could belong to.
            CodingAgentApprovalMode::Ask | CodingAgentApprovalMode::Elicitation => {
                let tool = request.tool_name.clone();
                let allowed = tokio::select! {
                    _ = cancel.cancelled() => return Err(ExecutorApprovalError::Cancelled),
                    allowed = self.approver.ask(request) => allowed,
                };
                info!(agent = %self.agent_type, tool = %tool, allowed, "Coding agent tool decided");
                allowed
            }
        };

        // No reason: with one, some executors treat the denial as the user's
        // next message and stop the turn.
        Ok(if allowed {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Denied { reason: None }
        })
    }

    /// LocalRouter has no form for an agent's questions, so they end
    /// unanswered at once instead of holding up the session.
    async fn wait_question_answer(
        &self,
        _approval_id: &str,
        _cancel: CancellationToken,
    ) -> Result<QuestionStatus, ExecutorApprovalError> {
        debug!(agent = %self.agent_type, "Coding agent question left unanswered");
        Ok(QuestionStatus::TimedOut)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::sync::{mpsc, oneshot};

    /// Hands every question to the test.
    pub(crate) struct TestApprover {
        pub mode: CodingAgentApprovalMode,
        pub questions: mpsc::UnboundedSender<(AgentToolRequest, oneshot::Sender<bool>)>,
    }

    #[async_trait]
    impl ToolApprover for TestApprover {
        fn mode(&self) -> CodingAgentApprovalMode {
            self.mode
        }

        async fn ask(&self, request: AgentToolRequest) -> bool {
            let (tx, rx) = oneshot::channel();
            self.questions.send((request, tx)).unwrap();
            rx.await.unwrap_or(false)
        }
    }

    type Questions = mpsc::UnboundedReceiver<(AgentToolRequest, oneshot::Sender<bool>)>;

    pub(crate) fn approver(mode: CodingAgentApprovalMode) -> (Arc<TestApprover>, Questions) {
        let (questions, rx) = mpsc::unbounded_channel();
        (Arc::new(TestApprover { mode, questions }), rx)
    }

    fn approvals(mode: CodingAgentApprovalMode) -> (Arc<AgentApprovals>, Questions) {
        let (approver, questions) = approver(mode);
        let approvals =
            AgentApprovals::new(approver, "client".to_string(), CodingAgentType::ClaudeCode);
        (Arc::new(approvals), questions)
    }

    async fn request(
        service: Arc<AgentApprovals>,
        cancel: CancellationToken,
    ) -> Result<ApprovalStatus, ExecutorApprovalError> {
        let input = serde_json::json!({ "command": "ls" });
        let id = service
            .create_tool_approval("Bash", Some(&input))
            .await
            .unwrap();
        service.wait_tool_approval(&id, cancel).await
    }

    #[tokio::test]
    async fn a_tool_waits_for_the_answer_of_the_user() {
        for mode in [
            CodingAgentApprovalMode::Ask,
            CodingAgentApprovalMode::Elicitation,
        ] {
            for allow in [true, false] {
                let (service, mut questions) = approvals(mode);
                let task = tokio::spawn(request(service, CancellationToken::new()));
                let (asked, answer) = questions.recv().await.unwrap();
                assert_eq!(asked.client_id, "client");
                assert_eq!(asked.title(), "Claude Code: Bash");
                assert_eq!(asked.tool_input.unwrap()["command"], "ls");
                assert!(!task.is_finished());

                answer.send(allow).unwrap();
                let status = task.await.unwrap().unwrap();
                assert_eq!(matches!(status, ApprovalStatus::Approved), allow);
                assert_eq!(matches!(status, ApprovalStatus::Denied { .. }), !allow);
            }
        }
    }

    #[tokio::test]
    async fn a_lost_question_is_denied() {
        let (service, mut questions) = approvals(CodingAgentApprovalMode::Ask);
        let task = tokio::spawn(request(service, CancellationToken::new()));
        drop(questions.recv().await.unwrap());
        assert!(matches!(
            task.await.unwrap().unwrap(),
            ApprovalStatus::Denied { .. }
        ));
    }

    #[tokio::test]
    async fn stopping_the_session_withdraws_the_question() {
        let (service, mut questions) = approvals(CodingAgentApprovalMode::Ask);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(request(service, cancel.clone()));
        let (_, mut answer) = questions.recv().await.unwrap();
        cancel.cancel();
        assert!(matches!(
            task.await.unwrap(),
            Err(ExecutorApprovalError::Cancelled)
        ));
        answer.closed().await;
    }

    #[tokio::test]
    async fn allow_mode_asks_nobody() {
        let (service, mut questions) = approvals(CodingAgentApprovalMode::Allow);
        let status = request(service, CancellationToken::new()).await.unwrap();
        assert!(matches!(status, ApprovalStatus::Approved));
        assert!(questions.try_recv().is_err());
    }

    #[tokio::test]
    async fn questions_end_unanswered() {
        let (service, _questions) = approvals(CodingAgentApprovalMode::Ask);
        let id = service
            .create_question_approval("AskUserQuestion", 1)
            .await
            .unwrap();
        let status = service
            .wait_question_answer(&id, CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(status, QuestionStatus::TimedOut));
    }

    #[test]
    fn leaving_plan_mode_says_what_it_allows() {
        let request = AgentToolRequest {
            client_id: "client".to_string(),
            agent_type: CodingAgentType::ClaudeCode,
            tool_name: EXIT_PLAN_MODE.to_string(),
            tool_input: None,
        };
        assert!(request.title().contains("without asking again"));
    }
}
