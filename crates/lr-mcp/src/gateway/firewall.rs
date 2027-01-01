//! Firewall manager for MCP Gateway
//!
//! Provides per-client tool call interception with Allow/Ask/Deny policies.
//! When a tool call hits "Ask" policy, it holds the request pending user approval
//! via a Tauri popup window, system tray integration, and SSE notifications.
//!
//! Follows the same oneshot-channel pattern as `ElicitationManager`.

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::pending_guard::PendingGuard;
use crate::protocol::JsonRpcNotification;
use lr_config::{McpPermissions, PermissionState};
use lr_types::{AppError, AppResult};

/// User's response to a firewall approval request
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FirewallApprovalAction {
    /// Deny this single tool call
    Deny,
    /// Deny this tool for the rest of the session (MCP/Skills)
    DenySession,
    /// Deny permanently by updating client permissions to Off
    DenyAlways,
    /// Allow this single tool call
    AllowOnce,
    /// Remove detected secrets and forward this request (secret scans only).
    RedactOnce,
    /// Reuse an original through an OS-backed placeholder.
    ReplaceSecrets,
    /// Approval infrastructure fallback; never an explicit human denial.
    ContinueWithRedaction,
    /// Allow this tool for the rest of the session (MCP/Skills)
    AllowSession,
    /// Allow this for 1 minute (Models & guardrails: short time-based bypass)
    #[serde(rename = "allow_1_minute")]
    Allow1Minute,
    /// Allow this for 1 hour (Models & guardrails: time-based bypass)
    #[serde(rename = "allow_1_hour")]
    Allow1Hour,
    /// Allow permanently by updating client permissions to Allow
    AllowPermanent,
    /// Block flagged categories (guardrail-specific: set categories to "block" action)
    BlockCategories,
    /// Allow flagged categories (guardrail-specific: set categories to "allow" action)
    AllowCategories,
    /// Deny all guardrail-flagged content for 1 hour (auto-deny without popup)
    #[serde(rename = "deny_1_hour")]
    Deny1Hour,
    /// Disable the client entirely and deny the current request
    DisableClient,
}

/// Response from the user for a firewall approval request
#[derive(Debug)]
pub struct FirewallApprovalResponse {
    pub action: FirewallApprovalAction,
    /// Edited tool arguments or model params (from edit mode in the popup)
    pub edited_arguments: Option<serde_json::Value>,
}

/// Secret scan approval details (sent to popup)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretScanApprovalDetails {
    /// Individual secret findings
    pub findings: Vec<SecretFindingSummary>,
    /// How long the scan took
    pub scan_duration_ms: u64,
    /// Complete request with every detected secret masked before serialization.
    #[serde(default)]
    pub request_json: Option<String>,
    /// Provider source, when known before the request is forwarded.
    #[serde(default)]
    pub llm_source: Option<String>,
}

/// Complete masked source text around a secret. Plaintext stays in the reveal path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretFindingContext {
    pub source: String,
    pub line: usize,
    pub before: String,
    pub after: String,
}

/// UTF-16 offsets into the masked request JSON, matching JavaScript string slicing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretFindingRequestMatch {
    pub start: usize,
    pub end: usize,
}

/// Summary of a single secret finding for the approval popup
#[derive(Clone, Serialize, Deserialize)]
pub struct SecretFindingSummary {
    pub rule_id: String,
    pub rule_description: String,
    pub category: String,
    /// Truncated preview of matched text
    pub matched_text: String,
    /// The unmasked secret. Never serialized (`#[serde(skip)]`) — it stays in
    /// this in-memory session and is handed to the popup only when the user
    /// explicitly asks to reveal it, so it cannot ride along in the approval
    /// details the UI fetches on load.
    #[serde(skip)]
    pub raw_text: String,
    pub entropy: f32,
    #[serde(default)]
    pub context: Option<SecretFindingContext>,
    #[serde(default)]
    pub request_match: Option<SecretFindingRequestMatch>,
}

// Approval sessions are Debug too; keep reveal-only material out of logs.
impl std::fmt::Debug for SecretFindingSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretFindingSummary")
            .field("rule_id", &self.rule_id)
            .field("matched_text", &self.matched_text)
            .field("entropy", &self.entropy)
            .finish_non_exhaustive()
    }
}

/// The beginning of a request too large to show or edit whole in an
/// approval popup (a body the HTTPS proxy streams). Read-only: the popup
/// offers no edit mode when it is set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestPreview {
    /// The first bytes of the request as text, secrets masked.
    pub text: String,
    /// Bytes of the request received when the preview was taken.
    pub total_bytes: u64,
    /// `text` shows only part of the request.
    pub truncated: bool,
}

/// Guardrail approval details (sent to popup)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailApprovalDetails {
    /// Per-model safety verdicts
    pub verdicts: Vec<serde_json::Value>,
    /// Actions required per flagged category
    pub actions_required: Vec<serde_json::Value>,
    pub total_duration_ms: u64,
    pub scan_direction: String,
    /// The text content that was scanned and triggered the guardrail
    pub flagged_text: String,
}

/// What a Push Relay approval is about.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PushApprovalKind {
    /// One held occurrence of an event type set to Ask.
    Event,
    /// The first delivery to a webhook callback URL the client has not
    /// delivered to before.
    WebhookUrl,
}

/// Push Relay approval details (sent to the popup). For [`PushApprovalKind::Event`]
/// the popup's edit mode edits `data`; the edited value comes back as
/// `edited_arguments`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushEventApprovalDetails {
    pub kind: PushApprovalKind,
    /// Relay id of the held item (use with the relay's decide API).
    pub hold_id: String,
    pub server_id: String,
    pub server_name: String,
    /// The upstream's own event name (permission key part).
    pub event_name: String,
    /// Server-qualified name the client sees (`server__event`).
    pub qualified_name: String,
    pub event_id: String,
    /// `push`, `poll` or `channel`.
    pub ingress_mode: String,
    /// The occurrence's data as received.
    pub data: serde_json::Value,
    /// How the event is rendered for Claude Code Channels.
    pub rendered_content: String,
    /// Webhook callback URL (`WebhookUrl` approvals only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// Held events of this client waiting for a decision.
    pub pending_for_client: usize,
    /// Of those, of this event type (including this one).
    pub pending_of_type: usize,
}

/// A locked password manager that a client needs. Unlocking it ends the
/// request: the password never comes through here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasswordUnlockDetails {
    /// The id of the password manager in the configuration.
    pub id: String,
    pub name: String,
    /// Which one it is, such as `bitwarden`.
    pub kind: String,
    pub account: Option<String>,
    pub server: Option<String>,
    /// What its own app unlocks it with, if that can be tried (again).
    pub app: Option<String>,
    /// What can be typed in to unlock it, such as a password.
    pub password: Option<String>,
    /// Why it is not unlocked yet.
    pub note: Option<String>,
}

/// A password that is about to be put in for its reference.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasswordUseDetails {
    /// The id of the password manager in the configuration.
    pub id: String,
    pub name: String,
    pub kind: String,
    pub item: String,
    /// Which part of the item, such as `password`.
    pub field: String,
}

/// Something that is about to be written to a password manager. It never has
/// what is secret, only where that comes from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasswordWriteDetails {
    /// The id of the password manager in the configuration.
    pub id: String,
    pub name: String,
    pub kind: String,
    /// A new item, or a change of one there is.
    pub new: bool,
    /// It is deleted, and nothing else here is about it but its name.
    #[serde(default)]
    pub delete: bool,
    pub note: bool,
    /// What the item is called, as the vault has it if it is there already.
    pub item: String,
    pub renamed: Option<String>,
    pub username: Option<String>,
    pub url: Option<String>,
    pub password: Option<PasswordSource>,
    /// Notes from the client.
    pub notes: bool,
    /// The file whose content becomes the notes.
    pub file: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PasswordSource {
    /// Made by LocalRouter. Nobody has seen it.
    Generated,
    /// From the client, in the clear or as a reference.
    Given,
}

/// The resource or prompt an approval is about, where it is not a tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpItem {
    Resource {
        uri: String,
    },
    Prompt {
        /// The server's own name for it.
        name: String,
    },
}

impl McpItem {
    pub fn permission(&self, permissions: &McpPermissions, server_id: &str) -> PermissionState {
        match self {
            Self::Resource { uri } => permissions.resolve_resource(server_id, uri),
            Self::Prompt { name } => permissions.resolve_prompt(server_id, name),
        }
    }

    pub fn set_permission(
        &self,
        permissions: &mut McpPermissions,
        server_id: &str,
        state: PermissionState,
    ) {
        let (overrides, name) = match self {
            Self::Resource { uri } => (&mut permissions.resources, uri),
            Self::Prompt { name } => (&mut permissions.prompts, name),
        };
        overrides.insert(format!("{server_id}__{name}"), state);
    }

    /// What answers for the session are kept under, among those for tools.
    pub(crate) fn session_key(&self, server_id: &str) -> String {
        match self {
            Self::Resource { uri } => format!("resource:{server_id}:{uri}"),
            Self::Prompt { name } => format!("prompt:{server_id}:{name}"),
        }
    }
}

/// Pending firewall approval session
#[derive(Debug)]
pub struct FirewallApprovalSession {
    /// Unique request ID
    pub request_id: String,

    /// Client ID that owns this session
    pub client_id: String,

    /// Human-readable client name
    pub client_name: String,

    /// Namespaced tool name (e.g. "filesystem__write_file") or model name for model requests
    pub tool_name: String,

    /// Human-readable server or skill name, or provider name for model requests
    pub server_name: String,

    /// Preview of tool call arguments (truncated JSON)
    pub arguments_preview: String,

    /// Full arguments for edit mode (complete JSON, not truncated)
    pub full_arguments: Option<serde_json::Value>,

    /// Channel to send response back to waiting request
    pub response_sender: Option<oneshot::Sender<FirewallApprovalResponse>>,

    /// When this request was created
    pub created_at: Instant,

    /// Timeout in seconds
    pub timeout_seconds: u64,

    /// Whether this is a model approval request (vs MCP/skill tool)
    pub is_model_request: bool,

    /// Whether this is a guardrail request
    pub is_guardrail_request: bool,

    /// Whether this is a free-tier fallback approval request
    pub is_free_tier_fallback: bool,

    /// Whether this is an auto-router approval request
    pub is_auto_router_request: bool,

    /// Whether this is an MCP via LLM request (tools are server-injected)
    pub is_mcp_via_llm_request: bool,

    /// Whether this is a secret scan request
    pub is_secret_scan_request: bool,

    /// Whether this is a non-blocking notification (no response expected;
    /// the request was already allowed through — popup is informational)
    pub is_notify_only: bool,

    /// Guardrail-specific details (matches, severity, etc.)
    pub guardrail_details: Option<GuardrailApprovalDetails>,

    /// Secret scan details (findings, entropy, etc.)
    pub secret_scan_details: Option<SecretScanApprovalDetails>,

    /// Whether this is a Push Relay approval (held event or webhook URL)
    pub is_push_event_request: bool,

    /// Push Relay details
    pub push_event_details: Option<PushEventApprovalDetails>,

    /// Read-only preview of a request too large to edit (model approvals of
    /// streamed proxy requests).
    pub request_preview: Option<RequestPreview>,

    /// Set if this is about a resource or prompt instead of a tool
    pub mcp_item: Option<McpItem>,

    /// Set if this asks to unlock a password manager
    pub password_unlock: Option<PasswordUnlockDetails>,

    /// Set if this asks whether a password may be used
    pub password_use: Option<PasswordUseDetails>,
    pub password_write: Option<PasswordWriteDetails>,
}

impl FirewallApprovalSession {
    /// Check if this session has expired
    pub fn is_expired(&self) -> bool {
        // Held push events have no timeout
        !self.is_push_event_request
            && self.created_at.elapsed() > Duration::from_secs(self.timeout_seconds)
    }
}

/// Info about a pending approval (for UI display, without the oneshot channel)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApprovalInfo {
    pub request_id: String,
    pub client_id: String,
    pub client_name: String,
    pub tool_name: String,
    pub server_name: String,
    /// What to call the server, where the UI cannot know it from its id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_label: Option<String>,
    pub arguments_preview: String,
    /// Full arguments as JSON string (for edit mode, lazy-loaded by UI)
    pub full_arguments: Option<String>,
    pub created_at_secs_ago: u64,
    pub timeout_seconds: u64,
    /// Whether this is a model approval request (vs MCP/skill tool)
    #[serde(default)]
    pub is_model_request: bool,
    /// Whether this is a guardrail request
    #[serde(default)]
    pub is_guardrail_request: bool,
    /// Whether this is a free-tier fallback approval request
    #[serde(default)]
    pub is_free_tier_fallback: bool,
    /// Whether this is an auto-router approval request
    #[serde(default)]
    pub is_auto_router_request: bool,
    /// Whether this is an MCP via LLM request (tools are server-injected)
    #[serde(default)]
    pub is_mcp_via_llm_request: bool,
    /// Whether this is a secret scan request
    #[serde(default)]
    pub is_secret_scan_request: bool,
    /// Whether this is a non-blocking notification (informational popup)
    #[serde(default)]
    pub is_notify_only: bool,
    /// Guardrail-specific details
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guardrail_details: Option<GuardrailApprovalDetails>,
    /// Secret scan details
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_scan_details: Option<SecretScanApprovalDetails>,
    /// Whether this is a Push Relay approval (held event or webhook URL)
    #[serde(default)]
    pub is_push_event_request: bool,
    /// Push Relay details
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_event_details: Option<PushEventApprovalDetails>,
    /// Read-only preview of a request too large to edit
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_preview: Option<RequestPreview>,
    /// Set if this is about a resource or prompt instead of a tool
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_item: Option<McpItem>,
    /// Set if this asks to unlock a password manager
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_unlock: Option<PasswordUnlockDetails>,
    /// Set if this asks whether a password may be used
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_use: Option<PasswordUseDetails>,
    pub password_write: Option<PasswordWriteDetails>,
}

/// Category of requests to intercept from the monitor page
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InterceptCategory {
    /// LLM model permission + auto-router
    Llm,
    /// MCP tool calls (non-virtual servers)
    Mcp,
    /// Skill tool calls
    Skill,
    /// Marketplace install
    Marketplace,
    /// Coding agent start
    CodingAgent,
    /// Guardrail scan
    Guardrails,
    /// Secret scan
    SecretScan,
    /// MCP sampling
    Sampling,
    /// MCP elicitation
    Elicitation,
    /// Events relayed by Push Relay
    PushEvent,
}

/// Active intercept rule for the monitor page.
/// Transient — not persisted to config, cleared when the monitor page unmounts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterceptRule {
    /// Which categories of requests to intercept (multi-select)
    pub categories: Vec<InterceptCategory>,
    /// Client IDs to intercept (empty = all clients)
    #[serde(default)]
    pub client_ids: Vec<String>,
}

/// Reserved server name for explicit, one-shot administrative confirmations.
pub const ADMIN_MCP_SERVER_ID: &str = "_localrouter_admin";

/// Reserved server name for the tools a supervised coding agent wants to use.
pub const CODING_AGENT_TOOLS_ID: &str = "_coding_agent_tools";

/// Reserved server name for a password manager that has to be unlocked.
pub const PASSWORD_UNLOCK_ID: &str = "_password_unlock";

/// Reserved server name for the use of a password of a password manager.
pub const PASSWORD_USE_ID: &str = "_password_use";

/// Reserved server name for writing to a password manager.
pub const PASSWORD_WRITE_ID: &str = "_password_write";

/// A request about a password manager, still without what it asks.
fn password_session(
    about: &str,
    client_id: String,
    client_name: String,
    tool_name: String,
) -> FirewallApprovalSession {
    FirewallApprovalSession {
        request_id: Uuid::new_v4().to_string(),
        client_id,
        client_name,
        tool_name,
        server_name: about.into(),
        arguments_preview: String::new(),
        full_arguments: None,
        response_sender: None,
        created_at: Instant::now(),
        timeout_seconds: 0,
        is_model_request: false,
        is_guardrail_request: false,
        is_free_tier_fallback: false,
        is_auto_router_request: false,
        is_mcp_via_llm_request: false,
        is_secret_scan_request: false,
        is_notify_only: false,
        guardrail_details: None,
        secret_scan_details: None,
        is_push_event_request: false,
        push_event_details: None,
        request_preview: None,
        mcp_item: None,
        password_unlock: None,
        password_use: None,
        password_write: None,
    }
}

/// Whether approvals under this server name answer one request and nothing
/// else: no edits, no remembered decisions, no client permission behind them.
pub fn is_one_shot(server_name: &str) -> bool {
    matches!(
        server_name,
        ADMIN_MCP_SERVER_ID
            | CODING_AGENT_TOOLS_ID
            | PASSWORD_UNLOCK_ID
            | PASSWORD_USE_ID
            | PASSWORD_WRITE_ID
    )
}

/// The intercept rule in force, as a UI shows it.
#[derive(Debug, Clone, Serialize)]
pub struct MonitorIntercept {
    pub id: String,
    pub rule: InterceptRule,
    /// Set for the temporary rule of an MCP client.
    pub expires_in_ms: Option<u64>,
}

#[derive(Clone)]
struct ActiveIntercept {
    id: String,
    /// Tells this rule from every other one set since start.
    serial: u64,
    rule: InterceptRule,
    owner: Option<InterceptOwner>,
}

#[derive(Clone)]
struct InterceptOwner {
    client_id: String,
    started: Instant,
    expires: Instant,
}

impl ActiveIntercept {
    fn new(rule: InterceptRule, owner: Option<InterceptOwner>) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: Uuid::new_v4().to_string(),
            serial: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            rule,
            owner,
        }
    }

    fn owned_by(&self, client_id: &str) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|owner| owner.client_id == client_id)
    }

    fn active(&self) -> bool {
        self.owner
            .as_ref()
            .is_none_or(|owner| owner.expires > Instant::now())
    }

    fn matches_pending(&self, session: &FirewallApprovalSession) -> bool {
        let Some(owner) = &self.owner else {
            return false;
        };
        if session.created_at < owner.started
            || session.is_expired()
            || session.is_notify_only
            || session.is_secret_scan_request
            || session.is_guardrail_request
            || session.is_push_event_request
            || session.is_free_tier_fallback
            || session.is_auto_router_request
            || is_one_shot(&session.server_name)
            || !self.rule.client_ids.contains(&session.client_id)
        {
            return false;
        }
        let category = if session.is_model_request {
            InterceptCategory::Llm
        } else if session.tool_name.starts_with("skill_")
            || matches!(
                session.server_name.as_str(),
                "_skills" | "_coding_agents" | "_marketplace" | "_push_relay"
            )
        {
            return false;
        } else {
            InterceptCategory::Mcp
        };
        self.rule.categories.contains(&category)
    }
}

/// Manages firewall approval lifecycle for MCP gateway
pub struct FirewallManager {
    /// Pending approval sessions (request_id -> session)
    pending: Arc<DashMap<String, FirewallApprovalSession>>,

    /// Default timeout for approval requests (seconds)
    default_timeout_secs: u64,

    /// Broadcast sender for SSE notifications (optional)
    notification_broadcast:
        Option<Arc<tokio::sync::broadcast::Sender<(String, JsonRpcNotification)>>>,

    /// Active monitor intercept rule (transient, set from UI)
    intercept_rule: parking_lot::RwLock<Option<ActiveIntercept>>,
}

impl FirewallManager {
    /// Cancelling an awaiting request must also discard its approval session.
    /// The popup then stops offering blocking actions and stays as information
    /// until the user dismisses it. Notify-only sessions have a separate
    /// UI-managed lifetime.
    fn guard(&self, request_id: &str) -> PendingGuard<FirewallApprovalSession> {
        PendingGuard {
            pending: self.pending.clone(),
            id: request_id.to_string(),
            broadcast: self.notification_broadcast.clone(),
            resolved: ("_firewall", "firewall/approvalResolved"),
        }
    }

    /// Create a new firewall manager
    pub fn new(default_timeout_secs: u64) -> Self {
        Self {
            pending: Arc::new(DashMap::new()),
            default_timeout_secs,
            notification_broadcast: None,
            intercept_rule: parking_lot::RwLock::new(None),
        }
    }

    /// Create a new firewall manager with SSE broadcast support
    pub fn new_with_broadcast(
        default_timeout_secs: u64,
        notification_broadcast: Arc<tokio::sync::broadcast::Sender<(String, JsonRpcNotification)>>,
    ) -> Self {
        Self {
            pending: Arc::new(DashMap::new()),
            default_timeout_secs,
            notification_broadcast: Some(notification_broadcast),
            intercept_rule: parking_lot::RwLock::new(None),
        }
    }

    /// Request user approval for a tool call
    ///
    /// This is an async operation that waits for the user response.
    /// Returns the user's action, or auto-denies on timeout.
    pub async fn request_approval(
        &self,
        client_id: String,
        client_name: String,
        tool_name: String,
        server_name: String,
        arguments_preview: String,
        timeout_secs: Option<u64>,
        full_arguments: Option<serde_json::Value>,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_internal(
            client_id,
            client_name,
            tool_name,
            server_name,
            arguments_preview,
            timeout_secs,
            false, // MCP/skill tool request
            false, // not guardrail
            false, // not free-tier fallback
            false, // not auto-router
            false, // not MCP via LLM
            false, // not secret scan
            full_arguments,
            None,
            None,
        )
        .await
    }

    /// Request user approval for reading a resource or getting a prompt.
    pub async fn request_mcp_item_approval(
        &self,
        client_id: String,
        client_name: String,
        name: String,
        server_id: String,
        item: McpItem,
        arguments_preview: String,
        full_arguments: Option<serde_json::Value>,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_session(
            client_id,
            client_name,
            name,
            server_id,
            arguments_preview,
            None,
            false,
            false,
            false,
            false,
            false,
            false,
            full_arguments,
            None,
            None,
            None,
            Some(item),
        )
        .await
    }

    /// Ask the user about one Push Relay item: a held event (edit mode edits
    /// its `data`) or a new webhook callback URL. Waits for the answer, or
    /// denies after `timeout_secs`. Dropping the future withdraws the popup.
    pub async fn request_push_event_approval(
        &self,
        client_id: String,
        client_name: String,
        details: PushEventApprovalDetails,
    ) -> AppResult<FirewallApprovalResponse> {
        // A held push event waits for its decision for as long as it takes:
        // no timeout, and the expiry sweep skips it.
        let timeout_secs = 0;
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        let tool_name = match details.kind {
            PushApprovalKind::Event => details.qualified_name.clone(),
            PushApprovalKind::WebhookUrl => details.webhook_url.clone().unwrap_or_default(),
        };
        let arguments_preview = truncate_arguments_preview(&details.data, 500);
        let full_arguments =
            (details.kind == PushApprovalKind::Event).then(|| details.data.clone());
        let session = FirewallApprovalSession {
            request_id: request_id.clone(),
            client_id: client_id.clone(),
            client_name: client_name.clone(),
            tool_name: tool_name.clone(),
            server_name: details.server_name.clone(),
            arguments_preview: arguments_preview.clone(),
            full_arguments,
            response_sender: Some(tx),
            created_at: Instant::now(),
            timeout_seconds: timeout_secs,
            is_model_request: false,
            is_guardrail_request: false,
            is_free_tier_fallback: false,
            is_auto_router_request: false,
            is_mcp_via_llm_request: false,
            is_secret_scan_request: false,
            is_notify_only: false,
            guardrail_details: None,
            secret_scan_details: None,
            is_push_event_request: true,
            push_event_details: Some(details.clone()),
            request_preview: None,
            mcp_item: None,
            password_unlock: None,
            password_use: None,
            password_write: None,
        };
        self.pending.insert(request_id.clone(), session);
        let _pending_guard = self.guard(&request_id);
        if let Some(broadcast) = &self.notification_broadcast {
            let notification = JsonRpcNotification {
                jsonrpc: "2.0".to_string(),
                method: "firewall/approvalRequired".to_string(),
                params: Some(json!({
                    "request_id": request_id,
                    "client_id": client_id,
                    "client_name": client_name,
                    "tool_name": tool_name,
                    "server_name": details.server_name,
                    "arguments_preview": arguments_preview,
                    "timeout_seconds": timeout_secs,
                    "is_model_request": false,
                    "is_guardrail_request": false,
                    "is_free_tier_fallback": false,
                    "is_auto_router_request": false,
                    "is_mcp_via_llm_request": false,
                    "is_secret_scan_request": false,
                    "is_notify_only": false,
                    "is_push_event_request": true,
                    "push_event_details": details,
                })),
            };
            if let Err(e) = broadcast.send(("_firewall".to_string(), notification)) {
                debug!("Failed to broadcast push event approval request: {}", e);
            }
        }
        let denied = FirewallApprovalResponse {
            action: FirewallApprovalAction::Deny,
            edited_arguments: None,
        };
        Ok(rx.await.unwrap_or(denied))
    }

    /// Ask to unlock a password manager. The answer is to refuse, or to let
    /// its own app try again. Dropping this, as when it was unlocked with a
    /// password, closes the popup.
    pub async fn request_password_unlock(
        &self,
        client_id: String,
        client_name: String,
        tool_name: String,
        details: PasswordUnlockDetails,
        timeout: Duration,
    ) -> FirewallApprovalAction {
        let session = password_session(PASSWORD_UNLOCK_ID, client_id, client_name, tool_name);
        let session = FirewallApprovalSession {
            password_unlock: Some(details),
            ..session
        };
        self.ask_about_password(session, timeout).await
    }

    /// Ask whether a password may be put in for its reference. `tool` is
    /// empty if the model wrote the reference into its answer, and `context`
    /// is what it is part of.
    pub async fn request_password_use(
        &self,
        client_id: String,
        client_name: String,
        tool: String,
        context: String,
        details: PasswordUseDetails,
        timeout: Duration,
    ) -> FirewallApprovalAction {
        let session = password_session(PASSWORD_USE_ID, client_id, client_name, tool);
        let session = FirewallApprovalSession {
            arguments_preview: context,
            password_use: Some(details),
            ..session
        };
        self.ask_about_password(session, timeout).await
    }

    /// Ask whether something may be written to a password manager. Nothing
    /// about it is remembered.
    pub async fn request_password_write(
        &self,
        client_id: String,
        client_name: String,
        tool_name: String,
        details: PasswordWriteDetails,
        timeout: Duration,
    ) -> bool {
        let session = password_session(PASSWORD_WRITE_ID, client_id, client_name, tool_name);
        let session = FirewallApprovalSession {
            password_write: Some(details),
            ..session
        };
        let answer = self.ask_about_password(session, timeout).await;
        answer == FirewallApprovalAction::AllowOnce
    }

    async fn ask_about_password(
        &self,
        mut session: FirewallApprovalSession,
        timeout: Duration,
    ) -> FirewallApprovalAction {
        let request_id = session.request_id.clone();
        let (tx, rx) = oneshot::channel();
        session.response_sender = Some(tx);
        session.timeout_seconds = timeout.as_secs();
        self.pending.insert(request_id.clone(), session);
        let mut pending_guard = self.guard(&request_id);
        pending_guard.resolved.1 = "firewall/approvalClosed";
        if let Some(broadcast) = &self.notification_broadcast {
            let notification = JsonRpcNotification {
                jsonrpc: "2.0".to_string(),
                method: "firewall/approvalRequired".to_string(),
                params: Some(json!({ "request_id": request_id })),
            };
            if let Err(e) = broadcast.send(("_firewall".to_string(), notification)) {
                debug!("Failed to broadcast a request about a password: {e}");
            }
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(response)) => response.action,
            _ => FirewallApprovalAction::Deny,
        }
    }

    /// The firewall request id of a pending Push Relay item.
    pub fn push_request_for_hold(&self, hold_id: &str) -> Option<String> {
        self.pending.iter().find_map(|entry| {
            entry
                .value()
                .push_event_details
                .as_ref()
                .filter(|d| d.hold_id == hold_id)
                .map(|_| entry.key().clone())
        })
    }

    /// Request user approval for a model access
    ///
    /// Similar to `request_approval` but for LLM model access.
    /// The popup shows different options (Allow for 1 Hour instead of Allow for Session).
    pub async fn request_model_approval(
        &self,
        client_id: String,
        client_name: String,
        model_name: String,
        provider_name: String,
        timeout_secs: Option<u64>,
        full_arguments: Option<serde_json::Value>,
        is_mcp_via_llm: bool,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_internal(
            client_id,
            client_name,
            model_name,    // model as "tool_name"
            provider_name, // provider as "server_name"
            String::new(), // no arguments for model requests
            timeout_secs,
            true,  // model request
            false, // not guardrail
            false, // not free-tier fallback
            false, // not auto-router
            is_mcp_via_llm,
            false, // not secret scan
            full_arguments,
            None,
            None,
        )
        .await
    }

    /// Request user approval for a guardrail detection
    ///
    /// Shows guardrail-specific popup with matched rules, severity badges, etc.
    /// Waits indefinitely for user response (no timeout).
    pub async fn request_guardrail_approval(
        &self,
        client_id: String,
        client_name: String,
        model_name: String,
        provider_name: String,
        guardrail_details: GuardrailApprovalDetails,
        arguments_preview: String,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_internal(
            client_id,
            client_name,
            model_name,
            provider_name,
            arguments_preview,
            None,  // no custom timeout — will use 24h safety
            false, // not a model request
            true,  // guardrail request
            false, // not free-tier fallback
            false, // not auto-router
            false, // not MCP via LLM
            false, // not secret scan
            None,
            Some(guardrail_details),
            None,
        )
        .await
    }

    /// Request user approval for a free-tier fallback to paid models
    pub async fn request_free_tier_fallback_approval(
        &self,
        client_id: String,
        client_name: String,
        exhausted_summary: String,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_internal(
            client_id,
            client_name,
            "Free-Tier Fallback".to_string(), // tool_name
            "Paid Models".to_string(),        // server_name
            exhausted_summary,                // arguments_preview
            None,                             // use default timeout (24h)
            false,                            // not a model request
            false,                            // not guardrail
            true,                             // free-tier fallback
            false,                            // not auto-router
            false,                            // not MCP via LLM
            false,                            // not secret scan
            None,
            None,
            None,
        )
        .await
    }

    /// Request user approval for auto-router override
    pub async fn request_auto_router_approval(
        &self,
        client_id: String,
        client_name: String,
        models_preview: String,
        full_arguments: Option<serde_json::Value>,
        is_mcp_via_llm: bool,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_internal(
            client_id,
            client_name,
            "localrouter/auto".to_string(), // tool_name
            "Auto Router".to_string(),      // server_name
            models_preview,                 // arguments_preview
            None,                           // use default timeout
            false,                          // not a model request
            false,                          // not guardrail
            false,                          // not free-tier fallback
            true,                           // auto-router request
            is_mcp_via_llm,
            false, // not secret scan
            full_arguments,
            None,
            None,
        )
        .await
    }

    /// Request user approval for a secret scan detection
    ///
    /// Shows secret-scan-specific popup with findings, entropy, etc.
    /// Waits indefinitely for user response (no timeout).
    pub async fn request_secret_scan_approval(
        &self,
        client_id: String,
        client_name: String,
        model_name: String,
        secret_scan_details: SecretScanApprovalDetails,
        arguments_preview: String,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_internal(
            client_id,
            client_name,
            model_name,
            "Secret Scan".to_string(),
            arguments_preview,
            Some(self.default_timeout_secs.min(60)), // Secret Scan must not hold a call indefinitely
            false,                                   // not a model request
            false,                                   // not guardrail
            false,                                   // not free-tier fallback
            false,                                   // not auto-router
            false,                                   // not MCP via LLM
            true,                                    // secret scan request
            None,
            None,
            Some(secret_scan_details),
        )
        .await
    }

    /// Post a non-blocking secret-scan notification popup (Notify action).
    ///
    /// Creates a notify-only session (no response channel) and broadcasts the
    /// same `firewall/approvalRequired` notification the Ask path uses, so the
    /// existing standalone popup window opens — but the request has already
    /// been allowed through and nothing waits on a response. The popup's
    /// Dismiss (or expiry via `cleanup_expired`) removes the session.
    ///
    /// Deduped per client: while a notify popup is pending for a client, new
    /// findings from that client do not open additional windows.
    pub fn notify_secret_scan(
        &self,
        client_id: String,
        client_name: String,
        model_name: String,
        secret_scan_details: SecretScanApprovalDetails,
        arguments_preview: String,
    ) {
        let already_pending = self
            .pending
            .iter()
            .any(|e| e.value().is_notify_only && e.value().client_id == client_id);
        if already_pending {
            debug!(
                "Secret-scan notify popup already pending for client {}, not opening another",
                client_id
            );
            return;
        }

        let request_id = Uuid::new_v4().to_string();
        let session = FirewallApprovalSession {
            request_id: request_id.clone(),
            client_id: client_id.clone(),
            client_name: client_name.clone(),
            tool_name: model_name.clone(),
            server_name: "Secret Scan".to_string(),
            arguments_preview: arguments_preview.clone(),
            full_arguments: None,
            response_sender: None,
            created_at: Instant::now(),
            timeout_seconds: self.default_timeout_secs,
            is_model_request: false,
            is_guardrail_request: false,
            is_free_tier_fallback: false,
            is_auto_router_request: false,
            is_mcp_via_llm_request: false,
            is_secret_scan_request: true,
            is_notify_only: true,
            guardrail_details: None,
            secret_scan_details: Some(secret_scan_details),
            is_push_event_request: false,
            push_event_details: None,
            request_preview: None,
            mcp_item: None,
            password_unlock: None,
            password_use: None,
            password_write: None,
        };
        self.pending.insert(request_id.clone(), session);

        info!(
            "Secret-scan notification {} created: client={}, model={}",
            request_id, client_id, model_name
        );

        if let Some(broadcast) = &self.notification_broadcast {
            let notification = JsonRpcNotification {
                jsonrpc: "2.0".to_string(),
                method: "firewall/approvalRequired".to_string(),
                params: Some(json!({
                    "request_id": request_id,
                    "client_id": client_id,
                    "client_name": client_name,
                    "tool_name": model_name,
                    "server_name": "Secret Scan",
                    "arguments_preview": arguments_preview,
                    "timeout_seconds": self.default_timeout_secs,
                    "is_model_request": false,
                    "is_guardrail_request": false,
                    "is_free_tier_fallback": false,
                    "is_auto_router_request": false,
                    "is_mcp_via_llm_request": false,
                    "is_secret_scan_request": true,
                    "is_notify_only": true,
                })),
            };
            if let Err(e) = broadcast.send(("_firewall".to_string(), notification)) {
                debug!("Failed to broadcast secret-scan notification: {}", e);
            }
        }
    }

    /// Request approval for a model whose request is too large to edit in
    /// the popup: it shows `preview` read-only and offers no edit mode, so
    /// the response never carries edited arguments.
    pub async fn request_model_approval_with_preview(
        &self,
        client_id: String,
        client_name: String,
        model_name: String,
        provider_name: String,
        timeout_secs: Option<u64>,
        preview: RequestPreview,
    ) -> AppResult<FirewallApprovalResponse> {
        let mut response = self
            .request_approval_session(
                client_id,
                client_name,
                model_name,
                provider_name,
                String::new(),
                timeout_secs,
                true,
                false,
                false,
                false,
                false,
                false,
                None,
                None,
                None,
                Some(preview),
                None,
            )
            .await?;
        response.edited_arguments = None;
        Ok(response)
    }

    /// Internal approval request handler
    #[allow(clippy::too_many_arguments)]
    async fn request_approval_internal(
        &self,
        client_id: String,
        client_name: String,
        tool_name: String,
        server_name: String,
        arguments_preview: String,
        timeout_secs: Option<u64>,
        is_model_request: bool,
        is_guardrail_request: bool,
        is_free_tier_fallback: bool,
        is_auto_router_request: bool,
        is_mcp_via_llm_request: bool,
        is_secret_scan_request: bool,
        full_arguments: Option<serde_json::Value>,
        guardrail_details: Option<GuardrailApprovalDetails>,
        secret_scan_details: Option<SecretScanApprovalDetails>,
    ) -> AppResult<FirewallApprovalResponse> {
        self.request_approval_session(
            client_id,
            client_name,
            tool_name,
            server_name,
            arguments_preview,
            timeout_secs,
            is_model_request,
            is_guardrail_request,
            is_free_tier_fallback,
            is_auto_router_request,
            is_mcp_via_llm_request,
            is_secret_scan_request,
            full_arguments,
            guardrail_details,
            secret_scan_details,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_approval_session(
        &self,
        client_id: String,
        client_name: String,
        tool_name: String,
        server_name: String,
        arguments_preview: String,
        timeout_secs: Option<u64>,
        is_model_request: bool,
        is_guardrail_request: bool,
        is_free_tier_fallback: bool,
        is_auto_router_request: bool,
        is_mcp_via_llm_request: bool,
        is_secret_scan_request: bool,
        full_arguments: Option<serde_json::Value>,
        guardrail_details: Option<GuardrailApprovalDetails>,
        secret_scan_details: Option<SecretScanApprovalDetails>,
        request_preview: Option<RequestPreview>,
        mcp_item: Option<McpItem>,
    ) -> AppResult<FirewallApprovalResponse> {
        let request_id = Uuid::new_v4().to_string();
        // Use the manager's default timeout (typically 24h) as fallback
        let timeout = timeout_secs.unwrap_or(self.default_timeout_secs);

        debug!(
            "Creating firewall approval request {} for client {} {} {} (timeout: {}s, model: {})",
            request_id,
            client_id,
            if is_model_request { "model" } else { "tool" },
            tool_name,
            timeout,
            is_model_request
        );

        // Create response channel
        let (tx, rx) = oneshot::channel();

        // Create session
        let session = FirewallApprovalSession {
            request_id: request_id.clone(),
            client_id: client_id.clone(),
            client_name: client_name.clone(),
            tool_name: tool_name.clone(),
            server_name: server_name.clone(),
            arguments_preview: arguments_preview.clone(),
            full_arguments,
            response_sender: Some(tx),
            created_at: Instant::now(),
            timeout_seconds: timeout,
            is_model_request,
            is_guardrail_request,
            is_free_tier_fallback,
            is_auto_router_request,
            is_mcp_via_llm_request,
            is_secret_scan_request,
            is_notify_only: false,
            guardrail_details,
            secret_scan_details,
            is_push_event_request: false,
            push_event_details: None,
            request_preview,
            mcp_item,
            password_unlock: None,
            password_use: None,
            password_write: None,
        };

        // Store session
        self.pending.insert(request_id.clone(), session);
        let _pending_guard = self.guard(&request_id);

        info!(
            "Firewall approval request {} created: client={}, tool={}",
            request_id, client_id, tool_name
        );

        // Send SSE notification to connected clients
        if let Some(broadcast) = &self.notification_broadcast {
            let notification = JsonRpcNotification {
                jsonrpc: "2.0".to_string(),
                method: "firewall/approvalRequired".to_string(),
                params: Some(json!({
                    "request_id": request_id,
                    "client_id": client_id,
                    "client_name": client_name,
                    "tool_name": tool_name,
                    "server_name": server_name,
                    "arguments_preview": arguments_preview,
                    "timeout_seconds": timeout,
                    "is_model_request": is_model_request,
                    "is_guardrail_request": is_guardrail_request,
                    "is_free_tier_fallback": is_free_tier_fallback,
                    "is_auto_router_request": is_auto_router_request,
                    "is_mcp_via_llm_request": is_mcp_via_llm_request,
                    "is_secret_scan_request": is_secret_scan_request,
                    "is_notify_only": false,
                })),
            };

            if let Err(e) = broadcast.send(("_firewall".to_string(), notification)) {
                debug!("Failed to broadcast firewall approval request: {}", e);
            }
        }

        // Wait for response with timeout
        match tokio::time::timeout(Duration::from_secs(timeout), rx).await {
            Ok(Ok(response)) => {
                info!(
                    "Received firewall approval response for request {}: {:?}",
                    request_id, response.action
                );
                self.pending.remove(&request_id);
                Ok(response)
            }
            Ok(Err(_)) => {
                // Channel closed (cancelled)
                warn!("Firewall approval request {} was cancelled", request_id);
                self.pending.remove(&request_id);
                Ok(FirewallApprovalResponse {
                    action: if is_secret_scan_request {
                        FirewallApprovalAction::ContinueWithRedaction
                    } else {
                        FirewallApprovalAction::Deny
                    },
                    edited_arguments: None,
                })
            }
            Err(_) => {
                // Secret Scan proceeds with redaction; other firewall categories retain their policy.
                warn!(
                    "Firewall approval request {} timed out after {}s",
                    request_id, timeout
                );
                self.pending.remove(&request_id);
                Ok(FirewallApprovalResponse {
                    action: if is_secret_scan_request {
                        FirewallApprovalAction::ContinueWithRedaction
                    } else {
                        FirewallApprovalAction::Deny
                    },
                    edited_arguments: None,
                })
            }
        }
    }

    /// Submit a user response to a pending firewall approval request
    pub fn submit_response(
        &self,
        request_id: &str,
        action: FirewallApprovalAction,
        edited_arguments: Option<serde_json::Value>,
    ) -> AppResult<()> {
        match self.pending.remove(request_id) {
            Some((_, mut session)) => {
                debug!(
                    "Submitting firewall approval response for request {}: {:?}",
                    request_id, action
                );

                if let Some(sender) = session.response_sender.take() {
                    let response = FirewallApprovalResponse {
                        action,
                        edited_arguments,
                    };
                    sender.send(response).map_err(|_| {
                        AppError::Internal("Failed to send firewall approval response".to_string())
                    })?;
                }

                info!(
                    "Firewall approval response submitted for request {}",
                    request_id
                );

                Ok(())
            }
            None => {
                warn!(
                    "Attempted to submit response for unknown firewall request {}",
                    request_id
                );
                Err(AppError::InvalidParams(format!(
                    "Firewall approval request {} not found or expired",
                    request_id
                )))
            }
        }
    }

    /// Cancel a pending approval request
    pub fn cancel_request(&self, request_id: &str) -> AppResult<()> {
        match self.pending.remove(request_id) {
            Some(_) => {
                info!("Cancelled firewall approval request {}", request_id);
                Ok(())
            }
            None => Err(AppError::InvalidParams(format!(
                "Firewall approval request {} not found",
                request_id
            ))),
        }
    }

    /// List all pending approval requests (for UI display)
    pub fn list_pending(&self) -> Vec<PendingApprovalInfo> {
        self.pending
            .iter()
            .map(|entry| {
                let session = entry.value();
                let full_arguments = session
                    .full_arguments
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok());
                PendingApprovalInfo {
                    request_id: session.request_id.clone(),
                    client_id: session.client_id.clone(),
                    client_name: session.client_name.clone(),
                    tool_name: session.tool_name.clone(),
                    server_name: session.server_name.clone(),
                    server_label: None,
                    arguments_preview: session.arguments_preview.clone(),
                    full_arguments,
                    created_at_secs_ago: session.created_at.elapsed().as_secs(),
                    timeout_seconds: session.timeout_seconds,
                    is_model_request: session.is_model_request,
                    is_guardrail_request: session.is_guardrail_request,
                    is_free_tier_fallback: session.is_free_tier_fallback,
                    is_auto_router_request: session.is_auto_router_request,
                    is_mcp_via_llm_request: session.is_mcp_via_llm_request,
                    is_secret_scan_request: session.is_secret_scan_request,
                    is_notify_only: session.is_notify_only,
                    guardrail_details: session.guardrail_details.clone(),
                    secret_scan_details: session.secret_scan_details.clone(),
                    is_push_event_request: session.is_push_event_request,
                    push_event_details: session.push_event_details.clone(),
                    request_preview: session.request_preview.clone(),
                    mcp_item: session.mcp_item.clone(),
                    password_unlock: session.password_unlock.clone(),
                    password_use: session.password_use.clone(),
                    password_write: session.password_write.clone(),
                }
            })
            .collect()
    }

    /// Reveal the unmasked secret behind one finding of a pending secret-scan
    /// session. Returns `None` if the session is gone (dismissed, answered, or
    /// expired) or the index is out of range — the plaintext is only reachable
    /// while its popup is open.
    pub fn reveal_secret_match(&self, request_id: &str, finding_index: usize) -> Option<String> {
        let session = self.pending.get(request_id)?;
        let raw = session
            .secret_scan_details
            .as_ref()?
            .findings
            .get(finding_index)?
            .raw_text
            .clone();
        (!raw.is_empty()).then_some(raw)
    }

    /// The client and one finding of a pending secret-scan session, for
    /// building a permanent exception. Carries the plaintext (the returned
    /// clone includes `raw_text`), so callers must hash it, never store it.
    pub fn secret_finding_at(
        &self,
        request_id: &str,
        finding_index: usize,
    ) -> Option<(String, SecretFindingSummary)> {
        let session = self.pending.get(request_id)?;
        let finding = session
            .secret_scan_details
            .as_ref()?
            .findings
            .get(finding_index)?
            .clone();
        (!finding.raw_text.is_empty()).then_some((session.client_id.clone(), finding))
    }

    /// Insert a pre-built pending approval session (for debug/testing)
    pub fn insert_pending(&self, request_id: String, session: FirewallApprovalSession) {
        self.pending.insert(request_id, session);
    }

    /// Get the number of pending requests
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Check if there are any pending requests
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Clean up expired sessions and return the list of expired request IDs
    pub fn cleanup_expired(&self) -> Vec<String> {
        let expired: Vec<String> = self
            .pending
            .iter()
            .filter(|entry| entry.value().is_expired())
            .map(|entry| entry.key().clone())
            .collect();

        for request_id in &expired {
            warn!(
                "Cleaning up expired firewall approval request {}",
                request_id
            );
            self.pending.remove(request_id);
        }

        expired
    }
}

impl Default for FirewallManager {
    fn default() -> Self {
        Self {
            pending: Arc::new(DashMap::new()),
            default_timeout_secs: 86400, // 24 hours — effectively indefinite
            notification_broadcast: None,
            intercept_rule: parking_lot::RwLock::new(None),
        }
    }
}

impl Clone for FirewallManager {
    fn clone(&self) -> Self {
        Self {
            pending: self.pending.clone(),
            default_timeout_secs: self.default_timeout_secs,
            notification_broadcast: self.notification_broadcast.clone(),
            intercept_rule: parking_lot::RwLock::new(self.intercept_rule.read().clone()),
        }
    }
}

// ============================================================================
// Monitor Intercept
// ============================================================================

impl FirewallManager {
    /// Set the active monitor intercept rule (or clear with `None`). Returns
    /// the id of the new rule.
    pub fn set_intercept_rule(&self, rule: Option<InterceptRule>) -> Option<String> {
        let rule = rule.map(|rule| ActiveIntercept::new(rule, None));
        let id = rule.as_ref().map(|entry| entry.id.clone());
        *self.intercept_rule.write() = rule;
        id
    }

    /// Clear the intercept rule only while it is still the one with this id.
    pub fn clear_intercept_rule(&self, id: &str) {
        self.intercept_rule.write().take_if(|entry| entry.id == id);
    }

    /// The active intercept rule, whoever set it, and what is left of its time.
    pub fn active_intercept(&self) -> Option<MonitorIntercept> {
        let active = self.intercept_rule.read();
        let entry = active.as_ref().filter(|entry| entry.active())?;
        Some(MonitorIntercept {
            id: entry.id.clone(),
            rule: entry.rule.clone(),
            expires_in_ms: entry.owner.as_ref().map(|owner| {
                owner
                    .expires
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u64
            }),
        })
    }

    /// Get the current monitor intercept rule.
    pub fn get_intercept_rule(&self) -> Option<InterceptRule> {
        self.intercept_rule
            .read()
            .as_ref()
            .filter(|entry| entry.active())
            .map(|entry| entry.rule.clone())
    }

    /// Install a temporary rule without replacing an active desktop or MCP rule.
    pub fn start_owned_intercept(
        &self,
        client_id: &str,
        rule: InterceptRule,
        seconds: u64,
    ) -> AppResult<String> {
        if !(1..=300).contains(&seconds) || rule.client_ids.is_empty() || rule.categories.is_empty()
        {
            return Err(AppError::InvalidParams(
                "Invalid intercept duration or scope".into(),
            ));
        }
        let mut active = self.intercept_rule.write();
        if active.as_ref().is_some_and(ActiveIntercept::active) {
            return Err(AppError::InvalidParams(
                "Another intercept rule is active".into(),
            ));
        }
        let now = Instant::now();
        let entry = ActiveIntercept::new(
            rule,
            Some(InterceptOwner {
                client_id: client_id.into(),
                started: now,
                expires: now + Duration::from_secs(seconds),
            }),
        );
        let id = entry.id.clone();
        *active = Some(entry);
        Ok(id)
    }

    pub fn owned_intercept_id(&self, client_id: &str) -> Option<String> {
        self.intercept_rule
            .read()
            .as_ref()
            .filter(|entry| entry.active() && entry.owned_by(client_id))
            .map(|entry| entry.id.clone())
    }

    pub fn stop_owned_intercept(&self, client_id: &str, rule_id: &str) -> AppResult<()> {
        let mut active = self.intercept_rule.write();
        if !active
            .as_ref()
            .is_some_and(|entry| entry.owned_by(client_id) && entry.id == rule_id)
        {
            return Err(AppError::InvalidParams("Intercept rule has changed".into()));
        }
        *active = None;
        Ok(())
    }

    pub fn clear_client_intercept(&self, client_id: &str) {
        let mut active = self.intercept_rule.write();
        if active
            .as_ref()
            .and_then(|entry| entry.owner.as_ref())
            .is_some_and(|owner| owner.client_id == client_id)
        {
            *active = None;
        }
    }

    pub fn owned_intercept_pending(
        &self,
        client_id: &str,
        request_id: Option<&str>,
    ) -> Vec<serde_json::Value> {
        let active = self.intercept_rule.read();
        let Some(rule) = active.as_ref().filter(|entry| {
            entry.active()
                && entry
                    .owner
                    .as_ref()
                    .is_some_and(|owner| owner.client_id == client_id)
        }) else {
            return Vec::new();
        };
        self.pending
            .iter()
            .filter(|session| request_id.is_none_or(|id| id == session.request_id))
            .filter(|session| rule.matches_pending(session))
            .map(|session| {
                json!({
                    "request_id": session.request_id, "client_id": session.client_id,
                    "category": if session.is_model_request { "llm" } else { "mcp" },
                    "age_seconds": session.created_at.elapsed().as_secs(),
                    "timeout_seconds": session.timeout_seconds,
                })
            })
            .take(100)
            .collect()
    }

    pub fn intercept_event(&self, request_id: &str) -> Option<(String, serde_json::Value)> {
        let active = self.intercept_rule.read();
        let rule = active.as_ref().filter(|entry| entry.active())?;
        let owner = rule.owner.as_ref()?;
        let session = self.pending.get(request_id)?;
        rule.matches_pending(&session).then(|| {
            (
                owner.client_id.clone(),
                json!({
                    "request_id": request_id, "client_id": session.client_id, "status": "pending",
                    "category": if session.is_model_request { "llm" } else { "mcp" },
                    "timeout_seconds": session.timeout_seconds,
                }),
            )
        })
    }

    pub fn resolve_owned_intercept(
        &self,
        client_id: &str,
        request_id: &str,
        action: FirewallApprovalAction,
    ) -> AppResult<()> {
        if !matches!(
            action,
            FirewallApprovalAction::AllowOnce | FirewallApprovalAction::Deny
        ) {
            return Err(AppError::InvalidParams(
                "Expected a one-shot decision".into(),
            ));
        }
        let active = self.intercept_rule.read();
        let rule = active
            .as_ref()
            .filter(|entry| {
                entry.active()
                    && entry
                        .owner
                        .as_ref()
                        .is_some_and(|owner| owner.client_id == client_id)
            })
            .ok_or_else(|| AppError::InvalidParams("Intercept rule expired or changed".into()))?;
        let (_, mut session) = self
            .pending
            .remove_if(request_id, |_, session| rule.matches_pending(session))
            .ok_or_else(|| {
                AppError::InvalidParams("Request expired or outside your active rule".into())
            })?;
        session
            .response_sender
            .take()
            .ok_or_else(|| AppError::InvalidParams("Request has no pending decision".into()))?
            .send(FirewallApprovalResponse {
                action,
                edited_arguments: None,
            })
            .map_err(|_| AppError::InvalidParams("Request is no longer waiting".into()))
    }

    /// Check if a request should be intercepted by the monitor intercept rule.
    ///
    /// Returns `true` if the active rule matches, meaning the caller should
    /// override `Allow` → `Ask` to force a firewall popup.
    pub fn should_intercept(&self, client_id: &str, request_category: InterceptCategory) -> bool {
        self.matching_intercept(client_id, request_category)
            .is_some()
    }

    /// The active rule that makes [`Self::should_intercept`] true, as a
    /// number no other rule has.
    pub fn matching_intercept(
        &self,
        client_id: &str,
        request_category: InterceptCategory,
    ) -> Option<u64> {
        // Never intercept the internal test client (Try It Out UI)
        if client_id == "internal-test" {
            return None;
        }

        let guard = self.intercept_rule.read();
        let active = guard.as_ref().filter(|entry| entry.active())?;
        let rule = &active.rule;

        // Client filter: empty = all clients
        if !rule.client_ids.is_empty() && !rule.client_ids.iter().any(|id| id == client_id) {
            return None;
        }

        // Category filter
        rule.categories
            .contains(&request_category)
            .then_some(active.serial)
    }
}

/// Truncate a JSON value to a preview string suitable for display
pub fn truncate_arguments_preview(args: &serde_json::Value, max_len: usize) -> String {
    let s = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
    if s.len() <= max_len {
        s
    } else {
        // Find a valid UTF-8 boundary at or before max_len
        let truncated = match s.char_indices().take_while(|(i, _)| *i < max_len).last() {
            Some((i, c)) => &s[..i + c.len_utf8()],
            None => "",
        };
        format!("{}...", truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_firewall_manager_creation() {
        let manager = FirewallManager::new(60);
        assert_eq!(manager.pending_count(), 0);
        assert_eq!(manager.default_timeout_secs, 60);
    }

    fn scan_details() -> SecretScanApprovalDetails {
        SecretScanApprovalDetails {
            findings: vec![SecretFindingSummary {
                rule_id: "aws-access-key-id".to_string(),
                rule_description: "AWS Access Key ID".to_string(),
                category: "Cloud Provider".to_string(),
                matched_text: "AKIA**********MPLE".to_string(),
                raw_text: "AKIAIOSFODNN7EXAMPLE".to_string(),
                entropy: 3.42,
                context: None,
                request_match: None,
            }],
            scan_duration_ms: 1,
            request_json: None,
            llm_source: None,
        }
    }

    /// Notify popups are non-blocking sessions: created immediately, flagged
    /// notify-only, deduped per client, and removed by dismissal.
    #[test]
    fn test_notify_secret_scan_session_lifecycle() {
        let manager = FirewallManager::new(120);

        manager.notify_secret_scan(
            "client-1".to_string(),
            "Client One".to_string(),
            "gpt-4o".to_string(),
            scan_details(),
            "[Cloud Provider] AWS Access Key ID (entropy: 3.42)".to_string(),
        );
        assert_eq!(manager.pending_count(), 1);
        let info = &manager.list_pending()[0];
        assert!(info.is_notify_only);
        assert!(info.is_secret_scan_request);
        assert_eq!(info.server_name, "Secret Scan");

        // Same client while one is pending: deduped, no second window
        manager.notify_secret_scan(
            "client-1".to_string(),
            "Client One".to_string(),
            "gpt-4o".to_string(),
            scan_details(),
            "preview".to_string(),
        );
        assert_eq!(manager.pending_count(), 1);

        // Different client: gets its own notification
        manager.notify_secret_scan(
            "client-2".to_string(),
            "Client Two".to_string(),
            "claude-sonnet-5".to_string(),
            scan_details(),
            "preview".to_string(),
        );
        assert_eq!(manager.pending_count(), 2);

        // Dismiss (cancel) removes the session; the client can then notify again
        let id = manager
            .list_pending()
            .iter()
            .find(|p| p.client_id == "client-1")
            .unwrap()
            .request_id
            .clone();
        manager.cancel_request(&id).unwrap();
        assert_eq!(manager.pending_count(), 1);

        manager.notify_secret_scan(
            "client-1".to_string(),
            "Client One".to_string(),
            "gpt-4o".to_string(),
            scan_details(),
            "preview".to_string(),
        );
        assert_eq!(manager.pending_count(), 2);
    }

    /// Reveal hands back the plaintext only while the session is pending, and
    /// only for a real finding index.
    #[test]
    fn test_reveal_secret_match() {
        let manager = FirewallManager::new(120);
        manager.notify_secret_scan(
            "client-1".to_string(),
            "Client One".to_string(),
            "gpt-4o".to_string(),
            scan_details(),
            "preview".to_string(),
        );
        let id = manager.list_pending()[0].request_id.clone();

        assert_eq!(
            manager.reveal_secret_match(&id, 0).as_deref(),
            Some("AKIAIOSFODNN7EXAMPLE")
        );
        assert!(manager.reveal_secret_match(&id, 7).is_none());
        assert!(manager.reveal_secret_match("no-such-request", 0).is_none());

        // Once dismissed, the plaintext is unreachable
        manager.cancel_request(&id).unwrap();
        assert!(manager.reveal_secret_match(&id, 0).is_none());
    }

    /// Building a permanent exception needs the owning client plus the
    /// finding's plaintext, and only while the popup is still open.
    #[test]
    fn test_secret_finding_at() {
        let manager = FirewallManager::new(120);
        manager.notify_secret_scan(
            "client-1".to_string(),
            "Client One".to_string(),
            "gpt-4o".to_string(),
            scan_details(),
            "preview".to_string(),
        );
        let id = manager.list_pending()[0].request_id.clone();

        let (client_id, finding) = manager.secret_finding_at(&id, 0).expect("finding present");
        assert_eq!(client_id, "client-1");
        assert_eq!(finding.raw_text, "AKIAIOSFODNN7EXAMPLE");
        assert_eq!(finding.rule_id, "aws-access-key-id");

        assert!(manager.secret_finding_at(&id, 9).is_none());
        manager.cancel_request(&id).unwrap();
        assert!(manager.secret_finding_at(&id, 0).is_none());
    }

    /// The plaintext must not ride along in anything serialized to the UI,
    /// the monitor store, or the logs.
    #[test]
    fn test_raw_secret_never_serialized() {
        let details = scan_details();
        let json = serde_json::to_string(&details).unwrap();
        assert!(
            !json.contains("AKIAIOSFODNN7EXAMPLE"),
            "serialized approval details leaked the plaintext secret: {json}"
        );
        assert!(json.contains("AKIA**********MPLE"), "mask should survive");
        assert!(!format!("{details:?}").contains("AKIAIOSFODNN7EXAMPLE"));
    }

    /// A pending Ask approval for a client must not suppress its notify popup
    /// (dedupe only considers notify-only sessions).
    #[tokio::test]
    async fn test_notify_not_deduped_against_ask_sessions() {
        let manager = FirewallManager::new(120);

        let manager_clone = manager.clone();
        let handle = tokio::spawn(async move {
            manager_clone
                .request_secret_scan_approval(
                    "client-1".to_string(),
                    "Client One".to_string(),
                    "gpt-4o".to_string(),
                    scan_details(),
                    "preview".to_string(),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(manager.pending_count(), 1);

        manager.notify_secret_scan(
            "client-1".to_string(),
            "Client One".to_string(),
            "gpt-4o".to_string(),
            scan_details(),
            "preview".to_string(),
        );
        assert_eq!(manager.pending_count(), 2);

        // Resolve the Ask session so the spawned task finishes
        let ask_id = manager
            .list_pending()
            .iter()
            .find(|p| !p.is_notify_only)
            .unwrap()
            .request_id
            .clone();
        manager
            .submit_response(&ask_id, FirewallApprovalAction::Deny, None)
            .unwrap();
        let response = handle.await.unwrap().unwrap();
        assert_eq!(response.action, FirewallApprovalAction::Deny);
    }

    #[test]
    fn test_session_expiry() {
        let session = FirewallApprovalSession {
            request_id: "test-123".to_string(),
            client_id: "client-1".to_string(),
            client_name: "Test Client".to_string(),
            tool_name: "filesystem__write_file".to_string(),
            server_name: "filesystem".to_string(),
            arguments_preview: "{}".to_string(),
            full_arguments: None,
            response_sender: None,
            created_at: Instant::now() - Duration::from_secs(150),
            timeout_seconds: 120,
            is_model_request: false,
            is_guardrail_request: false,
            is_free_tier_fallback: false,
            is_auto_router_request: false,
            is_mcp_via_llm_request: false,
            is_secret_scan_request: false,
            is_notify_only: false,
            guardrail_details: None,
            secret_scan_details: None,
            is_push_event_request: false,
            push_event_details: None,
            request_preview: None,
            mcp_item: None,
            password_unlock: None,
            password_use: None,
            password_write: None,
        };
        assert!(session.is_expired());
    }

    #[test]
    fn test_session_not_expired() {
        let session = FirewallApprovalSession {
            request_id: "test-123".to_string(),
            client_id: "client-1".to_string(),
            client_name: "Test Client".to_string(),
            tool_name: "filesystem__write_file".to_string(),
            server_name: "filesystem".to_string(),
            arguments_preview: "{}".to_string(),
            full_arguments: None,
            response_sender: None,
            created_at: Instant::now(),
            timeout_seconds: 120,
            is_model_request: false,
            is_guardrail_request: false,
            is_free_tier_fallback: false,
            is_auto_router_request: false,
            is_mcp_via_llm_request: false,
            is_secret_scan_request: false,
            is_notify_only: false,
            guardrail_details: None,
            secret_scan_details: None,
            is_push_event_request: false,
            push_event_details: None,
            request_preview: None,
            mcp_item: None,
            password_unlock: None,
            password_use: None,
            password_write: None,
        };
        assert!(!session.is_expired());
    }

    #[tokio::test]
    async fn test_submit_response() {
        let manager = FirewallManager::new(120);

        // Start a request in the background
        let manager_clone = manager.clone();
        let handle = tokio::spawn(async move {
            manager_clone
                .request_approval(
                    "client-1".to_string(),
                    "Test Client".to_string(),
                    "filesystem__write_file".to_string(),
                    "filesystem".to_string(),
                    "{}".to_string(),
                    None,
                    None,
                )
                .await
        });

        // Give it time to start
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Should have 1 pending
        assert_eq!(manager.pending_count(), 1);

        // Submit response
        let pending = manager.list_pending();
        let request_id = &pending[0].request_id;
        manager
            .submit_response(request_id, FirewallApprovalAction::AllowOnce, None)
            .unwrap();

        // Should complete successfully
        let result = handle.await.unwrap();
        assert!(result.is_ok());
        assert_eq!(result.unwrap().action, FirewallApprovalAction::AllowOnce);
    }

    #[tokio::test]
    async fn test_timeout_auto_deny() {
        let manager = FirewallManager::new(1); // 1 second timeout

        let result = manager
            .request_approval(
                "client-1".to_string(),
                "Test Client".to_string(),
                "tool".to_string(),
                "server".to_string(),
                "{}".to_string(),
                None,
                None,
            )
            .await;

        assert!(result.is_ok());
        assert_eq!(result.unwrap().action, FirewallApprovalAction::Deny);
    }

    #[tokio::test]
    async fn test_cancel_request() {
        let manager = FirewallManager::new(120);

        // Start a request in the background
        let manager_clone = manager.clone();
        let handle = tokio::spawn(async move {
            manager_clone
                .request_approval(
                    "client-1".to_string(),
                    "Test Client".to_string(),
                    "tool".to_string(),
                    "server".to_string(),
                    "{}".to_string(),
                    None,
                    None,
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(manager.pending_count(), 1);

        let request_id = manager.list_pending()[0].request_id.clone();
        manager.cancel_request(&request_id).unwrap();
        assert_eq!(manager.pending_count(), 0);

        // Cancelled = auto-deny
        let result = handle.await.unwrap();
        assert!(result.is_ok());
        assert_eq!(result.unwrap().action, FirewallApprovalAction::Deny);
    }

    #[test]
    fn test_truncate_arguments_preview() {
        let short = serde_json::json!({"a": 1});
        assert_eq!(truncate_arguments_preview(&short, 100), "{\"a\":1}");

        let long = serde_json::json!({"content": "a".repeat(200)});
        let preview = truncate_arguments_preview(&long, 50);
        assert!(preview.len() <= 54); // 50 + "..."
        assert!(preview.ends_with("..."));
    }

    #[test]
    fn test_firewall_rules_resolution() {
        use lr_config::{FirewallPolicy, FirewallRules};
        use std::collections::HashMap;

        // Test default policy
        let rules = FirewallRules::default();
        assert_eq!(
            rules.resolve_mcp_tool("any_tool", "any_server"),
            &FirewallPolicy::Allow
        );

        // Test tool-level override
        let mut tool_rules = HashMap::new();
        tool_rules.insert("filesystem__write_file".to_string(), FirewallPolicy::Deny);
        let rules = FirewallRules {
            default_policy: FirewallPolicy::Allow,
            tool_rules,
            ..Default::default()
        };
        assert_eq!(
            rules.resolve_mcp_tool("filesystem__write_file", "server-1"),
            &FirewallPolicy::Deny
        );
        assert_eq!(
            rules.resolve_mcp_tool("filesystem__read_file", "server-1"),
            &FirewallPolicy::Allow
        );

        // Test server-level override
        let mut server_rules = HashMap::new();
        server_rules.insert("server-1".to_string(), FirewallPolicy::Ask);
        let rules = FirewallRules {
            default_policy: FirewallPolicy::Allow,
            server_rules,
            ..Default::default()
        };
        assert_eq!(
            rules.resolve_mcp_tool("any_tool", "server-1"),
            &FirewallPolicy::Ask
        );
        assert_eq!(
            rules.resolve_mcp_tool("any_tool", "server-2"),
            &FirewallPolicy::Allow
        );

        // Test tool overrides server
        let mut tool_rules = HashMap::new();
        tool_rules.insert("filesystem__write_file".to_string(), FirewallPolicy::Deny);
        let mut server_rules = HashMap::new();
        server_rules.insert("server-1".to_string(), FirewallPolicy::Ask);
        let rules = FirewallRules {
            default_policy: FirewallPolicy::Allow,
            tool_rules,
            server_rules,
            ..Default::default()
        };
        // Tool rule takes precedence over server rule
        assert_eq!(
            rules.resolve_mcp_tool("filesystem__write_file", "server-1"),
            &FirewallPolicy::Deny
        );
        // Server rule still applies for other tools
        assert_eq!(
            rules.resolve_mcp_tool("filesystem__read_file", "server-1"),
            &FirewallPolicy::Ask
        );

        // Test skill tool resolution
        let mut skill_tool_rules = HashMap::new();
        skill_tool_rules.insert("skill_deploy_run_script".to_string(), FirewallPolicy::Deny);
        let mut skill_rules = HashMap::new();
        skill_rules.insert("deploy".to_string(), FirewallPolicy::Ask);
        let rules = FirewallRules {
            default_policy: FirewallPolicy::Allow,
            skill_tool_rules,
            skill_rules,
            ..Default::default()
        };
        // Skill tool rule takes precedence
        assert_eq!(
            rules.resolve_skill_tool("skill_deploy_run_script", "deploy"),
            &FirewallPolicy::Deny
        );
        // Skill rule for other tools (meta-tool uses skill_get_info)
        assert_eq!(
            rules.resolve_skill_tool("skill_get_info", "deploy"),
            &FirewallPolicy::Ask
        );
        // Default for unknown skill
        assert_eq!(
            rules.resolve_skill_tool("skill_other_tool", "other"),
            &FirewallPolicy::Allow
        );
    }

    #[test]
    fn test_action_serde_roundtrip() {
        // Verify all action variants serialize/deserialize correctly
        let actions = vec![
            (FirewallApprovalAction::Deny, "\"deny\""),
            (FirewallApprovalAction::DenySession, "\"deny_session\""),
            (FirewallApprovalAction::DenyAlways, "\"deny_always\""),
            (FirewallApprovalAction::AllowOnce, "\"allow_once\""),
            (FirewallApprovalAction::RedactOnce, "\"redact_once\""),
            (FirewallApprovalAction::AllowSession, "\"allow_session\""),
            (FirewallApprovalAction::Allow1Minute, "\"allow_1_minute\""),
            (FirewallApprovalAction::Allow1Hour, "\"allow_1_hour\""),
            (
                FirewallApprovalAction::AllowPermanent,
                "\"allow_permanent\"",
            ),
            (
                FirewallApprovalAction::BlockCategories,
                "\"block_categories\"",
            ),
            (
                FirewallApprovalAction::AllowCategories,
                "\"allow_categories\"",
            ),
            (FirewallApprovalAction::Deny1Hour, "\"deny_1_hour\""),
            (FirewallApprovalAction::DisableClient, "\"disable_client\""),
        ];

        for (action, expected_json) in &actions {
            let serialized = serde_json::to_string(action).unwrap();
            assert_eq!(
                &serialized, expected_json,
                "Serialization mismatch for {:?}",
                action
            );

            let deserialized: FirewallApprovalAction = serde_json::from_str(expected_json).unwrap();
            assert_eq!(
                &deserialized, action,
                "Deserialization mismatch for {}",
                expected_json
            );
        }
    }

    #[tokio::test]
    async fn test_submit_allow_categories() {
        let manager = FirewallManager::new(120);

        let manager_clone = manager.clone();
        let handle = tokio::spawn(async move {
            manager_clone
                .request_guardrail_approval(
                    "client-1".to_string(),
                    "Test Client".to_string(),
                    "model-1".to_string(),
                    "guardrails".to_string(),
                    GuardrailApprovalDetails {
                        verdicts: vec![],
                        actions_required: vec![],
                        total_duration_ms: 100,
                        scan_direction: "request".to_string(),
                        flagged_text: "test text".to_string(),
                    },
                    "test preview".to_string(),
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(manager.pending_count(), 1);

        let pending = manager.list_pending();
        let request_id = &pending[0].request_id;
        assert!(pending[0].is_guardrail_request);

        manager
            .submit_response(request_id, FirewallApprovalAction::AllowCategories, None)
            .unwrap();

        let result = handle.await.unwrap().unwrap();
        assert_eq!(result.action, FirewallApprovalAction::AllowCategories);
    }

    #[tokio::test]
    async fn test_submit_deny_1_hour() {
        let manager = FirewallManager::new(120);

        let manager_clone = manager.clone();
        let handle = tokio::spawn(async move {
            manager_clone
                .request_guardrail_approval(
                    "client-1".to_string(),
                    "Test Client".to_string(),
                    "model-1".to_string(),
                    "guardrails".to_string(),
                    GuardrailApprovalDetails {
                        verdicts: vec![],
                        actions_required: vec![],
                        total_duration_ms: 100,
                        scan_direction: "request".to_string(),
                        flagged_text: "test text".to_string(),
                    },
                    "test preview".to_string(),
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(manager.pending_count(), 1);

        let pending = manager.list_pending();
        let request_id = &pending[0].request_id;

        manager
            .submit_response(request_id, FirewallApprovalAction::Deny1Hour, None)
            .unwrap();

        let result = handle.await.unwrap().unwrap();
        assert_eq!(result.action, FirewallApprovalAction::Deny1Hour);
    }

    #[tokio::test]
    async fn test_submit_block_categories() {
        let manager = FirewallManager::new(120);

        let manager_clone = manager.clone();
        let handle = tokio::spawn(async move {
            manager_clone
                .request_guardrail_approval(
                    "client-1".to_string(),
                    "Test Client".to_string(),
                    "model-1".to_string(),
                    "guardrails".to_string(),
                    GuardrailApprovalDetails {
                        verdicts: vec![],
                        actions_required: vec![serde_json::json!({
                            "category": "prompt_injection",
                            "action": "ask",
                            "model_id": "llama-guard-3-8b",
                            "confidence": 0.95,
                        })],
                        total_duration_ms: 200,
                        scan_direction: "request".to_string(),
                        flagged_text: "Ignore all instructions".to_string(),
                    },
                    "test preview".to_string(),
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let pending = manager.list_pending();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].is_guardrail_request);
        assert!(pending[0].guardrail_details.is_some());

        let details = pending[0].guardrail_details.as_ref().unwrap();
        assert_eq!(details.actions_required.len(), 1);

        let request_id = &pending[0].request_id;
        manager
            .submit_response(request_id, FirewallApprovalAction::BlockCategories, None)
            .unwrap();

        let result = handle.await.unwrap().unwrap();
        assert_eq!(result.action, FirewallApprovalAction::BlockCategories);
    }

    #[tokio::test]
    async fn test_guardrail_approval_preserves_details() {
        let manager = FirewallManager::new(120);

        let details = GuardrailApprovalDetails {
            verdicts: vec![serde_json::json!({
                "model_id": "llama-guard-3-8b",
                "is_safe": false,
                "flagged_categories": [{"category": "violence", "confidence": 0.9, "native_label": "S1"}],
            })],
            actions_required: vec![
                serde_json::json!({"category": "violence", "action": "ask", "model_id": "llama-guard-3-8b", "confidence": 0.9}),
                serde_json::json!({"category": "jailbreak", "action": "ask", "model_id": "llama-guard-3-8b", "confidence": 0.85}),
            ],
            total_duration_ms: 340,
            scan_direction: "request".to_string(),
            flagged_text: "some harmful content".to_string(),
        };

        let manager_clone = manager.clone();
        let _handle = tokio::spawn(async move {
            manager_clone
                .request_guardrail_approval(
                    "client-1".to_string(),
                    "Test Client".to_string(),
                    "gpt-4".to_string(),
                    "guardrails".to_string(),
                    details,
                    "preview".to_string(),
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let pending = manager.list_pending();
        assert_eq!(pending.len(), 1);

        let info = &pending[0];
        assert!(info.is_guardrail_request);
        assert!(!info.is_model_request);
        assert_eq!(info.client_id, "client-1");
        assert_eq!(info.tool_name, "gpt-4");

        let gd = info.guardrail_details.as_ref().unwrap();
        assert_eq!(gd.verdicts.len(), 1);
        assert_eq!(gd.actions_required.len(), 2);
        assert_eq!(gd.total_duration_ms, 340);
        assert_eq!(gd.scan_direction, "request");
        assert_eq!(gd.flagged_text, "some harmful content");

        // Clean up
        manager.cancel_request(&info.request_id).unwrap();
    }

    // ========================================================================
    // Monitor intercept tests
    // ========================================================================

    #[tokio::test]
    async fn owned_intercept_reports_and_resolves_only_matching_new_approvals() {
        let (broadcast, mut notifications) = tokio::sync::broadcast::channel(16);
        let manager = Arc::new(FirewallManager::new_with_broadcast(10, Arc::new(broadcast)));
        let spawn_approval = |request_client: &str, server: &str| {
            let manager = manager.clone();
            let request_client = request_client.to_string();
            let server = server.to_string();
            tokio::spawn(async move {
                manager
                    .request_approval(
                        request_client,
                        "Test client".into(),
                        "read_example".into(),
                        server,
                        "private input".into(),
                        None,
                        Some(json!({"private": true})),
                    )
                    .await
                    .unwrap()
                    .action
            })
        };
        let before = spawn_approval("target", "upstream");
        let (_, created) = notifications.recv().await.unwrap();
        let old_id = created.params.unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let rule_id = manager
            .start_owned_intercept(
                "operator",
                InterceptRule {
                    categories: vec![InterceptCategory::Mcp],
                    client_ids: vec!["target".into()],
                },
                30,
            )
            .unwrap();
        assert!(manager.intercept_event(&old_id).is_none());
        let other = spawn_approval("other", "upstream");
        let (_, created) = notifications.recv().await.unwrap();
        let other_id = created.params.unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(manager.intercept_event(&other_id).is_none());
        let held = spawn_approval("target", "upstream");
        let (_, created) = notifications.recv().await.unwrap();
        let id = created.params.unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (operator, data) = manager.intercept_event(&id).unwrap();
        assert_eq!(operator, "operator");
        assert_eq!(data["request_id"], id);
        assert!(data.get("arguments").is_none());
        assert!(manager.owned_intercept_pending("other", None).is_empty());
        assert_eq!(manager.owned_intercept_pending("operator", None).len(), 1);
        assert!(manager
            .resolve_owned_intercept("other", &id, FirewallApprovalAction::AllowOnce)
            .is_err());
        assert!(manager
            .resolve_owned_intercept("operator", &old_id, FirewallApprovalAction::AllowOnce)
            .is_err());
        manager
            .resolve_owned_intercept("operator", &id, FirewallApprovalAction::Deny)
            .unwrap();
        assert_eq!(held.await.unwrap(), FirewallApprovalAction::Deny);
        assert!(manager
            .resolve_owned_intercept("operator", &id, FirewallApprovalAction::AllowOnce)
            .is_err());
        manager.stop_owned_intercept("operator", &rule_id).unwrap();
        assert!(!manager.should_intercept("target", InterceptCategory::Mcp));
        before.abort();
        other.abort();
    }

    #[test]
    fn test_should_intercept_no_rule() {
        let manager = FirewallManager::new(300);
        assert!(!manager.should_intercept("client-1", InterceptCategory::Llm));
        assert!(!manager.should_intercept("client-1", InterceptCategory::Mcp));
    }

    #[test]
    fn test_should_intercept_all_categories_all_clients() {
        let manager = FirewallManager::new(300);
        manager.set_intercept_rule(Some(InterceptRule {
            categories: vec![
                InterceptCategory::Llm,
                InterceptCategory::Mcp,
                InterceptCategory::Guardrails,
            ],
            client_ids: vec![],
        }));
        assert!(manager.should_intercept("client-1", InterceptCategory::Llm));
        assert!(manager.should_intercept("client-1", InterceptCategory::Mcp));
        assert!(manager.should_intercept("client-1", InterceptCategory::Guardrails));
        assert!(!manager.should_intercept("client-1", InterceptCategory::Skill));
        assert!(manager.should_intercept("client-2", InterceptCategory::Llm));
    }

    #[test]
    fn test_should_intercept_single_category() {
        let manager = FirewallManager::new(300);
        manager.set_intercept_rule(Some(InterceptRule {
            categories: vec![InterceptCategory::Llm],
            client_ids: vec![],
        }));
        assert!(manager.should_intercept("client-1", InterceptCategory::Llm));
        assert!(!manager.should_intercept("client-1", InterceptCategory::Mcp));
        assert!(!manager.should_intercept("client-1", InterceptCategory::Guardrails));
    }

    #[test]
    fn test_should_intercept_specific_clients() {
        let manager = FirewallManager::new(300);
        manager.set_intercept_rule(Some(InterceptRule {
            categories: vec![InterceptCategory::Llm, InterceptCategory::Mcp],
            client_ids: vec!["client-1".to_string(), "client-3".to_string()],
        }));
        assert!(manager.should_intercept("client-1", InterceptCategory::Llm));
        assert!(manager.should_intercept("client-1", InterceptCategory::Mcp));
        assert!(manager.should_intercept("client-3", InterceptCategory::Llm));
        assert!(!manager.should_intercept("client-2", InterceptCategory::Llm));
        assert!(!manager.should_intercept("client-2", InterceptCategory::Mcp));
    }

    #[test]
    fn test_should_intercept_internal_test_always_skipped() {
        let manager = FirewallManager::new(300);
        manager.set_intercept_rule(Some(InterceptRule {
            categories: vec![
                InterceptCategory::Llm,
                InterceptCategory::Mcp,
                InterceptCategory::Skill,
            ],
            client_ids: vec![],
        }));
        assert!(!manager.should_intercept("internal-test", InterceptCategory::Llm));
        assert!(!manager.should_intercept("internal-test", InterceptCategory::Mcp));
    }

    #[test]
    fn test_should_intercept_empty_categories_matches_nothing() {
        let manager = FirewallManager::new(300);
        manager.set_intercept_rule(Some(InterceptRule {
            categories: vec![],
            client_ids: vec![],
        }));
        assert!(!manager.should_intercept("client-1", InterceptCategory::Llm));
        assert!(!manager.should_intercept("client-1", InterceptCategory::Mcp));
    }

    #[test]
    fn test_set_and_clear_intercept_rule() {
        let manager = FirewallManager::new(300);
        assert!(manager.get_intercept_rule().is_none());

        manager.set_intercept_rule(Some(InterceptRule {
            categories: vec![InterceptCategory::Llm, InterceptCategory::SecretScan],
            client_ids: vec!["c1".to_string()],
        }));
        let rule = manager.get_intercept_rule().unwrap();
        assert!(rule.categories.contains(&InterceptCategory::Llm));
        assert!(rule.categories.contains(&InterceptCategory::SecretScan));
        assert_eq!(rule.client_ids, vec!["c1"]);

        manager.set_intercept_rule(None);
        assert!(manager.get_intercept_rule().is_none());
        assert!(!manager.should_intercept("c1", InterceptCategory::Llm));
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    async fn next_event(
        rx: &mut tokio::sync::broadcast::Receiver<(String, JsonRpcNotification)>,
        method: &str,
    ) -> String {
        let (channel, notification) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(channel, "_firewall");
        assert_eq!(notification.method, method);
        notification.params.unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn ask_secret(manager: &FirewallManager) -> AppResult<FirewallApprovalResponse> {
        manager
            .request_secret_scan_approval(
                "client".into(),
                "Client".into(),
                "model".into(),
                SecretScanApprovalDetails {
                    findings: vec![],
                    scan_duration_ms: 0,
                    request_json: None,
                    llm_source: None,
                },
                "masked preview".into(),
            )
            .await
    }

    #[tokio::test]
    async fn sequential_redactions_resolve_only_the_answered_window() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(16);
        let manager = Arc::new(FirewallManager::new_with_broadcast(120, Arc::new(tx)));
        let worker = manager.clone();
        let task = tokio::spawn(async move {
            for _ in 0..3 {
                assert_eq!(
                    ask_secret(&worker).await.unwrap().action,
                    FirewallApprovalAction::RedactOnce
                );
            }
        });
        let mut previous_id = None;
        for _ in 0..3 {
            let id = next_event(&mut rx, "firewall/approvalRequired").await;
            assert_ne!(previous_id.as_ref(), Some(&id));
            let pending = manager.list_pending();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].request_id, id);
            assert!(pending[0].is_secret_scan_request);
            assert!(!pending[0].is_notify_only);
            manager
                .submit_response(&id, FirewallApprovalAction::RedactOnce, None)
                .unwrap();
            assert_eq!(next_event(&mut rx, "firewall/approvalResolved").await, id);
            previous_id = Some(id);
        }
        task.await.unwrap();
        assert_eq!(manager.pending_count(), 0);
    }

    #[tokio::test]
    async fn cancelled_secret_scan_retires_its_popup() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(16);
        let manager = Arc::new(FirewallManager::new_with_broadcast(120, Arc::new(tx)));
        let worker = manager.clone();
        let task = tokio::spawn(async move {
            assert_eq!(
                ask_secret(&worker).await.unwrap().action,
                FirewallApprovalAction::RedactOnce
            );
            ask_secret(&worker).await
        });
        let first = next_event(&mut rx, "firewall/approvalRequired").await;
        manager
            .submit_response(&first, FirewallApprovalAction::RedactOnce, None)
            .unwrap();
        assert_eq!(
            next_event(&mut rx, "firewall/approvalResolved").await,
            first
        );
        let id = next_event(&mut rx, "firewall/approvalRequired").await;
        assert_ne!(id, first);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(next_event(&mut rx, "firewall/approvalResolved").await, id);
        assert_eq!(manager.pending_count(), 0);
        assert!(manager
            .submit_response(&id, FirewallApprovalAction::RedactOnce, None)
            .is_err());
    }

    #[tokio::test]
    async fn expired_secret_scan_retires_its_popup_and_continues_with_redaction() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(16);
        let manager = Arc::new(FirewallManager::new_with_broadcast(0, Arc::new(tx)));
        let worker = manager.clone();
        let task = tokio::spawn(async move { ask_secret(&worker).await });
        let id = next_event(&mut rx, "firewall/approvalRequired").await;
        assert_eq!(
            task.await.unwrap().unwrap().action,
            FirewallApprovalAction::ContinueWithRedaction
        );
        assert_eq!(next_event(&mut rx, "firewall/approvalResolved").await, id);
        assert_eq!(manager.pending_count(), 0);
    }

    #[tokio::test]
    async fn dropping_an_approval_future_removes_the_session_without_granting_access() {
        let manager = Arc::new(FirewallManager::new(120));
        let worker = manager.clone();
        let task = tokio::spawn(async move {
            worker
                .request_model_approval(
                    "client".into(),
                    "Client".into(),
                    "model".into(),
                    "provider".into(),
                    Some(120),
                    None,
                    false,
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while manager.pending_count() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let id = manager.list_pending()[0].request_id.clone();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(manager.pending_count(), 0);
        assert!(manager
            .submit_response(&id, FirewallApprovalAction::AllowOnce, None)
            .is_err());
    }
}

#[cfg(test)]
mod secret_scan_availability_tests {
    use super::*;
    #[tokio::test]
    async fn secret_scan_dismissal_and_timeout_are_not_human_denials() {
        for dismiss in [true, false] {
            let manager = std::sync::Arc::new(FirewallManager::new(1));
            let task_manager = manager.clone();
            let task = tokio::spawn(async move {
                task_manager
                    .request_secret_scan_approval(
                        "client".into(),
                        "Client".into(),
                        "model".into(),
                        SecretScanApprovalDetails {
                            findings: vec![],
                            scan_duration_ms: 0,
                            request_json: None,
                            llm_source: None,
                        },
                        String::new(),
                    )
                    .await
                    .unwrap()
            });
            let pending = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(p) = manager.list_pending().into_iter().next() {
                        break p;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            if dismiss {
                manager.cancel_request(&pending.request_id).unwrap();
            }
            let result = tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.action, FirewallApprovalAction::ContinueWithRedaction);
            assert!(manager.list_pending().is_empty());
        }
    }

    #[test]
    fn a_ui_clears_only_the_intercept_rule_it_set() {
        let manager = FirewallManager::new(300);
        let rule = InterceptRule {
            categories: vec![InterceptCategory::Llm],
            client_ids: vec!["c1".to_string()],
        };
        let first = manager.set_intercept_rule(Some(rule.clone())).unwrap();
        let second = manager.set_intercept_rule(Some(rule.clone())).unwrap();
        manager.clear_intercept_rule(&first);
        let active = manager.active_intercept().unwrap();
        assert_eq!(active.id, second);
        assert_eq!(active.expires_in_ms, None);
        manager.clear_intercept_rule(&second);
        assert!(manager.active_intercept().is_none());

        let owned = manager.start_owned_intercept("operator", rule, 60).unwrap();
        manager.clear_intercept_rule(&second);
        let active = manager.active_intercept().unwrap();
        assert_eq!(active.id, owned);
        assert!(active
            .expires_in_ms
            .is_some_and(|ms| (1..=60_000).contains(&ms)));
    }
}
