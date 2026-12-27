//! `POST /v1/responses` (and `/responses`) — the OpenAI Responses API
//! surface, backed by any of our chat-completions providers.
//!
//! ## Scope (v1)
//!
//! This handler implements the minimum viable Responses API needed to
//! unblock clients written against `/responses` (e.g. Codex/ChatGPT
//! apps pointed at LocalRouter instead of `chatgpt.com`). It:
//!
//! - Routes through the existing `state.router`, so strategy routing,
//!   provider overrides (e.g. OpenAI OAuth → `/responses` passthrough
//!   from phase 1), rate limits, and free-tier handling all apply.
//! - Honors `previous_response_id` + `store: true` by persisting the
//!   accumulated message history to `lr-responses-sessions`
//!   (SQLite at `<data_dir>/responses-sessions/sessions.db`).
//! - Emits streaming Responses-API SSE events
//!   (`response.created` → `response.output_text.delta` →
//!   `response.function_call_arguments.delta` →
//!   `response.output_item.done` → `response.completed`) via
//!   `lr_providers::openai_responses::ResponsesEmitter`.
//!
//! The handler reuses the existing chat-completions pipeline helpers
//! (now `pub(crate)` in `chat.rs`) so validation, rate limits,
//! guardrails, secret scanning, and compression all apply verbatim —
//! we translate `CreateResponseRequest` → `ChatCompletionRequest`
//! early, feed the shared helpers, then convert to the provider
//! shape via `convert_to_provider_request`.
//!
//! ## Approvals and MCP-via-LLM
//!
//! Every firewall approval the chat route raises is raised here by the
//! same code: the auto-router popup, the per-model permission popup,
//! Secret Scan and guardrail approvals run inside `run_turn_pipeline`;
//! the model popup for MCP-via-LLM clients (which shows the request
//! with the gateway's tools injected) is
//! `pipeline::check_mcp_via_llm_model_firewall`; the free-tier
//! paid-fallback approval is `chat::check_free_tier_fallback`; MCP tool
//! approvals are raised by the gateway while the orchestrator runs.
//!
//! MCP-via-LLM clients are handed to the same orchestrator
//! (`lr-mcp-via-llm`) as on the chat route. Tool calls the gateway
//! executes itself never reach the client: they are absent from the
//! streamed events, from the response object's `output`, and from the
//! history stored for `previous_response_id`. Calls to the client's own
//! tools are emitted as `function_call` items, and the client answers
//! them with `function_call_output` items on the next turn. The
//! orchestrator session — which holds the hidden tool calls and results
//! — is keyed by response id, so a turn naming `previous_response_id`
//! resumes it without relying on message-hash matching.
//!
//! An assistant message the model writes before gateway-executed tool
//! calls is an output item of its own, as OpenAI's own hosted tools
//! produce: the response's `output` holds one `message` item per
//! assistant message, in order, streaming and not.
//!
//! `instructions` apply to the request that carries them: they are not
//! stored with the response, so a turn naming `previous_response_id`
//! runs with its own `instructions` (or none).
//!
//! `input` items:
//! - `message`, `function_call`, `function_call_output` become chat
//!   messages.
//! - `custom_tool_call` / `custom_tool_call_output` become a tool call
//!   (its `input` as the arguments) and its tool message; a provider whose
//!   upstream speaks the Responses API gets them back as custom tool items
//!   when the request declares the tool as `type: "custom"`.
//! - `reasoning` items are carried with the request
//!   (`INPUT_REASONING_EXTENSION`, anchored to the call or message that
//!   followed them) and replayed only to providers whose upstream API is
//!   the Responses API; chat-completions providers have no place for them.
//!   A reasoning item followed by no assistant output is dropped.
//! - Any other item type is rejected with 400.
//!
//! A stored response keeps, beside its client-visible history, what a
//! continuation needs to replay (`ReplayState`, bounded): the reasoning
//! items of the chain (from requests' `input` and from a native Responses
//! upstream's output), and for MCP-via-LLM turns the orchestrator's history
//! with the gateway-executed tool calls. A continuation whose orchestrator
//! session has expired (or the app restarted) resumes from that history.
//! It is stored as the handler sees it, with secrets as vault
//! placeholders, like the visible history.
//!
//! Known gap: output from a native Responses backend is passed through
//! verbatim but not interpreted (only its reasoning items are kept).

use super::gateway_json::GatewayJson;
use std::convert::Infallible;
use std::time::Instant;

use axum::{
    extract::{Extension, State},
    response::{sse::KeepAlive, IntoResponse, Json as JsonResponse, Response, Sse},
};
use chrono::Utc;
use futures::StreamExt;
use lr_providers::openai_responses::{
    completion_to_response_object, ResponsesEmitter, ResponsesSseFrame,
};
use lr_providers::{ChatMessage, Tool};

use super::finalize::{
    finalize_metrics_and_monitor, update_response_body_and_record_generation, FinalizeInputs,
};
use super::stream_usage::{AbandonedStream, FinalizeOnDrop, StreamTracker};
use lr_responses_sessions::{
    deserialize_history, serialize_history, ReplayState, ResponsesSession, ResponsesSessionStore,
    RetentionConfig,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::middleware::client_auth::ClientAuthContext;
use crate::middleware::error::{ApiErrorResponse, ApiResult};
use crate::state::{AppState, AuthContext};
use crate::types::{
    ChatCompletionRequest, ChatMessage as ServerChatMessage, ContentPart as ServerContentPart,
    FunctionCall as ServerFunctionCall, FunctionDefinition as ServerFunctionDefinition,
    FunctionName as ServerFunctionName, ImageUrl as ServerImageUrl,
    MessageContent as ServerMessageContent, ResponseFormat as ServerResponseFormat,
    Tool as ServerTool, ToolCall as ServerToolCall, ToolChoice as ServerToolChoice,
};

// ============================================================================
// Request / Response wire types
// ============================================================================

/// Client-facing POST /v1/responses body. Only the fields our
/// chat-completions-backed implementation currently honors. Extra
/// fields on the wire are preserved via `#[serde(deny_unknown_fields)]
/// = false` (serde default) so adding support later is non-breaking.
#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub struct CreateResponseRequest {
    /// Namespaced LocalRouter features, including localrouter.gateway restrictions.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub extensions: Option<std::collections::HashMap<String, Value>>,
    #[schema(example = "localrouter/auto")]
    pub model: String,
    /// Either a single string (shorthand for one user message) or an
    /// array of typed `ResponseItem`s.
    pub input: ResponseInput,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub previous_response_id: Option<String>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub store: Option<bool>,
    #[serde(default)]
    #[schema(value_type = Option<Vec<crate::upstream_tools::PublicResponseTool>>)]
    pub tools: Option<Vec<Value>>,
    #[serde(default)]
    #[schema(minimum = 1, maximum = 30)]
    pub max_tool_calls: Option<u32>,
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub tool_choice: Option<Value>,
    #[serde(default)]
    pub parallel_tool_calls: Option<bool>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub top_p: Option<f32>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub reasoning: Option<ReasoningRequest>,
    /// The form of the text output. Its `format` is `text`, `json_object`, or
    /// a `json_schema` with `name`, `schema` and `strict`.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub text: Option<Value>,
    /// `text.format` in the form of Chat Completions
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub response_format: Option<Value>,
    /// String tags. LocalRouter reads the reserved key `localrouter.mode`
    /// (at most 64 characters) when `model` is the auto router: an exact
    /// match against the strategy's routing-policy mode rules picks that
    /// rule's route (for example `"plan"`), ahead of any decision model. The
    /// key is removed before the request is forwarded; other string values
    /// go to providers that accept metadata (OpenAI only with `store: true`).
    #[serde(default)]
    #[schema(value_type = Option<std::collections::HashMap<String, String>>, example = json!({"localrouter.mode": "plan"}))]
    pub metadata: Option<Value>,
}

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum ResponseInput {
    Text(String),
    Items(Vec<Value>),
}

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub struct ReasoningRequest {
    #[serde(default)]
    pub effort: Option<String>,
}

// ============================================================================
// Handler entry point
// ============================================================================

/// OpenAI Responses API, served through the same pipeline as chat
/// completions (including `localrouter/auto` routing policies).
#[utoipa::path(
    post,
    path = "/v1/responses",
    tag = "chat",
    request_body = CreateResponseRequest,
    responses(
        (status = 200, description = "Response object (non-streaming)", content_type = "application/json"),
        (status = 200, description = "Response events (streaming)", content_type = "text/event-stream"),
        (status = 400, description = "Bad request", body = crate::types::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::types::ErrorResponse),
        (status = 429, description = "Rate limit exceeded", body = crate::types::ErrorResponse,
            headers(("Retry-After" = u64, description = "Seconds until the request can be retried, when known"))),
        (status = 500, description = "Internal server error", body = crate::types::ErrorResponse),
        (status = 504, description = "Configured routing deadline exceeded", body = crate::types::ErrorResponse)
    ),
    security(
        ("bearer_auth" = [])
    )
)]
pub async fn create_response(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client_auth: Option<Extension<ClientAuthContext>>,
    GatewayJson(mut req): GatewayJson<CreateResponseRequest>,
) -> ApiResult<Response> {
    // Correlate logs/monitor events across the turn.
    let session_id = super::monitor_helpers::new_request_session();
    let response_id = format!("resp_{}", Uuid::new_v4().simple());
    let started_at = Instant::now();
    let created_at_dt = Utc::now();
    let created_at = created_at_dt.timestamp();

    let no_retention = state
        .config_manager
        .client_privacy(&auth.api_key_id)
        .no_retention;
    if no_retention && (req.store == Some(true) || req.previous_response_id.is_some()) {
        return Err(ApiErrorResponse::bad_request(
            "No-retention Responses require store=false and a fresh explicit history",
        ));
    }
    if no_retention {
        req.store = Some(false);
    }
    let request_json = serde_json::to_value(&req).unwrap_or(Value::Null);
    let mut llm_guard = super::monitor_helpers::emit_llm_call(
        &state,
        client_auth.as_ref(),
        Some(&session_id),
        "/v1/responses",
        &req.model,
        req.stream,
        &request_json,
    );

    let store_flag = !no_retention && req.store.unwrap_or(true);
    let session_store = if no_retention {
        None
    } else {
        responses_session_store(&state)
    };
    let retention = {
        let cfg = state.config_manager.get();
        RetentionConfig {
            retention_days: cfg.responses.retention_days as i64,
            active_window_hours: cfg.responses.active_window_hours as i64,
        }
    };

    // If continuing a prior turn, reload its messages + tools, and what it
    // stored for replay.
    let mut prior_replay = ReplayState::default();
    // An MCP-via-LLM execution the previous response stopped with, for the
    // client's tools: resumed from storage when it is gone from memory.
    let mut prior_pending: Option<lr_mcp_via_llm::StoredPendingMixed> = None;
    let (prior_messages, prior_tools) = if let Some(prev_id) = req.previous_response_id.as_deref() {
        match session_store.as_ref().and_then(|s| {
            s.get_active_for_client(prev_id, &auth.api_key_id, &retention)
                .ok()
                .flatten()
        }) {
            Some(sess) => {
                prior_replay = ReplayState::from_json(sess.replay_json.as_deref());
                prior_pending = session_store
                    .as_ref()
                    .and_then(|s| stored_pending(s, prev_id, &auth.api_key_id));
                deserialize_history(&sess.messages_json, sess.tools_json.as_deref())
            }
            None => {
                // Clients legitimately hit stale ids; we treat them as
                // "start fresh" rather than 404 so chained turns still
                // compose reasonably.
                debug!(
                    "previous_response_id {} not found / expired; continuing without history",
                    prev_id
                );
                (Vec::new(), None)
            }
        }
    } else {
        (Vec::new(), None)
    };

    // Build a server-side `ChatCompletionRequest` that the shared
    // pipeline already knows how to validate, rate-limit,
    // guardrail-scan, and secret-scan. This is the same shape
    // `/v1/chat/completions` receives — any hardening applied there
    // now applies here with no duplicated orchestration.
    let chat_req = build_chat_completion_request(
        &req,
        prior_messages,
        prior_tools.clone(),
        std::mem::take(&mut prior_replay.reasoning_items),
    )?;

    // Single entry point for the 7-stage pipeline (validate → access
    // checks → rate limits → secret scan → guardrails → compression →
    // decision routing → convert). Responses runs guardrails sequentially
    // and preserves explicit mode metadata for auto routing.
    let turn = super::pipeline::run_turn_pipeline(
        &state,
        &auth,
        client_auth.as_ref(),
        chat_req,
        &mut llm_guard,
        "/v1/responses",
        session_id.clone(),
        super::pipeline::PipelineCaps::responses(),
    )
    .await?;
    let super::pipeline::TurnContext {
        mut chat_req,
        mut provider_request,
        session_id,
        endpoint,
        compression_tokens_saved,
        is_duplicate,
        ..
    } = turn;

    // Decide routing backend: the MCP-via-LLM orchestrator produces
    // chat-completions-shape responses just like the router does, so
    // we branch here and the Responses-emitter stays oblivious. A
    // duplicate hop is forwarded as-is: the first hop already ran the
    // orchestrator for it.
    // Reasoning items this request carries (the chain's and its own):
    // stored with the response for the next turn.
    let request_reasoning = request_reasoning_items(&provider_request);
    let mcp_via_llm = super::helpers::get_client_with_strategy(&state, &auth.api_key_id)
        .ok()
        .filter(|(client, _)| {
            client.is_mcp_via_llm()
                && !is_duplicate
                && !lr_providers::replay::tools_disabled(chat_req.extensions.as_ref())
        })
        .map(|(client, strategy)| {
            let allowed_servers = compute_allowed_mcp_servers(&state, &client);
            (client, strategy, allowed_servers)
        });

    // The pipeline leaves the per-model firewall of an MCP-via-LLM
    // client to this pass, which shows the request with the gateway's
    // tools injected.
    if let Some((client, strategy, allowed_servers)) = mcp_via_llm.as_ref() {
        super::pipeline::check_mcp_via_llm_model_firewall(
            &state,
            client_auth.as_ref().map(|e| &e.0),
            client,
            strategy,
            allowed_servers,
            &mut chat_req,
            &mut provider_request,
            &session_id,
        )
        .await
        .map_err(|e| llm_guard.capture_err(e))?;
    }
    let leading_instructions = leads_with_instructions(&req, &provider_request.messages);
    let turn_options = lr_mcp_via_llm::TurnOptions {
        // The orchestrator session that produced the turn named by
        // `previous_response_id` carries that id as its key; this turn
        // continues from a copy, keyed to this response once it succeeds.
        resume_session_key: req.previous_response_id.clone(),
        session_key: Some(response_id.clone()),
        // A forwarded tool-call delta becomes an event of a
        // `function_call` item the client must answer: send the client's
        // calls once, complete.
        withhold_tool_call_deltas: true,
        leading_instructions,
        // One `message` output item per assistant message.
        separate_assistant_messages: true,
        monitor_endpoint: Some(endpoint.to_string()),
        // The orchestrator session of `previous_response_id` may be gone;
        // its history was stored with that response.
        resume_history: prior_replay.hidden_history.take(),
        // Only a stored response keeps what a restart would lose.
        persist_pending: session_store
            .as_ref()
            .filter(|_| store_flag)
            .map(|store| pending_persistence(store.clone(), &response_id, &auth.api_key_id)),
        resume_pending: prior_pending,
    };
    let mcp_via_llm_turn = mcp_via_llm.is_some();
    let mcp_client_id = mcp_via_llm.as_ref().map(|(client, _, _)| client.id.clone());

    // Merged history the session row will capture on success (server
    // -> provider conversion drops the `name` field etc., but the
    // provider-shaped messages are what we already store everywhere
    // else in the session schema). This request's `instructions` are not
    // part of it: they apply to this request only.
    let merged_messages = provider_request.messages[usize::from(leading_instructions)..].to_vec();
    let merged_tools = provider_request.tools.clone();

    let native_documents = provider_request.has_file_inputs();
    if req.stream {
        let (stream, routing_metadata) = if let Some((client, _, allowed_servers)) = mcp_via_llm {
            match state
                .mcp_via_llm_manager
                .handle_streaming_request(
                    state.mcp_gateway.clone(),
                    state.router.clone(),
                    &client,
                    provider_request,
                    allowed_servers,
                    None,
                    Some(llm_guard.event_id().to_string()),
                    Some(session_id.clone()),
                    turn_options,
                )
                .await
            {
                Ok(s) => (s, None),
                Err(e) => {
                    return Err(llm_guard.capture_err(
                        ApiErrorResponse::from(e).without_retry_if(native_documents),
                    ));
                }
            }
        } else {
            match route_stream(&state, &auth.api_key_id, provider_request).await {
                Ok(routed) => routed,
                Err(e) => {
                    return Err(llm_guard.capture_err(e.without_retry_if(native_documents)));
                }
            }
        };

        let prompt_estimate =
            lr_providers::usage_estimate::prompt_tokens(&merged_messages, merged_tools.as_deref());

        // Consume the guard BEFORE handing off to the spawned stream:
        // we record completion ourselves at stream-end via
        // `finalize_streaming_at_end`.
        let llm_event_id = llm_guard.into_event_id();

        let emit_sse = build_stream_response(
            state.clone(),
            auth.clone(),
            session_store.clone(),
            stream,
            StreamWrapperCtx {
                response_id,
                model: req.model.clone(),
                created_at,
                store_flag,
                previous_response_id: req.previous_response_id.clone(),
                merged_messages,
                merged_tools,
                api_key_id: auth.api_key_id.clone(),
                metadata_json: req
                    .metadata
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok()),
                llm_event_id,
                started_at,
                created_at_dt,
                prompt_estimate,
                compression_tokens_saved,
                routing_metadata,
                mcp_via_llm: mcp_via_llm_turn,
                mcp_client_id,
                request_reasoning,
            },
        );

        return Ok(emit_sse);
    }

    // Non-streaming path: same MCP-via-LLM vs router branch as above.
    // We also capture the router's routing metadata (if any) so the
    // finalize step can attach it to the monitor event.
    let (completion, routing_metadata) = if let Some((client, _, allowed_servers)) = mcp_via_llm {
        let c = state
            .mcp_via_llm_manager
            .handle_request(
                state.mcp_gateway.clone(),
                &state.router,
                &client,
                provider_request,
                allowed_servers,
                None,
                Some(llm_guard.event_id().to_string()),
                Some(session_id.clone()),
                turn_options,
            )
            .await
            .map_err(|e| {
                llm_guard.capture_err(ApiErrorResponse::from(e).without_retry_if(native_documents))
            })?;
        (c, None)
    } else {
        route_complete(&state, &auth.api_key_id, provider_request)
            .await
            .map_err(|e| llm_guard.capture_err(e.without_retry_if(native_documents)))?
    };

    let mut completion = completion;
    // Assistant messages the model wrote before gateway-executed tool
    // calls: output items of their own, ahead of the final message.
    let preceding_messages = take_preceding_messages(&mut completion);
    state
        .router
        .commit_chat_cache(&auth.api_key_id, &mut completion);
    // The upstream's prompt tokens (the whole prompt, history included,
    // which is what it bills); estimated only when it reports none
    let prompt_tokens = if completion.usage.prompt_tokens > 0 {
        completion.usage.prompt_tokens
    } else {
        super::finalize::estimate_token_count(&chat_req.messages) as u32
    };

    let finalize_inputs = FinalizeInputs {
        state: &state,
        auth: &auth,
        llm_event_id: llm_guard.event_id(),
        generation_id: &response_id,
        started_at,
        created_at: created_at_dt,
        prompt_tokens,
        compression_tokens_saved,
        routing_metadata: routing_metadata.as_ref(),
        user: None,
        streamed: false,
        skip_monitor_completion: false,
    };
    let metrics = finalize_metrics_and_monitor(&finalize_inputs, &completion).await;

    // Native pass-through: when the provider is ChatGPT Plus (or any
    // future native Responses backend), `OpenAIProvider` stashes the
    // verbatim upstream JSON on `completion.extensions` under
    // `NATIVE_RESPONSES_API_EXT_KEY`. We prefer that over the lossy
    // `completion_to_response_object` translation so reasoning items,
    // encrypted content carry-over, and built-in tool results reach
    // the client intact. Falls back to the translator for every other
    // provider.
    let mut response_object = select_wire_body(&completion, &response_id, created_at);
    prepend_messages(&mut response_object, &response_id, &preceding_messages);
    let wire_body = serde_json::to_value(&response_object).unwrap_or(Value::Null);
    let finish_reason = completion
        .choices
        .first()
        .and_then(|c| c.finish_reason.clone());
    let tokens = crate::types::TokenUsage {
        prompt_tokens,
        completion_tokens: completion.usage.completion_tokens,
        total_tokens: prompt_tokens + completion.usage.completion_tokens,
        prompt_tokens_details: completion.usage.prompt_tokens_details.clone(),
        completion_tokens_details: completion.usage.completion_tokens_details.clone(),
    };
    update_response_body_and_record_generation(
        &finalize_inputs,
        &completion,
        &metrics,
        &wire_body,
        finish_reason,
        tokens,
    );

    // Persist the turn if requested.
    if store_flag {
        if let Some(ref store) = session_store {
            let mut merged_all: Vec<ChatMessage> = merged_messages.clone();
            merged_all.extend(
                preceding_messages
                    .iter()
                    .map(|text| assistant_text_message(text)),
            );
            if let Some(choice) = completion.choices.first() {
                merged_all.push(choice.message.clone());
            }
            let (messages_json, tools_json) =
                serialize_history(&merged_all, merged_tools.as_deref());
            let replay = replay_state(
                &state,
                mcp_client_id.as_deref(),
                &response_id,
                request_reasoning,
                Some(&response_object),
            );
            let session = ResponsesSession {
                id: response_id.clone(),
                client_id: auth.api_key_id.clone(),
                previous_response_id: req.previous_response_id.clone(),
                model: req.model.clone(),
                created_at,
                last_activity: Utc::now().timestamp(),
                store: true,
                metadata_json: req
                    .metadata
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok()),
                messages_json,
                tools_json,
                final_response_json: serde_json::to_string(&response_object).ok(),
                replay_json: replay.to_json(),
            };
            if let Err(e) = store.insert(&session) {
                warn!(
                    "Failed to persist /responses session {}: {}",
                    response_id, e
                );
            }
        }
    }

    // Guard's `into_event_id` defuses the auto-error-on-drop — we've
    // already completed the event above via `finalize_metrics_and_monitor`.
    let _ = llm_guard.into_event_id();
    Ok(JsonResponse(response_object).into_response())
}

/// Non-streaming router dispatch. When the free tier is exhausted and the
/// strategy offers a paid fallback, the chat route's approval decides
/// (`check_free_tier_fallback`: allow, deny, or ask the user) before the
/// request is retried on paid models.
async fn route_complete(
    state: &AppState,
    client_id: &str,
    request: lr_providers::CompletionRequest,
) -> ApiResult<(lr_providers::CompletionResponse, Option<Value>)> {
    let paid_fallback = request.clone();
    match state.router.complete(client_id, request).await {
        Err(lr_types::AppError::FreeTierFallbackAvailable {
            retry_after_secs,
            exhausted_models,
        }) => {
            super::chat::check_free_tier_fallback(
                state,
                client_id,
                &exhausted_models,
                retry_after_secs,
            )
            .await?;
            state
                .router
                .complete_with_paid_fallback(client_id, paid_fallback)
                .await
                .map_err(ApiErrorResponse::from)
        }
        other => other.map_err(ApiErrorResponse::from),
    }
}

/// Streaming counterpart of [`route_complete`].
async fn route_stream(
    state: &AppState,
    client_id: &str,
    request: lr_providers::CompletionRequest,
) -> ApiResult<(ChunkStream, Option<Value>)> {
    let paid_fallback = request.clone();
    match state.router.stream_complete(client_id, request).await {
        Err(lr_types::AppError::FreeTierFallbackAvailable {
            retry_after_secs,
            exhausted_models,
        }) => {
            super::chat::check_free_tier_fallback(
                state,
                client_id,
                &exhausted_models,
                retry_after_secs,
            )
            .await?;
            state
                .router
                .stream_complete_with_paid_fallback(client_id, paid_fallback)
                .await
                .map_err(ApiErrorResponse::from)
        }
        other => other.map_err(ApiErrorResponse::from),
    }
}

/// Chat-completions chunks from the router or the MCP-via-LLM orchestrator.
type ChunkStream = std::pin::Pin<
    Box<dyn futures::Stream<Item = lr_types::AppResult<lr_providers::CompletionChunk>> + Send>,
>;

/// Resolve the MCP servers this client is allowed to invoke via the
/// orchestrator, as chat.rs's `handle_mcp_via_llm` does.
fn compute_allowed_mcp_servers(state: &AppState, client: &lr_config::Client) -> Vec<String> {
    client
        .mcp_permissions
        .allowed_server_ids(&state.config_manager.get().mcp_servers)
}

/// True when the provider request still starts with this request's
/// `instructions` (as `build_chat_completion_request` put them there).
fn leads_with_instructions(req: &CreateResponseRequest, messages: &[ChatMessage]) -> bool {
    req.instructions
        .as_deref()
        .filter(|i| !i.is_empty())
        .is_some_and(|instructions| {
            messages.first().is_some_and(|m| {
                m.role == "system" && m.tool_calls.is_none() && m.content.as_text() == instructions
            })
        })
}

/// Remove and return the text of assistant messages an MCP-via-LLM turn
/// wrote before its final message.
fn take_preceding_messages(completion: &mut lr_providers::CompletionResponse) -> Vec<String> {
    completion
        .extensions
        .as_mut()
        .and_then(|e| e.remove(lr_mcp_via_llm::PRECEDING_MESSAGES_EXTENSION))
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Put `preceding` assistant messages in front of a response object's
/// output and number every message item's id in output order
/// (`msg_<id>`, `msg_<id>_1`, ...), as the streaming emitter does.
fn prepend_messages(response: &mut Value, response_id: &str, preceding: &[String]) {
    if preceding.is_empty() {
        return;
    }
    let Some(output) = response.get_mut("output").and_then(Value::as_array_mut) else {
        return;
    };
    let items = preceding.iter().map(|text| {
        serde_json::json!({
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": text, "annotations": []}],
        })
    });
    output.splice(0..0, items);
    for (n, item) in output
        .iter_mut()
        .filter(|item| item["type"] == "message")
        .enumerate()
    {
        item["id"] = Value::String(match n {
            0 => format!("msg_{response_id}"),
            n => format!("msg_{response_id}_{n}"),
        });
    }
}

/// The anchored reasoning items a provider request carries
/// (`INPUT_REASONING_EXTENSION`).
fn request_reasoning_items(request: &lr_providers::CompletionRequest) -> Vec<Value> {
    request
        .extensions
        .as_ref()
        .and_then(|e| e.get(lr_providers::openai_responses::INPUT_REASONING_EXTENSION))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Reasoning items of a Responses `output`, each anchored to the function
/// call or message that followed it, as `translate_input_items` anchors
/// those of a request's `input`. Items followed by nothing are dropped.
fn output_reasoning_items(response: &Value) -> Vec<Value> {
    let Some(output) = response.get("output").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut anchored = Vec::new();
    let mut unanchored: Vec<&Value> = Vec::new();
    for item in output {
        let anchor = match item_kind(item) {
            "reasoning" => {
                unanchored.push(item);
                continue;
            }
            "function_call" | "custom_tool_call" => {
                item.get("call_id").cloned().map(|id| ("call_id", id))
            }
            "message" => Some((
                "assistant_text",
                Value::String(output_text(item.get("content"))),
            )),
            _ => None,
        };
        for reasoning in unanchored.drain(..) {
            if let Some((key, value)) = &anchor {
                anchored.push(serde_json::json!({ *key: value, "item": reasoning }));
            }
        }
    }
    anchored
}

/// What a continuation of this response replays beyond its visible
/// history: the reasoning items of the chain (the request's, then the
/// response's own, without repeats) and the MCP-via-LLM orchestrator's
/// history of the turn.
fn replay_state(
    state: &AppState,
    mcp_client_id: Option<&str>,
    response_id: &str,
    request_reasoning: Vec<Value>,
    response: Option<&Value>,
) -> ReplayState {
    // A client may send items again that the chain already carries.
    let mut reasoning_items: Vec<Value> = Vec::new();
    for item in request_reasoning
        .into_iter()
        .chain(response.map(output_reasoning_items).unwrap_or_default())
    {
        if !reasoning_items.contains(&item) {
            reasoning_items.push(item);
        }
    }
    ReplayState {
        hidden_history: mcp_client_id
            .and_then(|client| state.mcp_via_llm_manager.keyed_history(client, response_id)),
        reasoning_items,
    }
}

/// Writes a turn's pending MCP-via-LLM execution to the store, keyed by
/// the response that stopped for the client's tools.
fn pending_persistence(
    store: ResponsesSessionStore,
    response_id: &str,
    client_id: &str,
) -> lr_mcp_via_llm::PendingPersistence {
    let response_id = response_id.to_string();
    let client_id = client_id.to_string();
    lr_mcp_via_llm::PendingPersistence(std::sync::Arc::new(move |pending| {
        let written = serde_json::to_string(pending)
            .map_err(|e| e.to_string())
            .and_then(|json| {
                store
                    .put_pending_mixed(&response_id, &client_id, &json)
                    .map_err(|e| e.to_string())
            });
        if let Err(e) = written {
            warn!(
                "Failed to store the pending execution of {}: {}",
                response_id, e
            );
        }
    }))
}

/// The pending MCP-via-LLM execution stored for `response_id`; a corrupt
/// one is ignored.
fn stored_pending(
    store: &ResponsesSessionStore,
    response_id: &str,
    client_id: &str,
) -> Option<lr_mcp_via_llm::StoredPendingMixed> {
    let json = store
        .get_pending_mixed(response_id, client_id)
        .map_err(|e| {
            warn!(
                "Failed to read the pending execution of {}: {}",
                response_id, e
            )
        })
        .ok()
        .flatten()?;
    serde_json::from_str(&json)
        .map_err(|e| {
            warn!(
                "Ignoring the corrupt pending execution of {}: {}",
                response_id, e
            )
        })
        .ok()
}

/// An assistant message holding only `text`.
fn assistant_text_message(text: &str) -> ChatMessage {
    ChatMessage {
        annotations: None,
        role: "assistant".into(),
        content: lr_providers::ChatMessageContent::Text(text.to_string()),
        tool_calls: None,
        tool_call_id: None,
        name: None,
        reasoning_content: None,
    }
}

// ============================================================================
// Translation: CreateResponseRequest → server-side ChatCompletionRequest
// ============================================================================
//
// We produce the same `ChatCompletionRequest` shape the chat-completions
// route receives, so the shared pipeline helpers (validate, rate limits,
// guardrails, secret scan, compression) can run without any
// /responses-specific branching.

/// `prior_reasoning`: the anchored reasoning items stored with the response
/// this request continues; they go in front of the request's own.
fn build_chat_completion_request(
    req: &CreateResponseRequest,
    prior_messages: Vec<ChatMessage>,
    prior_tools: Option<Vec<lr_providers::Tool>>,
    prior_reasoning: Vec<Value>,
) -> ApiResult<ChatCompletionRequest> {
    // Prior messages come from the session store as provider-shape
    // `lr_providers::ChatMessage`; convert to server-shape messages.
    let mut messages: Vec<ServerChatMessage> =
        prior_messages.iter().map(provider_msg_to_server).collect();

    if let Some(instr) = req.instructions.as_deref() {
        if !instr.is_empty() {
            messages.insert(
                0,
                ServerChatMessage {
                    annotations: None,
                    role: "system".into(),
                    content: Some(ServerMessageContent::Text(instr.to_string())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                },
            );
        }
    }

    // Translate input items into ChatMessages; reasoning items travel
    // beside them (see `INPUT_REASONING_EXTENSION`).
    let mut reasoning_items: Vec<Value> = prior_reasoning;
    let new_messages = match &req.input {
        ResponseInput::Text(s) => vec![ServerChatMessage {
            annotations: None,
            role: "user".into(),
            content: Some(ServerMessageContent::Text(s.clone())),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }],
        ResponseInput::Items(items) => translate_input_items(items, &mut reasoning_items)?,
    };
    messages.extend(new_messages);
    // The stored chain's items and the request's own: once each.
    let mut unique: Vec<Value> = Vec::with_capacity(reasoning_items.len());
    for item in reasoning_items {
        if !unique.contains(&item) {
            unique.push(item);
        }
    }
    let reasoning_items = unique;
    let mut extensions = req.extensions.clone();
    if let Some(extensions) = extensions.as_mut() {
        // Only this route fills it, from the request's own input.
        extensions.remove(lr_providers::openai_responses::INPUT_REASONING_EXTENSION);
    }
    if !reasoning_items.is_empty() {
        extensions.get_or_insert_with(Default::default).insert(
            lr_providers::openai_responses::INPUT_REASONING_EXTENSION.to_string(),
            Value::Array(reasoning_items),
        );
    }
    let extensions = extensions.filter(|e| !e.is_empty());

    // Tools: prefer caller's `tools` over any prior ones.
    let tools: Option<Vec<ServerTool>> = match req.tools.as_ref() {
        Some(list) => Some(list.iter().filter_map(value_to_server_tool).collect()),
        None => prior_tools.map(|ts| ts.iter().map(provider_tool_to_server).collect::<Vec<_>>()),
    };

    let tool_choice = req
        .tool_choice
        .as_ref()
        .and_then(value_to_server_tool_choice);

    let response_format = requested_response_format(req)?;

    Ok(ChatCompletionRequest {
        max_tool_calls: None,
        model: req.model.clone(),
        messages,
        temperature: req.temperature,
        top_p: req.top_p,
        max_tokens: None,
        max_completion_tokens: req.max_output_tokens,
        n: None,
        stop: None,
        stream: req.stream,
        stream_options: None,
        logprobs: None,
        top_logprobs: None,
        frequency_penalty: None,
        presence_penalty: None,
        top_k: None,
        seed: None,
        repetition_penalty: None,
        response_format,
        tools,
        tool_choice,
        parallel_tool_calls: req.parallel_tool_calls,
        logit_bias: None,
        service_tier: None,
        store: req.store,
        metadata: req.metadata.as_ref().and_then(|v| v.as_object()).map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        }),
        modalities: None,
        audio: None,
        prediction: None,
        reasoning_effort: req.reasoning.as_ref().and_then(|r| r.effort.clone()),
        extensions,
        user: None,
    })
}

/// Translate Responses `input` items into chat messages. `reasoning`
/// items are collected into `reasoning` (anchored to the call or assistant
/// message that followed them) instead; an item type with no chat
/// representation is an error rather than silently dropped.
fn translate_input_items(
    items: &[Value],
    reasoning: &mut Vec<Value>,
) -> ApiResult<Vec<ServerChatMessage>> {
    let mut messages = Vec::with_capacity(items.len());
    let mut unanchored: Vec<Value> = Vec::new();
    for item in items {
        let kind = item_kind(item);
        if kind == "reasoning" {
            unanchored.push(item.clone());
            continue;
        }
        let Some(message) = response_item_to_server_message(item) else {
            if matches!(
                kind,
                "message"
                    | "function_call"
                    | "function_call_output"
                    | "custom_tool_call"
                    | "custom_tool_call_output"
            ) {
                return Err(ApiErrorResponse::bad_request(format!(
                    "Malformed `{kind}` input item"
                ))
                .with_param("input"));
            }
            return Err(ApiErrorResponse::bad_request(format!(
                "Input items of type `{kind}` are not supported"
            ))
            .with_param("input"));
        };
        if !unanchored.is_empty() {
            let anchor = match (message.role.as_str(), &message.tool_calls) {
                ("assistant", Some(calls)) => calls
                    .first()
                    .map(|call| ("call_id", Value::String(call.id.clone()))),
                ("assistant", None) => match &message.content {
                    Some(ServerMessageContent::Text(text)) => {
                        Some(("assistant_text", Value::String(text.clone())))
                    }
                    Some(ServerMessageContent::Parts(parts)) => Some((
                        "assistant_text",
                        Value::String(
                            parts
                                .iter()
                                .filter_map(|p| match p {
                                    ServerContentPart::Text { text } => Some(text.as_str()),
                                    _ => None,
                                })
                                .collect::<String>(),
                        ),
                    )),
                    None => None,
                },
                _ => None,
            };
            for item in std::mem::take(&mut unanchored) {
                if let Some((key, value)) = &anchor {
                    reasoning.push(serde_json::json!({ *key: value, "item": item }));
                }
            }
        }
        messages.push(message);
    }
    Ok(messages)
}

fn item_kind(item: &Value) -> &str {
    item.get("type")
        .and_then(|v| v.as_str())
        .unwrap_or(if item.get("role").is_some() {
            "message"
        } else {
            ""
        })
}

/// Downconvert `lr_providers::ChatMessage` (from the session store)
/// to the server-side `ChatMessage` the pipeline helpers expect.
/// Used only for historical replay — never the reverse.
fn provider_msg_to_server(m: &ChatMessage) -> ServerChatMessage {
    let content = match &m.content {
        lr_providers::ChatMessageContent::Text(t) => {
            if t.is_empty() {
                None
            } else {
                Some(ServerMessageContent::Text(t.clone()))
            }
        }
        lr_providers::ChatMessageContent::Parts(parts) => {
            let mapped: Vec<ServerContentPart> = parts
                .iter()
                .map(|p| match p {
                    lr_providers::ContentPart::File { file } => {
                        ServerContentPart::File { file: file.clone() }
                    }
                    lr_providers::ContentPart::Text { text } => {
                        ServerContentPart::Text { text: text.clone() }
                    }
                    lr_providers::ContentPart::ImageUrl { image_url } => {
                        ServerContentPart::ImageUrl {
                            image_url: ServerImageUrl {
                                url: image_url.url.clone(),
                                detail: image_url.detail.clone(),
                            },
                        }
                    }
                })
                .collect();
            Some(ServerMessageContent::Parts(mapped))
        }
    };
    let tool_calls = m.tool_calls.as_ref().map(|tcs| {
        tcs.iter()
            .map(|tc| ServerToolCall {
                id: tc.id.clone(),
                tool_type: tc.tool_type.clone(),
                function: ServerFunctionCall {
                    name: tc.function.name.clone(),
                    arguments: tc.function.arguments.clone(),
                },
            })
            .collect()
    });
    ServerChatMessage {
        annotations: None,
        role: m.role.clone(),
        content,
        name: m.name.clone(),
        tool_calls,
        tool_call_id: m.tool_call_id.clone(),
        reasoning_content: m.reasoning_content.clone(),
    }
}

fn provider_tool_to_server(t: &lr_providers::Tool) -> ServerTool {
    ServerTool {
        tool_type: t.tool_type.clone(),
        function: ServerFunctionDefinition {
            name: t.function.name.clone(),
            description: t.function.description.clone(),
            parameters: t.function.parameters.clone(),
            strict: t.function.strict,
        },
    }
}

fn response_item_to_server_message(item: &Value) -> Option<ServerChatMessage> {
    let obj = item.as_object()?;
    match item_kind(item) {
        "message" => {
            let role = obj
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("user")
                .to_string();
            let content = obj.get("content")?;
            let content = Some(content_from_response_parts(content));
            Some(ServerChatMessage {
                annotations: None,
                role,
                content,
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            })
        }
        "function_call" => {
            let call_id = obj.get("call_id").and_then(|v| v.as_str())?.to_string();
            let name = obj.get("name").and_then(|v| v.as_str())?.to_string();
            let arguments = obj
                .get("arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(ServerChatMessage {
                annotations: None,
                role: "assistant".into(),
                content: None,
                name: None,
                tool_calls: Some(vec![ServerToolCall {
                    id: call_id,
                    tool_type: "function".into(),
                    function: ServerFunctionCall { name, arguments },
                }]),
                tool_call_id: None,
                reasoning_content: None,
            })
        }
        // A custom tool takes free-form input: it becomes the call's
        // arguments, verbatim. Whether it replays as a custom item is
        // decided by the tool's declaration (`type: "custom"`).
        "custom_tool_call" => {
            let call_id = obj.get("call_id").and_then(|v| v.as_str())?.to_string();
            let name = obj.get("name").and_then(|v| v.as_str())?.to_string();
            let input = obj
                .get("input")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(ServerChatMessage {
                annotations: None,
                role: "assistant".into(),
                content: None,
                name: None,
                tool_calls: Some(vec![ServerToolCall {
                    id: call_id,
                    tool_type: "function".into(),
                    function: ServerFunctionCall {
                        name,
                        arguments: input,
                    },
                }]),
                tool_call_id: None,
                reasoning_content: None,
            })
        }
        "function_call_output" | "custom_tool_call_output" => {
            let call_id = obj.get("call_id").and_then(|v| v.as_str())?.to_string();
            let output = output_text(obj.get("output"));
            Some(ServerChatMessage {
                annotations: None,
                role: "tool".into(),
                content: Some(ServerMessageContent::Text(output)),
                name: None,
                tool_calls: None,
                tool_call_id: Some(call_id),
                reasoning_content: None,
            })
        }
        _ => None,
    }
}

/// A tool output: a string, or (Responses API) a list of content parts
/// whose text is joined.
fn output_text(output: Option<&Value>) -> String {
    match output {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn content_from_response_parts(content: &Value) -> ServerMessageContent {
    if let Some(s) = content.as_str() {
        return ServerMessageContent::Text(s.to_string());
    }
    let Some(arr) = content.as_array() else {
        return ServerMessageContent::Text(String::new());
    };
    let mut parts: Vec<ServerContentPart> = Vec::new();
    for p in arr {
        let obj = match p.as_object() {
            Some(o) => o,
            None => continue,
        };
        match obj.get("type").and_then(|v| v.as_str()) {
            Some("input_text") | Some("output_text") => {
                if let Some(text) = obj.get("text").and_then(|v| v.as_str()) {
                    parts.push(ServerContentPart::Text {
                        text: text.to_string(),
                    });
                }
            }
            Some("input_file") => {
                // The ingress normalizer already validated the complete shape.
                if let Ok(file) = serde_json::from_value::<lr_providers::documents::FileInput>(
                    serde_json::json!({"filename":obj.get("filename"),"file_data":obj.get("file_data")}),
                ) {
                    parts.push(ServerContentPart::File { file });
                }
            }
            Some("input_image") => {
                let url = obj
                    .get("image_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let detail = obj
                    .get("detail")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                parts.push(ServerContentPart::ImageUrl {
                    image_url: ServerImageUrl { url, detail },
                });
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        ServerMessageContent::Text(String::new())
    } else {
        ServerMessageContent::Parts(parts)
    }
}

fn value_to_server_tool(v: &Value) -> Option<ServerTool> {
    let obj = v.as_object()?;
    let tool_type = obj
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("function")
        .to_string();
    let name = obj.get("name").and_then(|v| v.as_str())?.to_string();
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // A custom tool has no JSON schema; its optional input grammar
    // (`format`) travels in `parameters` so a Responses upstream gets it
    // back.
    let parameters = if tool_type == "custom" {
        obj.get("format").cloned().unwrap_or(Value::Null)
    } else {
        obj.get("parameters").cloned().unwrap_or(Value::Null)
    };
    Some(ServerTool {
        tool_type,
        function: ServerFunctionDefinition {
            name,
            description,
            parameters,
            strict: obj.get("strict").and_then(Value::as_bool),
        },
    })
}

fn value_to_server_tool_choice(v: &Value) -> Option<ServerToolChoice> {
    if let Some(s) = v.as_str() {
        return Some(ServerToolChoice::Auto(s.to_string()));
    }
    let obj = v.as_object()?;
    let tool_type = obj
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("function")
        .to_string();
    let name = obj
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(|v| v.as_str())?;
    Some(ServerToolChoice::Specific {
        tool_type,
        function: ServerFunctionName {
            name: name.to_string(),
        },
    })
}

/// The output format of a request: `text.format`, or `response_format` as in
/// Chat Completions.
fn requested_response_format(
    req: &CreateResponseRequest,
) -> ApiResult<Option<ServerResponseFormat>> {
    let (format, param) = match req.text.as_ref().and_then(|text| text.get("format")) {
        Some(format) if !format.is_null() => (Some(format), "text.format"),
        _ => (req.response_format.as_ref(), "response_format"),
    };
    format
        .map(|format| {
            super::gateway_json::typed(format.clone()).map_err(|error| error.with_param(param))
        })
        .transpose()
}

// ============================================================================
// Streaming wrapper: router stream → Responses-API SSE
// ============================================================================

struct StreamWrapperCtx {
    response_id: String,
    model: String,
    created_at: i64,
    store_flag: bool,
    previous_response_id: Option<String>,
    merged_messages: Vec<ChatMessage>,
    merged_tools: Option<Vec<Tool>>,
    api_key_id: String,
    metadata_json: Option<String>,
    llm_event_id: String,
    started_at: Instant,
    created_at_dt: chrono::DateTime<Utc>,
    /// Estimate of the whole prompt, used when the upstream reports no usage
    prompt_estimate: u64,
    compression_tokens_saved: u64,
    routing_metadata: Option<serde_json::Value>,
    /// The MCP-via-LLM orchestrator records the turn on the monitor event,
    /// call by call; this stream must not overwrite it.
    mcp_via_llm: bool,
    /// The MCP-via-LLM client, whose orchestrator history is stored with
    /// the response
    mcp_client_id: Option<String>,
    /// Reasoning items the request carried, stored with the response
    request_reasoning: Vec<Value>,
}

fn build_stream_response(
    state: AppState,
    auth: AuthContext,
    session_store: Option<ResponsesSessionStore>,
    upstream: ChunkStream,
    ctx: StreamWrapperCtx,
) -> Response {
    let StreamWrapperCtx {
        response_id,
        model,
        created_at,
        store_flag,
        previous_response_id,
        merged_messages,
        merged_tools,
        api_key_id,
        metadata_json,
        llm_event_id,
        started_at,
        created_at_dt,
        prompt_estimate,
        compression_tokens_saved,
        routing_metadata,
        mcp_via_llm,
        mcp_client_id,
        request_reasoning,
    } = ctx;

    // Produce SSE `Event`s as the chat-completions stream flows in.
    let mut emitter = ResponsesEmitter::new(response_id.clone(), model.clone(), created_at);
    let mut finish_reason: Option<String> = None;
    let mut assistant_text = String::new();
    let mut assistant_reasoning = String::new();
    // Earlier assistant messages of the turn (text before gateway calls)
    let mut assistant_messages: Vec<String> = Vec::new();
    let mut tool_calls: Vec<lr_providers::ToolCall> = Vec::new();
    let mut model_name_observed: Option<String> = None;
    // Usage, provider and generated characters; finalizes from what was
    // produced so far if the client disconnects mid-stream
    let tracker = std::sync::Arc::new(parking_lot::Mutex::new(StreamTracker::for_native_documents(merged_messages.iter().any(|m|matches!(&m.content,lr_providers::ChatMessageContent::Parts(parts) if parts.iter().any(|p|matches!(p,lr_providers::ContentPart::File{..})))))));
    let mut abandoned = FinalizeOnDrop::new(
        AbandonedStream {
            state: state.clone(),
            auth: auth.clone(),
            llm_event_id: llm_event_id.clone(),
            generation_id: response_id.clone(),
            started_at,
            created_at: created_at_dt,
            compression_tokens_saved,
            model: model.clone(),
            prompt_estimate,
            skip_monitor_completion: mcp_via_llm,
        },
        tracker.clone(),
    );
    // True once we see any chunk carrying a raw Responses SSE
    // envelope — signals we're in native pass-through mode and should
    // not emit the emitter's synthesized finish frames (upstream
    // already sent `response.completed`).
    let mut saw_native_envelope = false;
    // Captures the last `response.completed` (or `response.incomplete`)
    // envelope when in native
    // pass-through mode. Used as the wire_body for telemetry so the
    // monitor UI shows the upstream's canonical response object —
    // including reasoning items the emitter's synthesized
    // `final_response_object` would lose.
    let mut native_completed_envelope: Option<Value> = None;
    // The MCP-via-LLM tool loop's metadata, reported on the response.
    let mut mcp_via_llm_meta: Option<Value> = None;

    let emitted = async_stream::stream! {
        // Main loop: translate each chunk into zero-or-more SSE frames.
        // The emitter opens translated streams on the first chunk. Native
        // Responses streams already carry their own opening event and
        // sequence, so emitting a local opening here would duplicate it.
        let mut stream = upstream;
        while let Some(chunk_result) = stream.next().await {
            let chunk = match chunk_result {
                Ok(c) => c,
                Err(e) => {
                    // Emit an error frame, complete the LlmCall monitor
                    // event with the error so it doesn't dangle in
                    // `Pending`, and terminate. We previously just
                    // returned here, leaving the event un-completed —
                    // which left the UI's "in flight" indicator stuck
                    // and dropped the failure from the access log.
                    let api_error:ApiErrorResponse=e.into();
                    let error_status=api_error.status.as_u16();
                    let error_message=api_error.error.error.message.clone();
                    let mut error_body=serde_json::to_value(api_error.error.as_ref()).unwrap_or_default();
                    // What a non-streaming request gets for the failure:
                    // its type and status, and its code (required on a
                    // Responses error: the type when the error has none).
                    error_body["error"]["status"]=serde_json::json!(error_status);
                    if error_body["error"]["code"].is_null() {
                        error_body["error"]["code"]=error_body["error"]["type"].clone();
                    }
                    if let Some(routing)=api_error.error.extensions.as_ref().and_then(|extensions| extensions.get("localrouter.routing")) {
                        super::monitor_helpers::update_llm_call_routing(&state,&llm_event_id,routing);
                    }
                    for mut frame in emitter.fail(error_body["error"].clone()) {
                        if frame.event == "response.failed" {
                            frame.data["response"]["extensions"] = error_body["extensions"].clone();
                        }
                        yield sse_event(frame);
                    }
                    abandoned.disarm();
                    if mcp_via_llm {
                        // Keep the orchestrator's record of the calls that ran.
                        super::monitor_helpers::mark_llm_call_failed(&state, &llm_event_id, &error_message);
                    } else {
                        let provider_for_err = tracker.lock().provider(&model);
                        let model_for_err = model_name_observed.clone().unwrap_or_else(|| model.clone());
                        super::monitor_helpers::complete_llm_call_error(
                            &state,
                            &llm_event_id,
                            &provider_for_err,
                            &model_for_err,
                            error_status,
                            &error_message,
                        );
                    }
                    return;
                }
            };
            let mut chunk = chunk;
            // MCP via LLM: one assistant message ended, the next text
            // starts another output item.
            if chunk.extensions.as_ref().is_some_and(|e| e.contains_key(lr_mcp_via_llm::MESSAGE_BOUNDARY_EXTENSION)) {
                if !assistant_text.is_empty() {
                    assistant_messages.push(std::mem::take(&mut assistant_text));
                }
                // That message's reasoning went with it (stored messages
                // before the last one are text only, as non-streaming).
                assistant_reasoning.clear();
                for frame in emitter.close_message() {
                    yield sse_event(frame);
                }
                continue;
            }
            // A resumed MCP-via-LLM turn arrives as one chunk; messages
            // before its final one come along as an extension.
            let preceding: Vec<String> = chunk
                .extensions
                .as_mut()
                .and_then(|e| e.remove(lr_mcp_via_llm::PRECEDING_MESSAGES_EXTENSION))
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            for text in preceding {
                for frame in emitter.add_message(&text) {
                    yield sse_event(frame);
                }
                assistant_messages.push(text);
            }
            // Capture finish_reason / text / tool_calls for the
            // persisted session row.
            if model_name_observed.is_none() && !chunk.model.is_empty() {
                model_name_observed = Some(chunk.model.clone());
            }
            for choice in &chunk.choices {
                if let Some(c) = &choice.delta.content {
                    assistant_text.push_str(c);
                }
                if let Some(r) = &choice.delta.reasoning_content {
                    assistant_reasoning.push_str(r);
                }
                if let Some(tcs) = &choice.delta.tool_calls {
                    accumulate_tool_calls(&mut tool_calls, tcs);
                }
                if let Some(fr) = &choice.finish_reason {
                    finish_reason = Some(fr.clone());
                }
            }
            tracker.lock().observe(&chunk);
            if let Some(meta) = chunk.extensions.as_ref().and_then(|e| e.get(lr_mcp_via_llm::MCP_VIA_LLM_EXTENSION)) {
                mcp_via_llm_meta = Some(meta.clone());
            }
            // Native pass-through: if the upstream Responses API
            // emitted raw SSE envelopes (e.g. ChatGPT Plus, where the
            // translator stashes them via NATIVE_RESPONSES_SSE_EXT_KEY),
            // forward each envelope verbatim so reasoning deltas,
            // encrypted-content carry-over, and built-in tool events
            // reach the client intact. Otherwise fall back to the
            // `ResponsesEmitter` re-serialization.
            let native = chunk.extensions.as_ref().is_some_and(|ext| {
                ext.contains_key(lr_providers::openai_responses::NATIVE_RESPONSES_SSE_EXT_KEY)
            });
            saw_native_envelope |= native;
            for frame in response_frames_for_chunk(&mut emitter, chunk) {
                // Capture the canonical final response object from the
                // last `response.completed` event — used as the wire
                // body for monitor telemetry below so the UI sees the
                // upstream's full response (including reasoning items)
                // rather than the emitter's synthesized stand-in.
                if native && matches!(frame.event.as_str(), "response.completed" | "response.incomplete") {
                    if let Some(resp) = frame.data.get("response") {
                        native_completed_envelope = Some(resp.clone());
                    }
                }
                yield sse_event(frame);
            }
        }

        // Finish frames: skip when upstream was native Responses SSE
        // (it already emitted `response.completed` itself). Otherwise
        // emit the synthesized finish frames.
        if !saw_native_envelope {
            for mut frame in emitter.finish(finish_reason.as_deref()) {
                if frame.event == "response.completed" || frame.event == "response.incomplete" {
                    let tracked = tracker.lock();
                    if let Some(extensions) = tracked.response_extensions() { frame.data["response"]["extensions"] = serde_json::json!(extensions); }
                    if let Some(meta) = &mcp_via_llm_meta {
                        frame.data["response"]["extensions"][lr_mcp_via_llm::MCP_VIA_LLM_EXTENSION] = meta.clone();
                    }
                    // The same usage the non-streaming response reports
                    let usage = tracked.client_usage(prompt_estimate);
                    frame.data["response"]["usage"] =
                        lr_providers::openai_responses::usage_object(&lr_providers::TokenUsage {
                            prompt_tokens: usage.prompt_tokens,
                            completion_tokens: usage.completion_tokens,
                            total_tokens: usage.total_tokens,
                            prompt_tokens_details: usage.prompt_tokens_details,
                            completion_tokens_details: usage.completion_tokens_details,
                        });
                }
                yield sse_event(frame);
            }
        }

        // Finalize telemetry: cost, metrics, tray graph, access log,
        // `complete_llm_call`, `update_llm_call_response_body`, and
        // the generation-tracker row. Uses the upstream's usage, else an
        // estimate from the whole prompt and everything generated.
        abandoned.disarm();
        let tracked = std::mem::take(&mut *tracker.lock());
        let totals = tracked.totals(prompt_estimate);
        let prompt_tokens = totals.prompt_tokens;
        let provider_for_finalize = tracked.provider(&model);
        // Chunks carry `provider/model`; pricing uses the bare model
        let model_for_finalize = model_name_observed.clone().unwrap_or_else(|| model.clone());
        let model_for_finalize = model_for_finalize
            .strip_prefix(&format!("{provider_for_finalize}/"))
            .map(str::to_string)
            .unwrap_or(model_for_finalize);
        // In native pass-through mode, prefer the upstream's canonical
        // `response.completed` envelope (preserves reasoning items,
        // built-in tool results) over the emitter's synthesized
        // `final_response_object`. Falls back when the upstream
        // sequence didn't carry that event (defensive).
        let mut wire_body = native_completed_envelope.clone().unwrap_or_else(|| {
            let final_body = emitter.final_response_object(
                ResponsesEmitter::status_for(finish_reason.as_deref()),
            );
            serde_json::to_value(&final_body).unwrap_or(Value::Null)
        });
        if let Some(extensions) = tracked.response_extensions() {
            if wire_body.get("response").is_some() { wire_body["response"]["extensions"] = serde_json::json!(extensions); }
            else { wire_body["extensions"] = serde_json::json!(extensions); }
        }
        let finalize_inputs = crate::routes::finalize::FinalizeInputs {
            state: &state,
            auth: &auth,
            llm_event_id: &llm_event_id,
            generation_id: &response_id,
            started_at,
            created_at: created_at_dt,
            prompt_tokens,
            compression_tokens_saved,
            routing_metadata: routing_metadata.as_ref(),
            user: None,
            streamed: true,
            skip_monitor_completion: mcp_via_llm,
        };
        crate::routes::finalize::finalize_streaming_at_end(
            &finalize_inputs,
            crate::routes::finalize::StreamingFinalizeSummary {
                extensions: tracked.response_extensions(),
                provider: provider_for_finalize,
                model: model_for_finalize,
                prompt_tokens,
                completion_tokens: totals.completion_tokens,
                reasoning_tokens: totals.reasoning_tokens.map(u64::from),
                prompt_tokens_details: tracked.prompt_tokens_details(),
                finish_reason: finish_reason.clone(),
                content_preview: assistant_text.clone(),
            },
            &wire_body,
        ).await;

        // Persist the session on success (best-effort — don't fail
        // the stream if the write fails).
        if store_flag {
            if let Some(store) = session_store.as_ref() {
                let mut merged_all = merged_messages;
                merged_all.extend(assistant_messages.iter().map(|text| assistant_text_message(text)));
                let assistant_msg = lr_providers::ChatMessage {
                    annotations: None,
                    role: "assistant".into(),
                    content: lr_providers::ChatMessageContent::Text(assistant_text),
                    tool_calls: if tool_calls.is_empty() { None } else { Some(tool_calls) },
                    tool_call_id: None,
                    name: None,
                    reasoning_content: (!assistant_reasoning.is_empty()).then_some(assistant_reasoning),
                };
                merged_all.push(assistant_msg);
                let (messages_json, tools_json) = serialize_history(&merged_all, merged_tools.as_deref());
                let replay = replay_state(
                    &state,
                    mcp_client_id.as_deref(),
                    &response_id,
                    request_reasoning,
                    native_completed_envelope.as_ref(),
                );
                let status = ResponsesEmitter::status_for(finish_reason.as_deref());
                let session = ResponsesSession {
                    id: response_id.clone(),
                    client_id: api_key_id,
                    previous_response_id,
                    model,
                    created_at,
                    last_activity: Utc::now().timestamp(),
                    store: true,
                    metadata_json,
                    messages_json,
                    tools_json,
                    final_response_json: serde_json::to_string(
                        &emitter.final_response_object(status),
                    )
                    .ok(),
                    replay_json: replay.to_json(),
                };
                if let Err(e) = store.insert(&session) {
                    warn!("Failed to persist streaming /responses session: {}", e);
                }
            }
        }
    };

    Sse::new(emitted)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn response_frames_for_chunk(
    emitter: &mut ResponsesEmitter,
    chunk: lr_providers::CompletionChunk,
) -> Vec<ResponsesSseFrame> {
    let native_envelope = chunk.extensions.as_ref().and_then(|ext| {
        ext.get(lr_providers::openai_responses::NATIVE_RESPONSES_SSE_EXT_KEY)
            .cloned()
    });
    if let Some(envelope) = native_envelope {
        // Keep native event payloads and sequence numbers intact, rewriting
        // only the response handle so continuations use our session store.
        let envelope = rewrite_envelope_response_id(envelope, &emitter.response_id);
        let event = envelope["type"].as_str().unwrap_or("message").to_owned();
        // Maintain the translated view for monitoring and any local failure,
        // without emitting a second opening event or translated text deltas.
        let _ = emitter.on_chunk(chunk);
        emitter.observe_native_envelope(&envelope);
        vec![ResponsesSseFrame {
            event,
            data: envelope,
        }]
    } else {
        emitter.on_chunk(chunk)
    }
}

fn sse_event(frame: ResponsesSseFrame) -> Result<axum::response::sse::Event, Infallible> {
    let data = serde_json::to_string(&frame.data).unwrap_or_else(|_| "{}".to_string());
    Ok(axum::response::sse::Event::default()
        .event(frame.event)
        .data(data))
}

/// Fold streaming `ToolCallDelta`s into a cumulative `ToolCall` list,
/// so the persisted session row captures the complete assistant turn
/// (name + assembled arguments) instead of just the last delta.
fn accumulate_tool_calls(
    sink: &mut Vec<lr_providers::ToolCall>,
    deltas: &[lr_providers::ToolCallDelta],
) {
    for d in deltas {
        let idx = d.index as usize;
        while sink.len() <= idx {
            sink.push(lr_providers::ToolCall {
                id: String::new(),
                tool_type: "function".into(),
                function: lr_providers::FunctionCall {
                    name: String::new(),
                    arguments: String::new(),
                },
            });
        }
        let entry = &mut sink[idx];
        if let Some(id) = &d.id {
            if entry.id.is_empty() {
                entry.id = id.clone();
            }
        }
        if let Some(tt) = &d.tool_type {
            entry.tool_type = tt.clone();
        }
        if let Some(func) = &d.function {
            if let Some(name) = &func.name {
                if entry.function.name.is_empty() {
                    entry.function.name = name.clone();
                }
            }
            if let Some(args) = &func.arguments {
                entry.function.arguments.push_str(args);
            }
        }
    }
}

// ============================================================================
// Session store accessor
// ============================================================================

/// Lazily open the SQLite session DB on first use and spin up the
/// background retention sweeper at the same time. Wiring the store
/// into `AppState::new()` would cascade through every call site —
/// this preserves the same single-instance semantics without the
/// churn, and degrades to `None` on IO errors so the route still
/// functions (just without persistence).
fn responses_session_store(state: &AppState) -> Option<ResponsesSessionStore> {
    use std::sync::OnceLock;
    static STORE: OnceLock<Option<ResponsesSessionStore>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let path = responses_sessions_db_path()?;
            match ResponsesSessionStore::open(&path) {
                Ok(s) => {
                    // Periodic retention sweep: every hour, drop rows
                    // older than `retention_days`. The sweeper lives
                    // for the app lifetime; when the store handle is
                    // dropped the task exits naturally.
                    let swept = s.clone();
                    let cfg_manager = state.config_manager.clone();
                    lr_types::spawn_traced(async move {
                        let mut interval =
                            tokio::time::interval(std::time::Duration::from_secs(3600));
                        // Skip the first tick — it fires immediately
                        // and we just opened the DB.
                        interval.tick().await;
                        loop {
                            interval.tick().await;
                            let cfg = cfg_manager.get();
                            let retention = RetentionConfig {
                                retention_days: cfg.responses.retention_days as i64,
                                active_window_hours: cfg.responses.active_window_hours as i64,
                            };
                            if let Err(e) = swept.sweep_expired(&retention) {
                                warn!("Responses sessions sweep failed: {}", e);
                            }
                        }
                    });
                    Some(s)
                }
                Err(e) => {
                    warn!(
                        "Failed to open responses sessions DB at {}: {}",
                        path.display(),
                        e
                    );
                    None
                }
            }
        })
        .clone()
}

/// In the app's data directory: the dev build's for a dev build, and the
/// `LOCALROUTER_ENV` instance's for one.
#[cfg(not(test))]
fn responses_sessions_db_path() -> Option<std::path::PathBuf> {
    lr_utils::paths::config_dir()
        .ok()
        .map(|dir| sessions_db_in(&dir))
}

fn sessions_db_in(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir.join("responses-sessions").join("sessions.db")
}

/// Tests keep their sessions out of the user's data directory.
#[cfg(test)]
fn responses_sessions_db_path() -> Option<std::path::PathBuf> {
    Some(sessions_db_in(&std::env::temp_dir().join(format!(
        "lr-responses-sessions-test-{}",
        Uuid::new_v4()
    ))))
}

// ============================================================================
// Wire-body selection: native Responses JSON (when the provider
// produced it) vs. `completion_to_response_object` translation.
// ============================================================================

/// Overwrite the top-level `response.id` inside a Responses API SSE
/// envelope with LocalRouter's own response_id, leaving everything
/// else verbatim. Used in the streaming native pass-through path.
///
/// Envelopes come in two shapes, both handled here:
///   - Events wrapping a full response object: `{type, response: {...}}`
///   - Delta events referencing a response by id: `{type, response_id, ...}`
fn rewrite_envelope_response_id(mut envelope: Value, response_id: &str) -> Value {
    if let Some(obj) = envelope.as_object_mut() {
        // Shape 1: `{type, response: {id, ...}}`
        if let Some(resp) = obj.get_mut("response").and_then(|v| v.as_object_mut()) {
            resp.insert("id".to_string(), Value::String(response_id.to_string()));
        }
        // Shape 2: `{type, response_id: "..."}`
        if obj.contains_key("response_id") {
            obj.insert(
                "response_id".to_string(),
                Value::String(response_id.to_string()),
            );
        }
    }
    envelope
}

/// Pick the best wire-format body for the `/v1/responses` reply.
///
/// When the provider (today: ChatGPT Plus via `OpenAIProvider`)
/// stashed the verbatim upstream Responses API JSON on
/// `completion.extensions[NATIVE_RESPONSES_API_EXT_KEY]`, we use it
/// directly — this is the native pass-through path that preserves
/// reasoning items, encrypted-content carry-over, and built-in tool
/// results that `response_to_completion` silently drops.
///
/// Otherwise we fall back to `completion_to_response_object`, which
/// synthesizes a minimal Responses-shaped body from the
/// ChatCompletion result.
///
/// In both cases we overwrite the top-level `id` with LocalRouter's
/// own `response_id` so clients' `previous_response_id` round-trips
/// hit our session store, not the upstream's opaque handle.
fn select_wire_body(
    completion: &lr_providers::CompletionResponse,
    response_id: &str,
    created_at: i64,
) -> Value {
    let native_raw = completion
        .extensions
        .as_ref()
        .and_then(|ext| {
            ext.get(lr_providers::openai_responses::NATIVE_RESPONSES_API_EXT_KEY)
                .cloned()
        })
        .map(|mut v| {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("id".to_string(), Value::String(response_id.to_string()));
            }
            v
        });
    let mut body = native_raw
        .unwrap_or_else(|| completion_to_response_object(completion, response_id, created_at));
    if body.is_object() {
        for key in [
            lr_providers::gateway::EXTENSION,
            lr_providers::documents::METADATA_EXTENSION,
            "localrouter.routing",
            lr_providers::session::ACCOUNTING,
            lr_providers::response_cache::EXTENSION,
            lr_mcp_via_llm::MCP_VIA_LLM_EXTENSION,
        ] {
            if let Some(metadata) = completion
                .extensions
                .as_ref()
                .and_then(|extensions| extensions.get(key))
            {
                body["extensions"][key] = metadata.clone();
            }
        }
    }
    body
}

#[cfg(test)]
#[path = "responses_tests.rs"]
mod route_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn output_reasoning_items_are_anchored_to_what_followed_them() {
        let response = serde_json::json!({"output": [
            {"type": "reasoning", "id": "rs_1", "encrypted_content": "r1"},
            {"type": "function_call", "call_id": "call_1", "name": "f", "arguments": "{}"},
            {"type": "reasoning", "id": "rs_2", "encrypted_content": "r2"},
            {"type": "message", "role": "assistant",
             "content": [{"type": "output_text", "text": "Hi"}, {"type": "output_text", "text": "!"}]},
            {"type": "reasoning", "id": "rs_3", "encrypted_content": "dangling"},
        ]});
        assert_eq!(
            super::output_reasoning_items(&response),
            [
                serde_json::json!({"call_id": "call_1",
                    "item": {"type": "reasoning", "id": "rs_1", "encrypted_content": "r1"}}),
                serde_json::json!({"assistant_text": "Hi!",
                    "item": {"type": "reasoning", "id": "rs_2", "encrypted_content": "r2"}}),
            ]
        );
        assert!(super::output_reasoning_items(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn reasoning_items_sent_again_are_carried_once() {
        let req: super::CreateResponseRequest = serde_json::from_value(serde_json::json!({
            "model": "m",
            "input": [
                {"type": "reasoning", "encrypted_content": "r1"},
                {"type": "function_call", "call_id": "call_1", "name": "f", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "ok"},
            ],
        }))
        .unwrap();
        let stored = serde_json::json!({"call_id": "call_1",
            "item": {"type": "reasoning", "encrypted_content": "r1"}});
        let chat =
            super::build_chat_completion_request(&req, vec![], None, vec![stored.clone()]).unwrap();
        assert_eq!(
            chat.extensions.unwrap()[lr_providers::openai_responses::INPUT_REASONING_EXTENSION],
            serde_json::json!([stored])
        );
    }

    #[test]
    fn the_output_format_is_read_from_text_and_from_response_format() {
        let schema = serde_json::json!({"type": "object"});
        let flat = serde_json::json!({
            "type": "json_schema", "name": "x", "schema": schema, "strict": true});
        let nested = serde_json::json!({
            "type": "json_schema",
            "json_schema": {"name": "x", "schema": schema, "strict": true}});
        let format = |body: serde_json::Value| {
            let mut request = serde_json::json!({"model": "m", "input": "hi"});
            request
                .as_object_mut()
                .unwrap()
                .extend(body.as_object().unwrap().clone());
            let request: super::CreateResponseRequest = serde_json::from_value(request).unwrap();
            super::build_chat_completion_request(&request, vec![], None, vec![])
                .map(|chat| serde_json::to_value(chat.response_format).unwrap())
        };
        for body in [
            serde_json::json!({"text": {"format": flat}}),
            serde_json::json!({"text": {"format": flat, "verbosity": "low"},
                               "response_format": {"type": "text"}}),
            serde_json::json!({"response_format": flat}),
            serde_json::json!({"response_format": nested}),
            serde_json::json!({"text": {"verbosity": "low"}, "response_format": nested}),
        ] {
            assert_eq!(format(body).unwrap(), nested);
        }
        assert!(format(serde_json::json!({"text": {}})).unwrap().is_null());
        let error = format(serde_json::json!({"text": {"format": {"type": "xml"}}})).unwrap_err();
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(error.error.error.param.as_deref(), Some("text.format"));
    }

    #[test]
    fn native_response_stream_keeps_one_opening_and_upstream_sequences() {
        use lr_providers::openai_responses::NATIVE_RESPONSES_SSE_EXT_KEY;

        let mut emitter = ResponsesEmitter::new("resp_local".into(), "model".into(), 100);
        let events = [
            serde_json::json!({"type":"response.created", "sequence_number":0,
                "response":{"id":"resp_upstream", "status":"in_progress", "output":[]}}),
            serde_json::json!({"type":"response.output_text.delta", "sequence_number":3,
                "item_id":"msg_upstream", "output_index":0, "content_index":0, "delta":"hello"}),
            serde_json::json!({"type":"response.completed", "sequence_number":4,
            "response":{"id":"resp_upstream", "status":"completed", "output":[
                {"type":"reasoning", "encrypted_content":"opaque"}
            ]}}),
        ];
        let mut frames = Vec::new();
        for envelope in &events {
            let chunk = lr_providers::CompletionChunk {
                id: "resp_upstream".into(),
                object: "chat.completion.chunk".into(),
                created: 100,
                model: "model".into(),
                // Native opening/metadata chunks can carry no choices.
                choices: vec![],
                extensions: Some(std::collections::HashMap::from([(
                    NATIVE_RESPONSES_SSE_EXT_KEY.to_owned(),
                    envelope.clone(),
                )])),
                usage: None,
                provider: None,
            };
            frames.extend(response_frames_for_chunk(&mut emitter, chunk));
        }
        assert_eq!(frames.len(), events.len());
        assert_eq!(
            frames
                .iter()
                .filter(|f| f.event == "response.created")
                .count(),
            1
        );
        for (frame, original) in frames.iter().zip(events) {
            let mut expected = original;
            if expected.get("response").is_some() {
                expected["response"]["id"] = serde_json::json!("resp_local");
            }
            assert_eq!(frame.data, expected);
        }
        let failed =
            emitter.fail(serde_json::json!({"code":"server_error", "message":"disconnected"}));
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].data["sequence_number"], 5);
    }

    #[test]
    fn response_metadata_reaches_routing_but_control_key_is_consumed_upstream() {
        let req: super::CreateResponseRequest = serde_json::from_value(serde_json::json!({
            "model":"localrouter/auto", "input":"Implement now",
            "metadata":{"localrouter.mode":"plan", "project":"example"}
        }))
        .unwrap();
        let chat = super::build_chat_completion_request(&req, vec![], None, vec![]).unwrap();
        assert_eq!(chat.metadata.as_ref().unwrap()["localrouter.mode"], "plan");
        let provider = crate::routes::pipeline::convert_to_provider_request(&chat).unwrap();
        let forwarded = provider.without_routing_metadata();
        assert!(!forwarded
            .metadata
            .as_ref()
            .unwrap()
            .contains_key("localrouter.mode"));
        assert_eq!(forwarded.metadata.as_ref().unwrap()["project"], "example");
    }

    use super::*;
    use lr_providers::{
        ChatMessage as ProvMsg, ChatMessageContent as ProvContent, CompletionChoice,
        CompletionResponse, TokenUsage as ProvUsage,
    };

    fn make_completion(
        ext_payload: Option<serde_json::Value>,
        content: &str,
    ) -> CompletionResponse {
        let mut completion = CompletionResponse {
            id: "upstream-id".into(),
            object: "chat.completion".into(),
            created: 0,
            provider: "openai".into(),
            model: "gpt-5.4".into(),
            choices: vec![CompletionChoice {
                index: 0,
                message: ProvMsg {
                    annotations: None,
                    role: "assistant".into(),
                    content: ProvContent::Text(content.into()),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                },
                finish_reason: Some("stop".into()),
                logprobs: None,
            }],
            usage: ProvUsage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                prompt_tokens_details: None,
                completion_tokens_details: None,
            },
            system_fingerprint: None,
            service_tier: None,
            extensions: None,
            routellm_win_rate: None,
            request_usage_entries: None,
        };
        if let Some(payload) = ext_payload {
            let mut map = std::collections::HashMap::new();
            map.insert(
                lr_providers::openai_responses::NATIVE_RESPONSES_API_EXT_KEY.to_string(),
                payload,
            );
            completion.extensions = Some(map);
        }
        completion
    }

    #[test]
    fn select_wire_body_prefers_native_when_present() {
        // Native JSON contains a reasoning output item that the
        // ChatCompletion translator drops. We expect it to reach the
        // wire body verbatim, with only the `id` overwritten.
        let native = serde_json::json!({
            "id": "chatgpt-opaque-id",
            "object": "response",
            "output": [
                {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "let me think"}],
                    "encrypted_content": "BASE64-opaque-reasoning"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "answer"}]
                }
            ],
            "status": "completed"
        });
        let completion = make_completion(Some(native.clone()), "answer");

        let wire = select_wire_body(&completion, "resp_lr_123", 42);

        assert_eq!(
            wire["id"].as_str(),
            Some("resp_lr_123"),
            "LocalRouter id must overwrite upstream id"
        );
        // Reasoning output item preserved — this is the whole point.
        assert_eq!(wire["output"][0]["type"].as_str(), Some("reasoning"));
        assert_eq!(
            wire["output"][0]["encrypted_content"].as_str(),
            Some("BASE64-opaque-reasoning")
        );
        // Message item still there after reasoning.
        assert_eq!(wire["output"][1]["type"].as_str(), Some("message"));
    }

    #[test]
    fn select_wire_body_falls_back_to_translator_when_native_missing() {
        // No extension key → use `completion_to_response_object` which
        // synthesizes a Responses-shaped body from the ChatCompletion.
        let completion = make_completion(None, "hello from fallback");

        let wire = select_wire_body(&completion, "resp_lr_fb", 100);

        assert_eq!(wire["id"].as_str(), Some("resp_lr_fb"));
        assert!(
            wire["output"].is_array(),
            "translator always produces an output array: {wire}"
        );
        // Message content must contain the assistant's text.
        let text = wire["output"][0]["content"][0]["text"].as_str().unwrap();
        assert_eq!(text, "hello from fallback");
    }

    #[test]
    fn rewrite_envelope_handles_both_shapes() {
        // Shape 1: event carrying a full response object under
        // `response`. Typical of `response.created` / `completed`.
        let shape1 = serde_json::json!({
            "type": "response.created",
            "response": {
                "id": "chatgpt-opaque-id",
                "status": "in_progress"
            }
        });
        let rewritten = rewrite_envelope_response_id(shape1, "resp_lr_1");
        assert_eq!(rewritten["response"]["id"].as_str(), Some("resp_lr_1"));
        assert_eq!(
            rewritten["response"]["status"].as_str(),
            Some("in_progress")
        );

        // Shape 2: delta event referencing a response by id. Typical
        // of `response.output_text.delta`.
        let shape2 = serde_json::json!({
            "type": "response.output_text.delta",
            "response_id": "chatgpt-opaque-id",
            "delta": "hello"
        });
        let rewritten = rewrite_envelope_response_id(shape2, "resp_lr_2");
        assert_eq!(rewritten["response_id"].as_str(), Some("resp_lr_2"));
        assert_eq!(rewritten["delta"].as_str(), Some("hello"));

        // Envelope with neither field — pass-through untouched.
        let shape_other = serde_json::json!({
            "type": "response.in_progress",
            "foo": "bar"
        });
        let rewritten = rewrite_envelope_response_id(shape_other.clone(), "resp_lr_3");
        assert_eq!(rewritten, shape_other);
    }

    #[test]
    fn select_wire_body_rewrites_id_even_if_upstream_omits_it() {
        // Edge case: upstream JSON object has no `id` key at all.
        // Insertion path still works (serde_json inserts, doesn't
        // require pre-existing key).
        let native = serde_json::json!({
            "object": "response",
            "output": [],
            "status": "completed"
        });
        let completion = make_completion(Some(native), "");

        let wire = select_wire_body(&completion, "resp_lr_new", 0);
        assert_eq!(wire["id"].as_str(), Some("resp_lr_new"));
    }

    #[test]
    fn select_wire_body_handles_corrupt_extension_gracefully() {
        // Defensive: if a future provider stashes something other
        // than a JSON object under NATIVE_RESPONSES_API_EXT_KEY (a
        // string, an array, null, etc.), `select_wire_body` should
        // still return *something* without panicking. The current
        // implementation just passes the value through without the
        // id rewrite — not ideal, but fails open rather than closed.
        for corrupt in [
            serde_json::Value::String("not an object".into()),
            serde_json::Value::Array(vec![]),
            serde_json::Value::Number(serde_json::Number::from(42)),
            serde_json::Value::Bool(true),
            serde_json::Value::Null,
        ] {
            let completion = make_completion(Some(corrupt.clone()), "x");
            // Must not panic.
            let wire = select_wire_body(&completion, "resp_lr_x", 0);
            // For non-objects, the id rewrite is skipped; we just
            // pass through. The response is at least defined.
            assert_eq!(wire, corrupt, "corrupt extension passed through");
        }
    }

    #[test]
    fn rewrite_envelope_handles_non_object() {
        // `rewrite_envelope_response_id` should also degrade
        // gracefully when handed a non-object envelope. (Today the
        // upstream Responses API SSE always sends objects, but
        // future malformed data shouldn't bring down the stream.)
        let envelope = serde_json::Value::String("not an envelope".into());
        let rewritten = rewrite_envelope_response_id(envelope.clone(), "resp_x");
        assert_eq!(rewritten, envelope);
    }
}
