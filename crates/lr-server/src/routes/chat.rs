//! POST /v1/chat/completions endpoint
//!
//! The primary endpoint for conversational AI interactions.

use super::gateway_json::GatewayJson;
use std::time::Instant;

use axum::{
    extract::State,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Extension, Json,
};
use chrono::Utc;
use futures::stream::StreamExt;
use uuid::Uuid;

use super::dispatch::{guardrail_verdict, AbortTaskOnDrop, GuardrailScan, StreamFormat, Turn};
use super::finalize::maybe_repair_json_content;
use super::helpers::get_client_with_strategy;
use super::monitor_helpers::LlmCallGuard;
use super::stream_usage::{finalize_stream, ClientChunks, StreamTracker};
use crate::middleware::client_auth::ClientAuthContext;
use crate::middleware::error::{ApiErrorResponse, ApiResult};
use crate::state::{AppState, AuthContext};
use crate::types::{
    ChatCompletionChoice, ChatCompletionChunk, ChatCompletionChunkChoice, ChatCompletionLogprobs,
    ChatCompletionRequest, ChatCompletionResponse, ChatCompletionTokenLogprob, ChatMessage,
    ChunkDelta, MessageContent, TokenUsage, TopLogprob,
};
use lr_providers::CompletionRequest as ProviderCompletionRequest;

/// POST /v1/chat/completions
/// Send a chat completion request
#[utoipa::path(
    post,
    path = "/v1/chat/completions",
    tag = "chat",
    request_body = ChatCompletionRequest,
    responses(
        (status = 200, description = "Successful response (non-streaming)", body = ChatCompletionResponse),
        (status = 200, description = "Successful response (streaming)", content_type = "text/event-stream"),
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
pub async fn chat_completions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client_auth: Option<Extension<ClientAuthContext>>,
    GatewayJson(request): GatewayJson<ChatCompletionRequest>,
) -> ApiResult<Response> {
    chat_completions_with_endpoint(
        state,
        auth,
        client_auth,
        request,
        "/v1/chat/completions",
        None,
    )
    .await
}

pub(crate) async fn chat_completions_with_endpoint(
    state: AppState,
    auth: AuthContext,
    client_auth: Option<Extension<ClientAuthContext>>,
    request: ChatCompletionRequest,
    endpoint: &'static str,
    monitor_request: Option<serde_json::Value>,
) -> ApiResult<Response> {
    // Emit LLM request event to trigger tray icon indicator
    state.emit_event("llm-request", "chat");

    // Generate session ID for correlating monitor events
    let session_id = super::monitor_helpers::new_request_session();

    // Emit monitor event for traffic inspection
    let request_json =
        monitor_request.unwrap_or_else(|| serde_json::to_value(&request).unwrap_or_default());
    let mut llm_guard = super::monitor_helpers::emit_llm_call(
        &state,
        client_auth.as_ref(),
        Some(&session_id),
        endpoint,
        &request.model,
        request.stream,
        &request_json,
    );

    // Record client activity for connection graph
    state.record_client_activity(&auth.api_key_id);

    // Canonical pre-LLM pipeline: validate → access checks → rate
    // limits → secret scan → guardrails (parallel) → compression +
    // Decision routing (parallel) → convert. All 7 stages live in
    // `routes/pipeline.rs::run_turn_pipeline` now; /v1/responses
    // drives the same entry point with different `PipelineCaps`.
    let turn = super::pipeline::run_turn_pipeline(
        &state,
        &auth,
        client_auth.as_ref(),
        request,
        &mut llm_guard,
        endpoint,
        session_id.clone(),
        super::pipeline::PipelineCaps::chat(),
    )
    .await?;
    let super::pipeline::TurnContext {
        chat_req,
        provider_request,
        session_id,
        endpoint,
        compression_tokens_saved,
        guardrail_handle,
        is_duplicate,
    } = turn;
    // Keep the original names for the rest of this handler.
    let request = chat_req;

    // Log request summary with all active features
    {
        let client_id_short = &auth.api_key_id[..8.min(auth.api_key_id.len())];
        let guardrails_active = guardrail_handle.is_some();
        let compression_active = compression_tokens_saved > 0;
        let routing_active = provider_request.pre_computed_routing.is_some();
        let routing_route = provider_request
            .pre_computed_routing
            .as_ref()
            .map(|r| r.route.as_str());
        let is_mcp_via_llm = client_auth
            .as_ref()
            .and_then(|ext| state.client_manager.get_client(&ext.0.client_id))
            .is_some_and(|c| c.is_mcp_via_llm());

        tracing::info!(
            "LLM request: client={}, model={}, stream={}, guardrails={}, compression={}{}, decision_routing={}{}, mcp_via_llm={}",
            client_id_short,
            request.model,
            request.stream,
            guardrails_active,
            compression_active,
            if compression_active { format!(" (saved {} tokens)", compression_tokens_saved) } else { String::new() },
            routing_active,
            routing_route.map(|t| format!(" ({})", t)).unwrap_or_default(),
            is_mcp_via_llm,
        );
    }

    // MCP via LLM: intercept after compression + Decision routing are applied.
    // Guardrails run in parallel with the LLM call when possible; the orchestrator
    // awaits the guardrail gate before executing tools or returning a response.
    if let Ok((ref client, _)) = get_client_with_strategy(&state, &auth.api_key_id) {
        // A duplicate hop is forwarded as-is: the first hop already ran
        // the orchestrator (tool injection, agentic loop) for it.
        if client.is_mcp_via_llm()
            && !is_duplicate
            && !lr_providers::replay::tools_disabled(request.extensions.as_ref())
        {
            return handle_mcp_via_llm(
                state,
                auth,
                client_auth,
                request,
                provider_request,
                guardrail_handle,
                compression_tokens_saved,
                llm_guard,
                session_id,
                endpoint,
            )
            .await;
        }
    }

    // Emit transformed request event if any transformations were applied
    {
        let mut transformations = Vec::new();
        if compression_tokens_saved > 0 {
            transformations.push(format!(
                "compression (-{} tokens)",
                compression_tokens_saved
            ));
        }
        if provider_request.pre_computed_routing.is_some() {
            let tier = provider_request
                .pre_computed_routing
                .as_ref()
                .map(|r| r.route.as_str())
                .unwrap_or("unknown");
            transformations.push(format!("decision_routing ({})", tier));
        }
        if !transformations.is_empty() {
            let req_json = serde_json::to_value(&request).unwrap_or_default();
            super::monitor_helpers::update_llm_call_transformed(
                &state,
                llm_guard.event_id(),
                &req_json,
                transformations,
            );
        }
    }

    let turn = Turn::new(state, auth, client_auth, request, compression_tokens_saved);
    if turn.chat_req.stream {
        handle_streaming(turn, provider_request, guardrail_handle, llm_guard).await
    } else {
        handle_non_streaming(turn, provider_request, guardrail_handle, llm_guard).await
    }
}

/// Handle MCP via LLM mode: intercept the request and run the agentic orchestrator.
///
/// MCP tools are transparently injected into the LLM request, tool calls are
/// executed server-side, and the conversation loops until the LLM produces a
/// final response. The client speaks only the OpenAI protocol.
///
/// Called after compression and Decision routing are already applied to the request/provider_request.
/// A guardrail scan still in flight (`guardrail_handle`) runs beside the LLM call; the
/// orchestrator awaits its verdict before executing any tools or returning a response.
#[allow(clippy::too_many_arguments)]
async fn handle_mcp_via_llm(
    state: AppState,
    auth: AuthContext,
    client_auth: Option<Extension<ClientAuthContext>>,
    mut request: ChatCompletionRequest,
    mut provider_request: ProviderCompletionRequest,
    guardrail_handle: Option<GuardrailScan>,
    _compression_tokens_saved: u64,
    mut llm_guard: LlmCallGuard,
    session_id: String,
    endpoint: &'static str,
) -> ApiResult<Response> {
    // The guard completes the request's monitor event as Error if anything
    // below fails before the orchestrator owns the event.
    let llm_event_id = llm_guard.event_id().to_string();
    // The orchestrator awaits this gate after the LLM call returns.
    let guardrail_gate = guardrail_handle.map(|handle| {
        let state = state.clone();
        let client_auth = client_auth.clone();
        let request = request.clone();
        let llm_event_id = llm_event_id.clone();
        // Aborted (with any approval popup it raised) if the turn ends
        // before awaiting it.
        lr_mcp_via_llm::GuardrailGate::new(lr_types::spawn_traced(async move {
            // The scan goes with the gate.
            let _abort_scan = AbortTaskOnDrop(handle.abort_handle());
            guardrail_verdict(
                &state,
                client_auth.as_ref(),
                &request,
                handle.await,
                &llm_event_id,
            )
            .await
            .map_err(|e| e.error.error.message)
        }))
    });

    let generation_id = format!("gen-{}", Uuid::new_v4());
    let started_at = Instant::now();
    let created_at = Utc::now();

    // Get the client and strategy
    let (client, mcp_via_llm_strategy) = get_client_with_strategy(&state, &auth.api_key_id)
        .map_err(|_| {
            llm_guard.capture_err(ApiErrorResponse::internal_error("Client lookup failed"))
        })?;

    // Compute allowed MCP servers respecting client's mcp_permissions
    let allowed_servers = client
        .mcp_permissions
        .allowed_server_ids(&state.config_manager.get().mcp_servers);

    // Model firewall with the augmented request (MCP tools visible in the popup)
    super::pipeline::check_mcp_via_llm_model_firewall(
        &state,
        client_auth.as_ref().map(|e| &e.0),
        &client,
        &mcp_via_llm_strategy,
        &allowed_servers,
        &mut request,
        &mut provider_request,
        &session_id,
    )
    .await
    .map_err(|e| llm_guard.capture_err(e))?;
    let turn_options = lr_mcp_via_llm::TurnOptions {
        monitor_endpoint: Some(endpoint.to_string()),
        ..Default::default()
    };

    // Streaming: use multi-segment streaming orchestrator
    if request.stream {
        let model = provider_request.model.clone();
        let prompt_estimate = lr_providers::usage_estimate::prompt_tokens(
            &provider_request.messages,
            provider_request.tools.as_deref(),
        );
        let include_usage = request
            .stream_options
            .as_ref()
            .is_some_and(|o| o.include_usage);

        let chunk_stream = state
            .mcp_via_llm_manager
            .handle_streaming_request(
                state.mcp_gateway.clone(),
                state.router.clone(),
                &client,
                provider_request,
                allowed_servers,
                guardrail_gate,
                Some(llm_event_id.clone()),
                Some(session_id.clone()),
                turn_options,
            )
            .await
            .map_err(|e| llm_guard.capture_err(ApiErrorResponse::from(e)))?;
        // From here the orchestrator completes the event, call by call.
        let llm_event_id = llm_guard.into_event_id();
        let state_for_errors = state.clone();
        let event_for_errors = llm_event_id.clone();

        // Track what the stream produced; finalize once it ends (or the
        // client disconnects and the sender is dropped with the stream)
        use parking_lot::Mutex;
        use std::sync::Arc;
        let tracker = Arc::new(Mutex::new(StreamTracker::for_messages(&request.messages)));
        let (completion_tx, completion_rx) = tokio::sync::oneshot::channel::<()>();
        let completion_tx = Arc::new(Mutex::new(Some(completion_tx)));

        // The chunks on their way to the client, and how they are written
        let outgoing = Arc::new(Mutex::new((
            ClientChunks::new(include_usage),
            ChatFormat {
                id: generation_id.clone(),
                created: created_at.timestamp(),
                model: model.clone(),
                repair: super::finalize::StreamingRepair::for_request(
                    &state,
                    &auth,
                    &request,
                    &llm_event_id,
                ),
            },
        )));
        let outgoing_end = outgoing.clone();

        let tracker_map = tracker.clone();
        let tracker_end = tracker.clone();

        // Clones for generation tracking after stream completes
        let state_clone = state.clone();
        let auth_clone = auth.clone();
        let gen_id_clone = generation_id.clone();
        let model_clone = model.clone();
        let created_at_clone = created_at;
        let request_user = request.user.clone();
        let compression_tokens_saved = _compression_tokens_saved;

        // Map provider chunks to SSE events, then append [DONE] sentinel
        let data_stream = chunk_stream.flat_map(move |chunk_result| {
            let mut outgoing = outgoing.lock();
            let (chunks, format) = &mut *outgoing;
            let events: Vec<Result<Event, std::convert::Infallible>> = match chunk_result {
                Ok(chunk) => {
                    tracker_map.lock().observe(&chunk);
                    chunks
                        .push(chunk)
                        .map(|chunk| Ok(format.chunk(chunk)))
                        .collect()
                }
                Err(e) => {
                    let (failure, body) = super::monitor_helpers::classified_stream_failure(e);
                    super::monitor_helpers::mark_llm_call_failed(
                        &state_for_errors,
                        &event_for_errors,
                        &failure.message,
                    );
                    tracker_map.lock().fail(failure);
                    chunks
                        .release()
                        .map(|chunk| format.chunk(chunk))
                        .into_iter()
                        .chain([Event::default().data(body.to_string())])
                        .map(Ok)
                        .collect()
                }
            };
            futures::stream::iter(events)
        });

        // Record generation details after stream completes.
        //
        // Note: `skip_monitor_completion: true` on `FinalizeInputs`
        // tells the shared helper to skip `complete_llm_call` +
        // `update_llm_call_response_body` — the MCP-via-LLM
        // orchestrator (orchestrator_stream.rs) completes those
        // per-iteration with full tool-call metadata, and
        // overwriting them here with a text-only view would lose
        // fidelity. All other telemetry (cost / metrics / tray /
        // access log / `metrics-updated` event / generation
        // tracker) still fires.
        // The request's admission handoff lives until the metrics row is in.
        lr_types::spawn_traced(lr_router::AdmissionHandoff::hold_current(async move {
            let _ = completion_rx.await;
            let tracked = std::mem::take(&mut *tracker.lock());
            finalize_stream(
                super::finalize::FinalizeInputs {
                    state: &state_clone,
                    auth: &auth_clone,
                    llm_event_id: &llm_event_id,
                    generation_id: &gen_id_clone,
                    started_at,
                    created_at: created_at_clone,
                    prompt_tokens: 0, // from the stream
                    compression_tokens_saved,
                    routing_metadata: None,
                    user: request_user,
                    streamed: true,
                    skip_monitor_completion: true,
                    failure: None, // from the stream
                },
                &model_clone,
                &tracked,
                prompt_estimate,
            )
            .await;
        }));

        // End of stream: the finish chunk, an optional usage chunk, then the
        // [DONE] sentinel (required by the OpenAI streaming protocol)
        let sse_stream = data_stream.chain(futures::stream::iter(std::iter::once(()).flat_map(
            move |_| {
                let mut outgoing = outgoing_end.lock();
                let (chunks, format) = &mut *outgoing;
                let tracked = tracker_end.lock();
                let mut tail = Vec::new();
                if let Some(chunk) = chunks.finish(&tracked) {
                    tail.push(Ok(format.chunk(chunk)));
                }
                if include_usage {
                    tail.push(Ok(format.usage(&tracked, prompt_estimate)));
                }
                tail.push(Ok(Event::default().data("[DONE]")));
                if let Some(tx) = completion_tx.lock().take() {
                    let _ = tx.send(());
                }
                tail
            },
        )));

        return Ok(Sse::new(sse_stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }

    // Non-streaming: run the agentic orchestrator. Chat completions
    // don't supply a deterministic session key — the orchestrator
    // falls back to hash-based matching.
    let response = state
        .mcp_via_llm_manager
        .handle_request(
            state.mcp_gateway.clone(),
            &state.router,
            &client,
            provider_request,
            allowed_servers,
            guardrail_gate,
            Some(llm_event_id.clone()),
            Some(session_id.clone()),
            turn_options,
        )
        .await
        .map_err(|e| llm_guard.capture_err(ApiErrorResponse::from(e)))?;

    // Cost, metrics (which also feed the tray), access log and the monitor
    // completion, as for every other non-streaming turn.
    let finalize_inputs = super::finalize::FinalizeInputs {
        state: &state,
        auth: &auth,
        llm_event_id: &llm_event_id,
        generation_id: &generation_id,
        started_at,
        created_at,
        prompt_tokens: response.usage.prompt_tokens,
        compression_tokens_saved: _compression_tokens_saved,
        routing_metadata: None,
        user: request.user.clone(),
        streamed: false,
        skip_monitor_completion: false,
        failure: None,
    };
    let metrics = super::finalize::finalize_metrics_and_monitor(&finalize_inputs, &response).await;

    // Convert provider response to server response
    let api_response = ChatCompletionResponse {
        id: generation_id.clone(),
        object: "chat.completion".to_string(),
        created: created_at.timestamp(),
        model: response.model.clone(),
        choices: response
            .choices
            .iter()
            .map(|choice| {
                let tool_calls = choice.message.tool_calls.as_ref().map(|provider_tools| {
                    provider_tools
                        .iter()
                        .map(|tool_call| crate::types::ToolCall {
                            id: tool_call.id.clone(),
                            tool_type: tool_call.tool_type.clone(),
                            function: crate::types::FunctionCall {
                                name: tool_call.function.name.clone(),
                                arguments: tool_call.function.arguments.clone(),
                            },
                        })
                        .collect()
                });

                let content = match &choice.message.content {
                    lr_providers::ChatMessageContent::Text(t) if t.is_empty() => None,
                    lr_providers::ChatMessageContent::Text(t) => {
                        Some(MessageContent::Text(t.clone()))
                    }
                    lr_providers::ChatMessageContent::Parts(parts) => {
                        let server_parts: Vec<crate::types::ContentPart> = parts
                            .iter()
                            .map(|part| match part {
                                lr_providers::ContentPart::File { file } => {
                                    crate::types::ContentPart::File { file: file.clone() }
                                }
                                lr_providers::ContentPart::Text { text } => {
                                    crate::types::ContentPart::Text { text: text.clone() }
                                }
                                lr_providers::ContentPart::ImageUrl { image_url } => {
                                    crate::types::ContentPart::ImageUrl {
                                        image_url: crate::types::ImageUrl {
                                            url: image_url.url.clone(),
                                            detail: image_url.detail.clone(),
                                        },
                                    }
                                }
                            })
                            .collect();
                        Some(MessageContent::Parts(server_parts))
                    }
                };

                ChatCompletionChoice {
                    index: choice.index,
                    message: ChatMessage {
                        annotations: choice.message.annotations.clone(),
                        role: choice.message.role.clone(),
                        content,
                        name: choice.message.name.clone(),
                        tool_calls,
                        tool_call_id: choice.message.tool_call_id.clone(),
                        reasoning_content: choice.message.reasoning_content.clone(),
                    },
                    finish_reason: choice.finish_reason.clone(),
                    logprobs: None,
                }
            })
            .collect(),
        usage: TokenUsage {
            prompt_tokens: response.usage.prompt_tokens,
            completion_tokens: response.usage.completion_tokens,
            total_tokens: response.usage.total_tokens,
            prompt_tokens_details: response.usage.prompt_tokens_details.clone(),
            completion_tokens_details: response.usage.completion_tokens_details.clone(),
        },
        system_fingerprint: response.system_fingerprint.clone(),
        service_tier: response.service_tier.clone(),
        extensions: response.extensions.clone(),
        request_usage_entries: response.request_usage_entries.as_ref().map(|entries| {
            entries
                .iter()
                .map(|e| TokenUsage {
                    prompt_tokens: e.prompt_tokens,
                    completion_tokens: e.completion_tokens,
                    total_tokens: e.total_tokens,
                    prompt_tokens_details: e.prompt_tokens_details.clone(),
                    completion_tokens_details: e.completion_tokens_details.clone(),
                })
                .collect()
        }),
    };

    // Response body on the monitor event, and the generation record.
    super::finalize::update_response_body_and_record_generation(
        &finalize_inputs,
        &response,
        &metrics,
        &serde_json::to_value(&api_response).unwrap_or_default(),
        api_response
            .choices
            .first()
            .and_then(|c| c.finish_reason.clone()),
        api_response.usage.clone(),
    );
    // Completed above by the finalize helpers.
    let _ = llm_guard.into_event_id();

    Ok(Json(api_response).into_response())
}

/// Check if a free-tier fallback should be allowed, denied, or needs approval.
/// Returns Ok(()) if the request should proceed with paid models.
pub(crate) async fn check_free_tier_fallback(
    state: &AppState,
    client_id: &str,
    exhausted_models: &[(String, String)],
    _retry_after_secs: u64,
) -> ApiResult<()> {
    use lr_mcp::gateway::access_control::{
        check_needs_approval, FirewallCheckContext, FirewallCheckResult,
    };
    use lr_mcp::gateway::firewall::FirewallApprovalAction;

    // Look up strategy to get fallback_mode
    let (_client, strategy) = super::helpers::get_client_with_strategy(state, client_id)
        .map_err(|_| ApiErrorResponse::rate_limited("Free tier exhausted"))?;

    let has_time_based = state
        .free_tier_approval_tracker
        .has_valid_approval(client_id);

    let ctx = FirewallCheckContext::FreeTierFallback {
        fallback_mode: &strategy.free_tier_fallback,
        has_time_based_approval: has_time_based,
    };

    match check_needs_approval(&ctx) {
        FirewallCheckResult::Allow => Ok(()),
        FirewallCheckResult::Deny => Err(ApiErrorResponse::payment_required(
            "Free tier exhausted. Paid fallback is disabled.",
        )),
        FirewallCheckResult::Ask => {
            // Build exhausted summary for popup
            let summary = exhausted_models
                .iter()
                .map(|(p, m)| format!("{}/{}", p, m))
                .collect::<Vec<_>>()
                .join(", ");

            let client_name = state
                .client_manager
                .get_client(client_id)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| client_id.to_string());

            // Get the firewall manager from the MCP gateway
            let firewall_manager = &state.mcp_gateway.firewall_manager;

            let response = firewall_manager
                .request_free_tier_fallback_approval(client_id.to_string(), client_name, summary)
                .await
                .map_err(|e| {
                    ApiErrorResponse::internal_error(format!(
                        "Failed to request free-tier fallback approval: {}",
                        e
                    ))
                })?;

            match response.action {
                FirewallApprovalAction::AllowOnce | FirewallApprovalAction::AllowSession => Ok(()),
                FirewallApprovalAction::Allow1Minute => {
                    state
                        .free_tier_approval_tracker
                        .add_1_minute_approval(client_id);
                    Ok(())
                }
                FirewallApprovalAction::Allow1Hour => {
                    state
                        .free_tier_approval_tracker
                        .add_1_hour_approval(client_id);
                    Ok(())
                }
                FirewallApprovalAction::AllowPermanent => {
                    // Config update (free_tier_fallback = Allow) is handled by
                    // submit_firewall_approval; just allow this request through
                    Ok(())
                }
                _ => Err(ApiErrorResponse::payment_required(
                    "Free tier exhausted. Paid fallback denied by user.",
                )),
            }
        }
    }
}

/// Answer a chat completion in one piece. A guardrail `scan` still in flight
/// runs beside the LLM call; the answer waits for its verdict.
pub(crate) async fn handle_non_streaming(
    turn: Turn,
    provider_request: ProviderCompletionRequest,
    scan: Option<GuardrailScan>,
    mut guard: LlmCallGuard,
) -> ApiResult<Response> {
    let (mut response, routing_metadata) =
        turn.complete(provider_request, scan, &mut guard).await?;
    let Turn {
        state,
        auth,
        chat_req: request,
        ..
    } = &turn;
    state
        .router
        .commit_chat_cache(&auth.api_key_id, &mut response);
    let prompt_tokens = super::dispatch::prompt_tokens(&response, &request.messages);

    // Shared finalize: cost, metrics, tray graph, access log,
    // `metrics-updated` tray event, `update_llm_call_routing` +
    // `complete_llm_call`. Lives in `routes/finalize.rs` so the three
    // LLM endpoints (`/v1/chat/completions`, `/v1/responses`,
    // `/v1/completions`) emit identical telemetry.
    let finalize_inputs = super::finalize::FinalizeInputs {
        routing_metadata: routing_metadata.as_ref(),
        ..turn.finalize_inputs(guard.event_id(), prompt_tokens, false)
    };
    let metrics = super::finalize::finalize_metrics_and_monitor(&finalize_inputs, &response).await;

    // Note: Router already records usage for rate limiting, so we don't need to do it here

    // Convert provider response to API response.
    //
    // We borrow `response` rather than consuming it because the
    // shared finalize tail below still needs it for generation-row
    // metadata (provider / model / usage). Cloning the choices vec
    // is cheap — the heavy fields (content, tool_calls) are typically
    // a few KB each.
    let api_response = ChatCompletionResponse {
        id: turn.generation_id.clone(),
        object: "chat.completion".to_string(),
        created: turn.created_at.timestamp(),
        model: response.model.clone(),
        choices: response
            .choices
            .clone()
            .into_iter()
            .map(|choice| {
                // Convert provider message content to server message content
                let content = match choice.message.content {
                    lr_providers::ChatMessageContent::Text(text) => {
                        if text.is_empty() && choice.message.tool_calls.is_some() {
                            // If content is empty and we have tool calls, content can be None
                            None
                        } else {
                            // Apply JSON repair if enabled and response_format is JSON
                            let text = maybe_repair_json_content(
                                text,
                                request,
                                state,
                                auth,
                                guard.event_id(),
                            );
                            Some(MessageContent::Text(text))
                        }
                    }
                    lr_providers::ChatMessageContent::Parts(parts) => {
                        // Convert provider parts to server parts
                        let server_parts: Vec<crate::types::ContentPart> = parts
                            .into_iter()
                            .map(|part| match part {
                                lr_providers::ContentPart::File { file } => {
                                    crate::types::ContentPart::File { file }
                                }
                                lr_providers::ContentPart::Text { text } => {
                                    crate::types::ContentPart::Text { text }
                                }
                                lr_providers::ContentPart::ImageUrl { image_url } => {
                                    crate::types::ContentPart::ImageUrl {
                                        image_url: crate::types::ImageUrl {
                                            url: image_url.url,
                                            detail: image_url.detail,
                                        },
                                    }
                                }
                            })
                            .collect();
                        Some(MessageContent::Parts(server_parts))
                    }
                };

                // Convert provider tool_calls to server tool_calls
                let tool_calls = choice.message.tool_calls.map(|provider_tools| {
                    provider_tools
                        .into_iter()
                        .map(|tool_call| crate::types::ToolCall {
                            id: tool_call.id,
                            tool_type: tool_call.tool_type,
                            function: crate::types::FunctionCall {
                                name: tool_call.function.name,
                                arguments: tool_call.function.arguments,
                            },
                        })
                        .collect()
                });

                ChatCompletionChoice {
                    index: choice.index,
                    message: ChatMessage {
                        annotations: choice.message.annotations,
                        role: choice.message.role,
                        content,
                        name: choice.message.name,
                        tool_calls,
                        tool_call_id: choice.message.tool_call_id,
                        reasoning_content: choice.message.reasoning_content,
                    },
                    finish_reason: choice.finish_reason,
                    logprobs: choice
                        .logprobs
                        .map(|provider_logprobs| ChatCompletionLogprobs {
                            content: provider_logprobs.content.map(|tokens| {
                                tokens
                                    .into_iter()
                                    .map(|token| ChatCompletionTokenLogprob {
                                        token: token.token,
                                        logprob: token.logprob,
                                        bytes: token.bytes,
                                        top_logprobs: token
                                            .top_logprobs
                                            .into_iter()
                                            .map(|top| TopLogprob {
                                                token: top.token,
                                                logprob: top.logprob,
                                                bytes: top.bytes,
                                            })
                                            .collect(),
                                    })
                                    .collect()
                            }),
                        }),
                }
            })
            .collect(),
        usage: TokenUsage {
            prompt_tokens,
            completion_tokens: response.usage.completion_tokens,
            total_tokens: prompt_tokens + response.usage.completion_tokens,
            prompt_tokens_details: response.usage.prompt_tokens_details.clone(),
            completion_tokens_details: response.usage.completion_tokens_details.clone(),
        },
        system_fingerprint: response.system_fingerprint.clone(),
        service_tier: response.service_tier.clone(),
        extensions: response.extensions.clone(),
        request_usage_entries: response.request_usage_entries.as_ref().map(|entries| {
            entries
                .iter()
                .map(|e| TokenUsage {
                    prompt_tokens: e.prompt_tokens,
                    completion_tokens: e.completion_tokens,
                    total_tokens: e.total_tokens,
                    prompt_tokens_details: e.prompt_tokens_details.clone(),
                    completion_tokens_details: e.completion_tokens_details.clone(),
                })
                .collect()
        }),
    };

    // Shared finalize tail: stash the wire-format body on the
    // `LlmCall` monitor event and record a `GenerationDetails` row
    // with pricing-derived cost breakdown.
    let wire_body = serde_json::to_value(&api_response).unwrap_or(serde_json::Value::Null);
    let finish_reason = api_response
        .choices
        .first()
        .and_then(|c| c.finish_reason.clone());
    super::finalize::update_response_body_and_record_generation(
        &finalize_inputs,
        &response,
        &metrics,
        &wire_body,
        finish_reason,
        api_response.usage.clone(),
    );
    // Completed above by the finalize helpers.
    let _ = guard.into_event_id();

    Ok(Json(api_response).into_response())
}

/// `chat.completion.chunk` events.
struct ChatFormat {
    id: String,
    created: i64,
    /// The requested model
    model: String,
    /// Streaming JSON repair, if enabled and `response_format` is JSON
    repair: Option<super::finalize::StreamingRepair>,
}

impl ChatFormat {
    fn event(&self, chunk: ChatCompletionChunk) -> Event {
        Event::default().data(serde_json::to_string(&chunk).unwrap_or_default())
    }
}

impl StreamFormat for ChatFormat {
    fn chunk(&mut self, chunk: lr_providers::CompletionChunk) -> Event {
        let mut choices: Vec<ChatCompletionChunkChoice> = chunk
            .choices
            .into_iter()
            .map(|choice| {
                let tool_calls = choice.delta.tool_calls.map(|deltas| {
                    deltas
                        .into_iter()
                        .map(|delta| crate::types::ToolCallDelta {
                            index: delta.index,
                            id: delta.id,
                            tool_type: delta.tool_type,
                            function: delta.function.map(|f| crate::types::FunctionCallDelta {
                                name: f.name,
                                arguments: f.arguments,
                            }),
                        })
                        .collect()
                });
                ChatCompletionChunkChoice {
                    index: choice.index,
                    delta: ChunkDelta {
                        annotations: choice.delta.annotations,
                        role: choice.delta.role,
                        content: choice.delta.content,
                        tool_calls,
                        reasoning_content: choice.delta.reasoning_content,
                    },
                    finish_reason: choice.finish_reason,
                }
            })
            .collect();
        if let Some(repair) = &mut self.repair {
            repair.apply(&mut choices);
        }
        self.event(ChatCompletionChunk {
            extensions: chunk.extensions,
            id: self.id.clone(),
            object: "chat.completion.chunk".to_string(),
            created: self.created,
            model: chunk.model,
            choices,
            usage: None,
            system_fingerprint: None,
            service_tier: None,
            request_usage_entries: None,
        })
    }

    /// The chunk OpenAI sends before `[DONE]` when the client set
    /// `stream_options.include_usage`: empty `choices`, the request's usage.
    fn usage(&mut self, tracked: &StreamTracker, prompt_estimate: u64) -> Event {
        self.event(ChatCompletionChunk {
            extensions: tracked.response_extensions(),
            id: self.id.clone(),
            object: "chat.completion.chunk".to_string(),
            created: self.created,
            model: tracked.model(&self.model),
            choices: Vec::new(),
            usage: Some(tracked.client_usage(prompt_estimate)),
            system_fingerprint: None,
            service_tier: None,
            request_usage_entries: None,
        })
    }
}

/// Stream a chat completion. A guardrail `scan` still in flight runs beside
/// the LLM call; the client sees nothing before its verdict.
async fn handle_streaming(
    turn: Turn,
    provider_request: ProviderCompletionRequest,
    scan: Option<GuardrailScan>,
    mut guard: LlmCallGuard,
) -> ApiResult<Response> {
    let model = provider_request.model.clone();
    let prompt_estimate = lr_providers::usage_estimate::prompt_tokens(
        &provider_request.messages,
        provider_request.tools.as_deref(),
    );
    let include_usage = turn
        .chat_req
        .stream_options
        .as_ref()
        .is_some_and(|o| o.include_usage);
    let (upstream, _) = turn.open_stream(provider_request, &mut guard).await?;
    let format = ChatFormat {
        id: turn.generation_id.clone(),
        created: turn.created_at.timestamp(),
        model: model.clone(),
        repair: super::finalize::StreamingRepair::for_request(
            &turn.state,
            &turn.auth,
            &turn.chat_req,
            guard.event_id(),
        ),
    };
    Ok(super::dispatch::stream_response(
        turn,
        model,
        prompt_estimate,
        upstream,
        scan,
        guard,
        format,
        include_usage,
    ))
}

// `maybe_repair_json_content` and `estimate_token_count` live in
// `super::finalize` now — imported at the top of this file.

#[cfg(test)]
mod tests {
    use super::super::finalize::estimate_token_count;
    use super::*;
    use crate::types::ResponseFormat;
    use serde_json::json;

    #[test]
    fn test_validate_request_basic() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_request_empty_model() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_request_empty_messages() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_temperature_valid() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: Some(0.7),
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_temperature_invalid_high() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: Some(2.5),
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_top_k_valid() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: Some(40),
            seed: None,
            repetition_penalty: None,
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_top_k_invalid_zero() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: Some(0),
            seed: None,
            repetition_penalty: None,
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_repetition_penalty_valid() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: Some(1.1),
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_repetition_penalty_invalid() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: Some(2.5),
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_response_format_json_object_valid() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: Some(ResponseFormat::JsonObject {
                r#type: "json_object".to_string(),
            }),
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_response_format_json_object_invalid_type() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: Some(ResponseFormat::JsonObject {
                r#type: "invalid_type".to_string(),
            }),
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_response_format_json_schema_valid() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: Some(ResponseFormat::JsonSchema {
                r#type: "json_schema".to_string(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"}
                    }
                }),
            }),
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_response_format_json_schema_invalid_schema() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            response_format: Some(ResponseFormat::JsonSchema {
                r#type: "json_schema".to_string(),
                schema: json!("not an object"),
            }),
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        assert!(crate::routes::pipeline::validate_request(&request).is_err());
    }

    #[test]
    fn test_convert_to_provider_request_with_extended_params() {
        let request = ChatCompletionRequest {
            max_tool_calls: None,
            model: "gpt-4".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            }],
            temperature: Some(0.7),
            max_tokens: Some(100),
            stream: false,
            stream_options: None,
            top_p: Some(0.9),
            frequency_penalty: Some(0.5),
            presence_penalty: Some(0.3),
            stop: None,
            top_k: Some(40),
            seed: Some(12345),
            repetition_penalty: Some(1.1),
            response_format: None,
            tools: None,
            tool_choice: None,
            extensions: None,
            user: None,
            max_completion_tokens: None,
            n: None,
            logprobs: None,
            top_logprobs: None,
            parallel_tool_calls: None,
            logit_bias: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
        };

        let result = crate::routes::pipeline::convert_to_provider_request(&request);
        assert!(result.is_ok());

        let provider_request = result.unwrap();
        assert_eq!(provider_request.model, "gpt-4");
        assert_eq!(provider_request.temperature, Some(0.7));
        assert_eq!(provider_request.top_k, Some(40));
        assert_eq!(provider_request.seed, Some(12345));
        assert_eq!(provider_request.repetition_penalty, Some(1.1));
    }

    #[test]
    fn test_estimate_token_count() {
        let messages = vec![
            ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(MessageContent::Text("Hello, how are you?".to_string())), // ~20 chars = 5 tokens
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
            ChatMessage {
                annotations: None,
                role: "assistant".to_string(),
                content: Some(MessageContent::Text("I'm doing well!".to_string())), // ~15 chars = 3-4 tokens
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
        ];

        let count = estimate_token_count(&messages);
        assert!(count > 0);
        assert!(count < 100); // Should be reasonable
    }
}
