use chrono::{DateTime, Utc};
use lr_types::LlmApi;
use serde::{Deserialize, Serialize};

/// Local conversation identity, separate from the per-request session ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorConversation {
    pub id: String,
    /// Excerpt of the first captured user message, not a provider-supplied title.
    pub title: String,
    pub source: ConversationSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSource {
    Explicit,
    MessageHistory,
    ResponseChain,
}

/// A monitor event captured from the request pipeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorEvent {
    #[serde(default, skip_serializing_if = "is_false")]
    pub payload_redacted: bool,
    /// Large payloads were shortened to keep the event listed within the
    /// store's memory budget; metadata and list previews are intact.
    #[serde(default, skip_serializing_if = "is_false")]
    pub payload_trimmed: bool,
    /// Unique event ID (e.g., "mon-<uuid>")
    pub id: String,

    /// Monotonic sequence number for stable ordering
    pub sequence: u64,

    /// When the event was created
    pub timestamp: DateTime<Utc>,

    /// Event type discriminator
    pub event_type: MonitorEventType,

    /// Client ID that triggered the event (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,

    /// Human-readable client name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,

    /// Session ID grouping all events from one API request
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<MonitorConversation>,

    /// Type-specific event data
    pub data: MonitorEventData,

    /// Current status (pending for in-flight, complete, or error)
    pub status: EventStatus,

    /// Duration in milliseconds (filled on completion)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Lightweight summary for list views (avoids sending full data).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorEventSummary {
    /// Secret Scan lifecycle action; the event category remains Secret Scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_action: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub payload_redacted: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub payload_trimmed: bool,
    pub id: String,
    pub sequence: u64,
    pub timestamp: DateTime<Utc>,
    pub event_type: MonitorEventType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    pub status: EventStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// One-line summary for display in the list
    pub summary: String,
    /// Bounded single-line input content, without model or usage metadata.
    #[serde(default)]
    pub question: String,
    /// Bounded single-line output content (or response error).
    #[serde(default)]
    pub answer: String,
    /// Session ID grouping all events from one API request
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<MonitorConversation>,
    /// For LLM calls: whether it was seen on the native API or via the proxy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<LlmCallSource>,
    /// For LLM calls: the hop number when this is a duplicate pass of a
    /// request an earlier LocalRouter hop already handled (not counted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_hop: Option<u32>,
    /// For LLM calls: cross-hop trace id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// For LLM calls: the API the client called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_api: Option<LlmApi>,
    /// For LLM calls: the API LocalRouter used upstream, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_api: Option<LlmApi>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    Pending,
    Complete,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorEventType {
    // LLM (combined: request + transform + response/error)
    LlmCall,

    // MCP (combined: request + response)
    McpToolCall,
    McpResourceRead,
    McpPromptGet,
    McpElicitation,
    McpSampling,
    /// One pushed event relayed to one client (Push Relay)
    McpPushEvent,

    // Security (combined: request + response)
    GuardrailScan,
    GuardrailResponseScan,
    SecretScan,

    // Routing (combined: request + response)
    RouteLlmClassify,

    // Standalone events
    RoutingDecision,
    AuthError,
    AccessDenied,
    RateLimitEvent,
    ValidationError,
    McpServerEvent,
    // snake_case would spell this `o_auth_event`; the UI and filters use
    // `oauth_event`, and the old spelling is still accepted.
    #[serde(rename = "oauth_event", alias = "o_auth_event")]
    OAuthEvent,
    InternalError,
    ModerationEvent,
    ConnectionError,
    PromptCompression,
    JsonRepair,
    MemoryCompaction,
    FirewallDecision,
    SseConnection,
    ProxyPassthrough,
}

impl MonitorEventType {
    /// Human-readable label for display.
    pub fn label(&self) -> &'static str {
        match self {
            Self::LlmCall => "LLM Call",
            Self::McpToolCall => "MCP Tool Call",
            Self::McpResourceRead => "MCP Resource Read",
            Self::McpPromptGet => "MCP Prompt Get",
            Self::McpElicitation => "MCP Elicitation",
            Self::McpSampling => "MCP Sampling",
            Self::McpPushEvent => "MCP Push Event",
            Self::GuardrailScan => "Guardrail Scan",
            Self::GuardrailResponseScan => "Guardrail Response Scan",
            Self::SecretScan => "Secret Scan",
            Self::RouteLlmClassify => "RouteLLM Classify",
            Self::RoutingDecision => "Routing Decision",
            Self::AuthError => "Auth Error",
            Self::AccessDenied => "Access Denied",
            Self::RateLimitEvent => "Rate Limit",
            Self::ValidationError => "Validation Error",
            Self::McpServerEvent => "MCP Server Event",
            Self::OAuthEvent => "OAuth Event",
            Self::InternalError => "Internal Error",
            Self::ModerationEvent => "Moderation Event",
            Self::ConnectionError => "Connection Error",
            Self::PromptCompression => "Prompt Compression",
            Self::JsonRepair => "JSON Repair",
            Self::MemoryCompaction => "Memory Compaction",
            Self::FirewallDecision => "Firewall Decision",
            Self::SseConnection => "SSE Connection",
            Self::ProxyPassthrough => "Proxy Passthrough",
        }
    }

    /// Category for grouping/coloring in UI.
    pub fn category(&self) -> &'static str {
        match self {
            Self::LlmCall => "llm",
            Self::McpToolCall
            | Self::McpResourceRead
            | Self::McpPromptGet
            | Self::McpElicitation
            | Self::McpSampling
            | Self::McpPushEvent => "mcp",
            Self::GuardrailScan | Self::GuardrailResponseScan | Self::SecretScan => "security",
            Self::RouteLlmClassify | Self::RoutingDecision => "routing",
            Self::AuthError | Self::AccessDenied | Self::OAuthEvent => "auth",
            Self::RateLimitEvent => "rate_limit",
            Self::ValidationError => "validation",
            Self::McpServerEvent => "mcp_server",
            Self::InternalError => "internal",
            Self::ModerationEvent => "moderation",
            Self::ConnectionError | Self::SseConnection => "connection",
            Self::PromptCompression | Self::JsonRepair => "optimization",
            Self::MemoryCompaction => "memory",
            Self::FirewallDecision => "firewall",
            Self::ProxyPassthrough => "proxy",
        }
    }
}

/// Where an LLM call was observed: the native API server, or the HTTPS
/// inspection proxy (passive MITM).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LlmCallSource {
    /// Observed on LocalRouter's own `/v1` API endpoints.
    #[default]
    Api,
    /// Observed by decrypting proxied traffic (inspect-only).
    Proxy,
    /// Observed by the reverse proxy, which wraps a local provider's port.
    ReverseProxy,
}

/// The wire protocol an observed LLM call used.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LlmProtocol {
    /// OpenAI-compatible (the native server path).
    #[default]
    Openai,
    /// Anthropic Messages API (e.g. proxied Claude Code traffic).
    Anthropic,
    /// System One decisions (`POST /v1/systemone`, TypeSafe wire format).
    SystemOne,
}

/// Type-specific event payload. Uses serde tag for frontend dispatch.
///
/// Combined events (request+response merged) use `Option<T>` for response fields
/// that are filled via `update()` when the operation completes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum MonitorEventData {
    // ---- LLM (combined: request + transform + response/error) ----
    LlmCall {
        // Request fields (populated at creation)
        endpoint: String,
        model: String,
        stream: bool,
        message_count: usize,
        has_tools: bool,
        tool_count: usize,
        /// Full request body (may be truncated for very large requests)
        request_body: serde_json::Value,

        /// Whether this call was seen on the native API or via the proxy.
        #[serde(default)]
        source: LlmCallSource,
        /// The wire protocol of the observed call.
        #[serde(default)]
        protocol: LlmProtocol,
        /// The API the client called (from the request path).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_api: Option<LlmApi>,
        /// The API LocalRouter used upstream. Differs from `client_api` when
        /// the request was translated; `None` until a provider answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upstream_api: Option<LlmApi>,
        /// The model the client asked for; `model` becomes the model that
        /// answered once the call completes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_model: Option<String>,

        // Transformation fields (filled via update when transformations applied)
        #[serde(skip_serializing_if = "Option::is_none")]
        transformed_body: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        transformations_applied: Option<Vec<String>>,

        // Response fields (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        status_code: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        total_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_tokens: Option<u64>,
        /// Prompt tokens served from the provider's cache.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cached_input_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        finish_reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_preview: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        streamed: Option<bool>,
        /// Full response body JSON (may be truncated for very large responses)
        #[serde(skip_serializing_if = "Option::is_none")]
        response_body: Option<serde_json::Value>,

        /// Raw (unparsed) request bytes as text, capped. Populated for proxied
        /// calls so the exact wire payload is inspectable. May be truncated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_request: Option<String>,
        /// Raw (unparsed) response bytes as text, capped. For streamed responses
        /// this is the raw SSE event stream (captures thinking/tool_use deltas).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_response: Option<String>,

        // Error field (filled only on error)
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,

        // Routing info (filled when auto-routing was used)
        #[serde(skip_serializing_if = "Option::is_none")]
        routing_info: Option<AutoRoutingInfo>,

        /// Cross-hop trace id shared by every LocalRouter hop of one request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
        /// Set (to the hop number, ≥ 2) when an earlier LocalRouter hop already
        /// handled this request: it was passed through and not counted in stats.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duplicate_hop: Option<u32>,
    },

    // ---- MCP (combined: request + response) ----
    McpToolCall {
        // Request
        tool_name: String,
        server_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,
        arguments: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        firewall_action: Option<String>,

        // Response (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        success: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        response_preview: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    McpResourceRead {
        // Request
        uri: String,
        server_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,

        // Response (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        success: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_preview: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    McpPromptGet {
        // Request
        prompt_name: String,
        server_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,
        arguments: serde_json::Value,

        // Response (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        success: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_preview: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    McpElicitation {
        // Request
        server_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,
        message: String,
        schema: serde_json::Value,

        // Response (filled on completion)
        /// "submitted", "cancelled", "timeout"
        #[serde(skip_serializing_if = "Option::is_none")]
        action: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
    },
    /// One occurrence relayed (or held, or dropped) for one client.
    McpPushEvent {
        server_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,
        /// Server-qualified event name (`server__event`)
        event_name: String,
        /// Namespaced event id, the same in every delivery mode
        event_id: String,
        /// `push`, `poll` or `channel`
        ingress_mode: String,
        /// Delivery modes active for this client when it was delivered
        /// (`stream`, `poll`, `channel`, `webhook`, `tools`)
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        egress_modes: Vec<String>,
        /// `pending` (held for Ask), `allowed`, `asked_allowed`,
        /// `asked_edited`, `denied`, `blocked`, `hold_cap`, `too_large`
        decision: String,
        /// Data as received from the upstream
        #[serde(skip_serializing_if = "Option::is_none")]
        original_payload: Option<serde_json::Value>,
        /// Data as delivered (differs from the original when edited)
        #[serde(skip_serializing_if = "Option::is_none")]
        delivered_payload: Option<serde_json::Value>,
        /// Time held for approval
        #[serde(skip_serializing_if = "Option::is_none")]
        held_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    McpSampling {
        // Request
        server_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,
        message_count: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        model_hint: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_tokens: Option<u64>,

        // Response (filled on completion)
        /// "approved", "rejected"
        #[serde(skip_serializing_if = "Option::is_none")]
        action: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model_used: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_preview: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
    },

    // ---- Security (combined: request + response) ----
    GuardrailScan {
        /// "request" — input safety scan
        direction: String,
        text_preview: String,
        models_used: Vec<String>,

        // Response (filled on completion)
        /// "pass" or "flagged"
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        flagged_categories: Option<Vec<FlaggedCategory>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        action_taken: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
    },
    /// Guardrail check on the LLM response (output safety check).
    GuardrailResponseScan {
        /// "response" — output safety scan
        direction: String,
        text_preview: String,
        models_used: Vec<String>,

        // Response (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        flagged_categories: Option<Vec<FlaggedCategory>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        action_taken: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
    },
    SecretScan {
        // Request
        text_preview: String,
        rules_count: usize,

        // Response (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        findings_count: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        findings: Option<serde_json::Value>,
        /// "notify", "ask", "block", "redact", or "restore"
        #[serde(skip_serializing_if = "Option::is_none")]
        action_taken: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
        /// Underlying diagnostic cause, without original credential values.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },

    // ---- Routing (combined: request + response) ----
    RouteLlmClassify {
        // Request
        original_model: String,
        threshold: f64,

        // Response (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        win_rate: Option<f64>,
        /// "strong" or "weak"
        #[serde(skip_serializing_if = "Option::is_none")]
        selected_tier: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        routed_model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
    },

    // ---- Standalone events (unchanged structure) ----
    RoutingDecision {
        /// "auto_router", "model_firewall", "routellm", "direct"
        routing_type: String,
        original_model: String,
        final_model: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        candidate_models: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        firewall_action: Option<String>,
    },

    // ---- Auth & Access Control ----
    AuthError {
        /// "missing_header", "invalid_format", "invalid_key", "verification_error"
        error_type: String,
        endpoint: String,
        message: String,
        status_code: u16,
    },
    AccessDenied {
        /// "client_not_found", "client_disabled", "mcp_only_client_llm", "llm_only_client_mcp",
        /// "mcp_via_llm_direct_mcp", "model_not_allowed", "model_not_found", "strategy_not_found"
        reason: String,
        endpoint: String,
        message: String,
        status_code: u16,
    },

    // ---- Rate Limiting ----
    RateLimitEvent {
        /// "rate_limit_exceeded", "oauth_token_rate_limit", "free_tier_exhausted", "free_tier_fallback"
        reason: String,
        endpoint: String,
        message: String,
        status_code: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_after_secs: Option<u64>,
    },

    // ---- Validation ----
    ValidationError {
        endpoint: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        field: Option<String>,
        message: String,
        status_code: u16,
    },

    // ---- MCP Server Health ----
    McpServerEvent {
        server_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,
        /// "connection_failed", "disconnected", "health_check_failed",
        /// "health_changed", "stop_failed", "path_resolution_failed", "gateway_error"
        action: String,
        message: String,
    },

    // ---- OAuth ----
    #[serde(rename = "oauth_event", alias = "o_auth_event")]
    OAuthEvent {
        /// "secret_retrieval_failed", "browser_token_failed", "credential_validation_failed",
        /// "token_generation_failed", "rate_limited"
        action: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        client_id_hint: Option<String>,
        message: String,
        status_code: u16,
    },

    // ---- Internal ----
    InternalError {
        /// "storage", "serialization", "crypto", "config", "io"
        error_type: String,
        message: String,
        status_code: u16,
    },

    // ---- Moderation ----
    ModerationEvent {
        /// "endpoint_disabled", "no_models_configured", "no_models_loaded"
        reason: String,
        message: String,
        status_code: u16,
    },

    // ---- Connection / Transport ----
    ConnectionError {
        /// "websocket", "stdio_bridge", "sse"
        transport: String,
        /// "upgrade_failed", "config_not_found", "client_not_found", "no_mcp_servers",
        /// "server_unavailable"
        action: String,
        message: String,
    },

    // ---- Other ----
    PromptCompression {
        original_tokens: u64,
        compressed_tokens: u64,
        reduction_percent: f64,
        duration_ms: u64,
        method: String,
    },
    /// A JSON response LocalRouter repaired before returning it.
    JsonRepair {
        model: String,
        /// Whether the repair ran on a streamed response
        streamed: bool,
        /// One human-readable line per repair applied
        repairs: Vec<String>,
        /// Response content before repair (non-streamed responses only)
        #[serde(skip_serializing_if = "Option::is_none")]
        original: Option<String>,
        /// Response content after repair (non-streamed responses only)
        #[serde(skip_serializing_if = "Option::is_none")]
        repaired: Option<String>,
    },
    MemoryCompaction {
        // Request fields (populated at creation)
        /// Short session ID (first 8 chars of UUID)
        session_id: String,
        model: String,
        transcript_bytes: u64,
        /// Relative path to archived transcript (e.g., "{client_id}/archive/{uuid}.md")
        #[serde(skip_serializing_if = "Option::is_none")]
        transcript_path: Option<String>,
        /// Full request body JSON (model, messages, params)
        #[serde(skip_serializing_if = "Option::is_none")]
        request_body: Option<serde_json::Value>,

        // Response fields (filled on completion)
        #[serde(skip_serializing_if = "Option::is_none")]
        summary_bytes: Option<u64>,
        /// Relative path to summary file
        #[serde(skip_serializing_if = "Option::is_none")]
        summary_path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        compression_ratio: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        finish_reason: Option<String>,
        /// Full response body JSON
        #[serde(skip_serializing_if = "Option::is_none")]
        response_body: Option<serde_json::Value>,
        /// First N chars of summary text
        #[serde(skip_serializing_if = "Option::is_none")]
        content_preview: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    FirewallDecision {
        /// "tool", "model", "auto_router"
        firewall_type: String,
        item_name: String,
        /// "allow_once", "allow_session", "deny", etc.
        action: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration: Option<String>,
    },
    SseConnection {
        session_id: String,
        /// "opened" or "closed"
        action: String,
    },

    /// Non-LLM traffic that passed through the HTTPS inspection proxy untouched.
    ///
    /// `HTTPS_PROXY` is process-wide, so pointing a tool at LocalRouter also
    /// routes that tool's *other* egress (git, package managers, telemetry,
    /// update checks) through the proxy. LocalRouter forwards it verbatim and
    /// records only where it went — never any request or response content.
    ProxyPassthrough {
        /// How it was forwarded: `tunnel` (blind CONNECT, TLS never
        /// terminated), `http` (plain-HTTP proxy request), `inspected`
        /// (decrypted request on an LLM host but not an LLM API path), or
        /// `websocket` (relayed upgraded connection).
        mode: PassthroughMode,
        /// Destination host (e.g. `github.com`).
        host: String,
        /// Destination port.
        port: u16,
        /// Request method, only when the request line was visible in cleartext.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<String>,
        /// Request path with the query string stripped, only when visible.
        /// Never carries a body, headers, or query parameters.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Upstream status code, when the response head was visible.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_code: Option<u16>,
        /// Bytes forwarded client → upstream (volume only, never content).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_sent: Option<u64>,
        /// Bytes forwarded upstream → client (volume only, never content).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_received: Option<u64>,
        /// Why this event exists, shown to the user.
        note: String,
        /// Transport failure, if the passthrough could not be completed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// How a non-LLM exchange was forwarded through the inspection proxy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PassthroughMode {
    /// Blind `CONNECT` tunnel — TLS was never terminated, so only the
    /// destination `host:port` is knowable.
    #[default]
    Tunnel,
    /// A plain-HTTP (absolute-form) proxy request, forwarded to the origin.
    Http,
    /// A decrypted request on an inspected LLM host whose path is not a
    /// recognized LLM API path (auth preflight, model list, telemetry).
    Inspected,
    /// An upgraded websocket connection relayed without inspection.
    Websocket,
}

impl PassthroughMode {
    /// Short label for display.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Tunnel => "tunneled",
            Self::Http => "forwarded",
            Self::Inspected => "not an LLM call",
            Self::Websocket => "relayed",
        }
    }
}

/// A flagged safety category from guardrails.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlaggedCategory {
    pub category: String,
    pub confidence: f64,
    pub action: String,
}

/// A single routing attempt during auto-routing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_checks: Vec<String>,
    /// Provider name (e.g., "openai")
    pub provider: String,
    /// Model name (e.g., "gpt-4o")
    pub model: String,
    /// Outcome of this attempt: "success", "rate_limited", "backoff", "unreachable",
    /// "context_length", "policy_violation", "not_free", "cost_backoff",
    /// "provider_not_found", "error", "skipped"
    pub outcome: String,
    /// Error message if the attempt failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Duration of this attempt in milliseconds (only for attempts that made a provider call)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Auto-routing metadata for LLM call monitor events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoRoutingInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_costs: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_dispatches: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_call_costs: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_cost_estimated: Option<bool>,
    /// User-defined policy decision. Older events do not contain this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_routing: Option<serde_json::Value>,
    /// Whether RouteLLM classification was used
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routellm_tier: Option<String>,
    /// RouteLLM win rate (0.0-1.0)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routellm_win_rate: Option<f64>,
    /// All candidate models in priority order
    pub candidate_models: Vec<String>,
    /// Individual routing attempts (in order)
    pub attempts: Vec<RoutingAttempt>,
    /// Total number of attempts made
    pub total_attempts: usize,
    /// Index of the successful attempt (0-based), None if all failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successful_attempt: Option<usize>,
}

/// Filter criteria for listing monitor events.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MonitorEventFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_types: Option<Vec<MonitorEventType>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<EventStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Response for paginated event list queries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorEventListResponse {
    pub events: Vec<MonitorEventSummary>,
    pub total: usize,
}

/// Statistics about the monitor store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorStats {
    pub total_events: usize,
    pub max_capacity: usize,
    /// Approximate heap bytes currently held by the stored events.
    pub total_bytes: usize,
    /// Memory budget: events are evicted oldest-first once `total_bytes`
    /// exceeds this, independently of `max_capacity`.
    pub max_bytes: usize,
    pub events_by_type: std::collections::HashMap<MonitorEventType, usize>,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[cfg(test)]
mod wire_name_tests {
    use super::*;

    /// The `MonitorEventType` names the frontend sends (its TypeScript union).
    fn frontend_event_types() -> Vec<String> {
        let ts = include_str!("../../../src/types/tauri-commands.ts");
        let start = ts
            .find("export type MonitorEventType =")
            .expect("MonitorEventType union in tauri-commands.ts");
        let union = &ts[start..];
        let union = &union[..union.find("\n\n").unwrap_or(union.len())];
        union
            .split('\'')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    /// Every event type the frontend can filter on deserializes and keeps
    /// its name, so a filter is never rejected for naming a type.
    #[test]
    fn frontend_event_type_names_round_trip() {
        let names = frontend_event_types();
        assert!(names.len() > 20, "parsed {names:?}");
        for name in names {
            let parsed: MonitorEventType = serde_json::from_value(serde_json::json!(name))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                serde_json::to_value(parsed).unwrap(),
                serde_json::json!(name)
            );
        }
    }

    #[test]
    fn oauth_event_accepts_the_old_spelling() {
        let parsed: MonitorEventType =
            serde_json::from_value(serde_json::json!("o_auth_event")).unwrap();
        assert_eq!(parsed, MonitorEventType::OAuthEvent);

        let data = MonitorEventData::OAuthEvent {
            action: "rate_limited".into(),
            client_id_hint: None,
            message: "slow down".into(),
            status_code: 429,
        };
        assert_eq!(serde_json::to_value(&data).unwrap()["type"], "oauth_event");
    }
}
