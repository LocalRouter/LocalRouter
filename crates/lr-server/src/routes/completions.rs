//! POST /v1/completions endpoint
//!
//! Legacy text completion endpoint (converts to chat format internally).

use super::gateway_json::GatewayJson;
use axum::{
    extract::State,
    response::{sse::Event, IntoResponse, Response},
    Extension, Json,
};

use super::dispatch::{GuardrailScan, StreamFormat, Turn};
use super::monitor_helpers::LlmCallGuard;
use super::stream_usage::StreamTracker;
use crate::middleware::client_auth::ClientAuthContext;
use crate::middleware::error::ApiResult;
use crate::state::{AppState, AuthContext};
use crate::types::{
    CompletionChoice, CompletionChunk, CompletionChunkChoice, CompletionRequest,
    CompletionResponse, PromptInput, TokenUsage,
};
use lr_providers::CompletionRequest as ProviderCompletionRequest;

#[cfg(test)]
use crate::middleware::error::ApiErrorResponse;
#[cfg(test)]
use lr_providers::{ChatMessage as ProviderChatMessage, ChatMessageContent};

/// POST /v1/completions
/// Legacy completion endpoint - converts prompt to chat format
/// Supports both streaming and non-streaming responses
#[utoipa::path(
    post,
    path = "/v1/completions",
    tag = "completions",
    request_body = CompletionRequest,
    responses(
        (status = 200, description = "Successful response (non-streaming)", body = CompletionResponse),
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
pub async fn completions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client_auth: Option<Extension<ClientAuthContext>>,
    GatewayJson(request): GatewayJson<CompletionRequest>,
) -> ApiResult<Response> {
    // Emit LLM request event to trigger tray icon indicator
    state.emit_event("llm-request", "completion");

    // Generate session ID for correlated monitor events
    let session_id = super::monitor_helpers::new_request_session();

    // Emit monitor event for traffic inspection
    let request_json = serde_json::to_value(&request).unwrap_or_default();
    let mut llm_guard = super::monitor_helpers::emit_llm_call(
        &state,
        client_auth.as_ref(),
        Some(&session_id),
        "/v1/completions",
        &request.model,
        request.stream,
        &request_json,
    );

    // Record client activity for connection graph
    state.record_client_activity(&auth.api_key_id);

    // Enforce client mode: block MCP-only clients from LLM endpoints
    super::access::client_llm_access(&state, &auth.api_key_id)
        .map_err(|e| llm_guard.capture_err(e))?;

    // Run the shared pipeline (validate → access checks → rate
    // limits → secret scan → guardrails → compression → decision routing →
    // convert). Legacy `/v1/completions` inherits the same feature
    // set as `/v1/chat/completions` by routing through the canonical
    // entry point with a `CompletionRequest → ChatCompletionRequest`
    // adapter.
    let chat_req =
        legacy_to_chat_completion_request(&request).map_err(|e| llm_guard.capture_err(e))?;
    let turn = super::pipeline::run_turn_pipeline(
        &state,
        &auth,
        client_auth.as_ref(),
        chat_req,
        &mut llm_guard,
        "/v1/completions",
        session_id,
        super::pipeline::PipelineCaps::completions(),
    )
    .await?;
    let super::pipeline::TurnContext {
        chat_req,
        provider_request,
        guardrail_handle,
        compression_tokens_saved,
        ..
    } = turn;

    // Log request summary
    {
        let client_id_short = &auth.api_key_id[..8.min(auth.api_key_id.len())];
        let guardrails_active = guardrail_handle.is_some();
        tracing::info!(
            "Completion request: client={}, model={}, stream={}, guardrails={}",
            client_id_short,
            request.model,
            request.stream,
            guardrails_active,
        );
    }

    let include_usage = request
        .stream_options
        .as_ref()
        .is_some_and(|o| o.include_usage);
    let turn = Turn::new(state, auth, client_auth, chat_req, compression_tokens_saved);
    if request.stream {
        handle_streaming(
            turn,
            provider_request,
            guardrail_handle,
            llm_guard,
            include_usage,
        )
        .await
    } else {
        handle_non_streaming(turn, provider_request, guardrail_handle, llm_guard).await
    }
}

/// Validate completion request
#[cfg(test)]
fn validate_request(request: &CompletionRequest) -> ApiResult<()> {
    if request.model.is_empty() {
        return Err(ApiErrorResponse::bad_request("model is required").with_param("model"));
    }

    // Validate temperature
    if let Some(temp) = request.temperature {
        if !(0.0..=2.0).contains(&temp) {
            return Err(
                ApiErrorResponse::bad_request("temperature must be between 0 and 2")
                    .with_param("temperature"),
            );
        }
    }

    // Validate top_p
    if let Some(top_p) = request.top_p {
        if !(0.0..=1.0).contains(&top_p) {
            return Err(
                ApiErrorResponse::bad_request("top_p must be between 0 and 1").with_param("top_p"),
            );
        }
    }

    // Validate n parameter
    if let Some(n) = request.n {
        if n == 0 {
            return Err(ApiErrorResponse::bad_request("n must be at least 1").with_param("n"));
        }
        if n > 128 {
            return Err(ApiErrorResponse::bad_request("n must be at most 128").with_param("n"));
        }
        if n > 1 && request.stream {
            return Err(
                ApiErrorResponse::bad_request("n > 1 is not supported with streaming")
                    .with_param("n"),
            );
        }
    }

    // Validate frequency_penalty (OpenAI range: -2.0 to 2.0)
    if let Some(freq_penalty) = request.frequency_penalty {
        if !(-2.0..=2.0).contains(&freq_penalty) {
            return Err(ApiErrorResponse::bad_request(
                "frequency_penalty must be between -2 and 2",
            )
            .with_param("frequency_penalty"));
        }
    }

    // Validate presence_penalty (OpenAI range: -2.0 to 2.0)
    if let Some(pres_penalty) = request.presence_penalty {
        if !(-2.0..=2.0).contains(&pres_penalty) {
            return Err(
                ApiErrorResponse::bad_request("presence_penalty must be between -2 and 2")
                    .with_param("presence_penalty"),
            );
        }
    }

    Ok(())
}

/// Convert prompt(s) to chat message format
#[cfg(test)]
fn convert_prompt_to_messages(prompt: &PromptInput) -> ApiResult<Vec<ProviderChatMessage>> {
    let prompts = match prompt {
        PromptInput::Single(p) => vec![p.clone()],
        PromptInput::Multiple(ps) => ps.clone(),
    };

    // Convert each prompt to a user message
    let messages = prompts
        .into_iter()
        .map(|p| ProviderChatMessage {
            annotations: None,
            role: "user".to_string(),
            content: ChatMessageContent::Text(p),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        })
        .collect();

    Ok(messages)
}

/// Convert a legacy `/v1/completions` request into a
/// `ChatCompletionRequest` the shared pipeline can drive.
///
/// Each `prompt` entry becomes a user-role `ChatMessage` with
/// `content: Text(...)`. Legacy fields that chat completions
/// doesn't carry (logprobs/top_logprobs for the legacy-text-shape,
/// `n`, `stop`, etc.) are preserved so that
/// `convert_to_provider_request` regenerates an equivalent
/// `ProviderCompletionRequest`.
fn legacy_to_chat_completion_request(
    req: &CompletionRequest,
) -> ApiResult<crate::types::ChatCompletionRequest> {
    let messages = match &req.prompt {
        PromptInput::Single(p) => vec![crate::types::ChatMessage {
            annotations: None,
            role: "user".to_string(),
            content: Some(crate::types::MessageContent::Text(p.clone())),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }],
        PromptInput::Multiple(ps) => ps
            .iter()
            .map(|p| crate::types::ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: Some(crate::types::MessageContent::Text(p.clone())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            })
            .collect(),
    };

    Ok(crate::types::ChatCompletionRequest {
        max_tool_calls: None,
        model: req.model.clone(),
        messages,
        temperature: req.temperature,
        top_p: req.top_p,
        max_tokens: req.max_tokens,
        max_completion_tokens: None,
        n: req.n,
        stop: req.stop.clone(),
        stream: req.stream,
        stream_options: None,
        logprobs: None,
        top_logprobs: None,
        frequency_penalty: req.frequency_penalty,
        presence_penalty: req.presence_penalty,
        top_k: None,
        seed: None,
        repetition_penalty: None,
        response_format: None,
        tools: None,
        tool_choice: None,
        parallel_tool_calls: None,
        logit_bias: None,
        service_tier: None,
        store: None,
        metadata: None,
        modalities: None,
        audio: None,
        prediction: None,
        reasoning_effort: None,
        extensions: req.extensions.clone(),
        user: req.user.clone(),
    })
}

/// Answer a completion in one piece. A guardrail `scan` still in flight runs
/// beside the LLM call; the answer waits for its verdict.
async fn handle_non_streaming(
    turn: Turn,
    provider_request: ProviderCompletionRequest,
    scan: Option<GuardrailScan>,
    mut guard: LlmCallGuard,
) -> ApiResult<Response> {
    let (mut response, routing_metadata) =
        turn.complete(provider_request, scan, &mut guard).await?;
    turn.state
        .router
        .commit_chat_cache(&turn.auth.api_key_id, &mut response);
    let finalize_inputs = super::finalize::FinalizeInputs {
        routing_metadata: routing_metadata.as_ref(),
        ..turn.finalize_inputs(
            guard.event_id(),
            super::dispatch::prompt_tokens(&response, &turn.chat_req.messages),
            false,
        )
    };
    let metrics = super::finalize::finalize_metrics_and_monitor(&finalize_inputs, &response).await;

    // Convert chat completion response to legacy completion response.
    // We clone the fields we thread into the wire body so the shared
    // finalize tail can still borrow `&response` for the generation
    // row.
    let api_response = CompletionResponse {
        extensions: lr_providers::openai_responses::without_native_object(
            response.extensions.clone(),
        ),
        id: turn.generation_id.clone(),
        object: "text_completion".to_string(),
        created: turn.created_at.timestamp(),
        model: response.model.clone(),
        choices: response
            .choices
            .iter()
            .map(|choice| CompletionChoice {
                text: choice.message.content.as_text(),
                index: choice.index,
                finish_reason: choice.finish_reason.clone(),
                logprobs: None,
            })
            .collect(),
        usage: TokenUsage {
            prompt_tokens: response.usage.prompt_tokens,
            completion_tokens: response.usage.completion_tokens,
            total_tokens: response.usage.total_tokens,
            prompt_tokens_details: response.usage.prompt_tokens_details.clone(),
            completion_tokens_details: response.usage.completion_tokens_details.clone(),
        },
        request_usage_entries: None,
    };

    // Shared finalize tail: stash wire-format body on the `LlmCall`
    // event and record the `GenerationDetails` row.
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

/// `text_completion` stream events.
struct CompletionsFormat {
    id: String,
    created: i64,
}

impl CompletionsFormat {
    fn event(
        &self,
        choices: Vec<CompletionChunkChoice>,
        usage: Option<TokenUsage>,
        extensions: Option<std::collections::HashMap<String, serde_json::Value>>,
    ) -> Event {
        let chunk = CompletionChunk {
            extensions,
            id: self.id.clone(),
            object: "text_completion".to_string(),
            created: self.created,
            choices,
            usage,
        };
        Event::default().data(serde_json::to_string(&chunk).unwrap_or_default())
    }
}

impl StreamFormat for CompletionsFormat {
    fn chunk(&mut self, chunk: lr_providers::CompletionChunk) -> Event {
        let choices = chunk
            .choices
            .into_iter()
            .map(|choice| CompletionChunkChoice {
                text: choice.delta.content.unwrap_or_default(),
                index: choice.index,
                finish_reason: choice.finish_reason,
            })
            .collect();
        self.event(choices, None, chunk.extensions)
    }

    fn usage(&mut self, tracked: &StreamTracker, prompt_estimate: u64) -> Event {
        self.event(
            Vec::new(),
            Some(tracked.client_usage(prompt_estimate)),
            tracked.response_extensions(),
        )
    }
}

/// Stream a completion. A guardrail `scan` still in flight runs beside the
/// LLM call; the client sees nothing before its verdict.
async fn handle_streaming(
    turn: Turn,
    provider_request: ProviderCompletionRequest,
    scan: Option<GuardrailScan>,
    mut guard: LlmCallGuard,
    include_usage: bool,
) -> ApiResult<Response> {
    let model = provider_request.model.clone();
    let prompt_estimate = lr_providers::usage_estimate::prompt_tokens(
        &provider_request.messages,
        provider_request.tools.as_deref(),
    );
    let (upstream, _) = turn.open_stream(provider_request, &mut guard).await?;
    let format = CompletionsFormat {
        id: turn.generation_id.clone(),
        created: turn.created_at.timestamp(),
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

#[cfg(test)]
mod tests {
    use super::*;

    // === validate_request tests ===

    fn make_request(model: &str) -> CompletionRequest {
        CompletionRequest {
            extensions: None,
            model: model.to_string(),
            prompt: PromptInput::Single("test".to_string()),
            max_tokens: None,
            temperature: None,
            top_p: None,
            n: None,
            stream: false,
            stream_options: None,
            stop: None,
            frequency_penalty: None,
            presence_penalty: None,
            logprobs: None,
            user: None,
        }
    }

    #[test]
    fn test_validate_request_valid() {
        let request = make_request("gpt-4");
        assert!(validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_request_empty_model() {
        let request = make_request("");
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_request_temperature_out_of_range() {
        let mut request = make_request("gpt-4");
        request.temperature = Some(2.5);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_request_nan_temperature() {
        let mut request = make_request("gpt-4");
        request.temperature = Some(f32::NAN);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_request_n_zero() {
        let mut request = make_request("gpt-4");
        request.n = Some(0);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_request_n_streaming() {
        let mut request = make_request("gpt-4");
        request.n = Some(2);
        request.stream = true;
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_request_nan_frequency_penalty() {
        let mut request = make_request("gpt-4");
        request.frequency_penalty = Some(f32::NAN);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_request_nan_presence_penalty() {
        let mut request = make_request("gpt-4");
        request.presence_penalty = Some(f32::NAN);
        assert!(validate_request(&request).is_err());
    }

    // === convert_prompt_to_messages tests ===

    #[test]
    fn test_convert_prompt_to_messages_single() {
        let prompt = PromptInput::Single("Hello".to_string());
        let messages = convert_prompt_to_messages(&prompt).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content.as_text(), "Hello");
    }

    #[test]
    fn test_convert_prompt_to_messages_multiple() {
        let prompt = PromptInput::Multiple(vec!["Hello".to_string(), "World".to_string()]);
        let messages = convert_prompt_to_messages(&prompt).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[1].role, "user");
        assert_eq!(messages[0].content.as_text(), "Hello");
        assert_eq!(messages[1].content.as_text(), "World");
    }

    // === legacy_to_chat_completion_request tests ===
    //
    // These guard the CompletionRequest → ChatCompletionRequest
    // adapter that drives the shared pipeline for `/v1/completions`.
    // Regressions here would silently strip fields from legacy
    // requests after the migration to run_turn_pipeline.

    #[test]
    fn test_legacy_to_chat_preserves_sampling_params() {
        let req = CompletionRequest {
            extensions: None,
            model: "gpt-4".to_string(),
            prompt: PromptInput::Single("hi".to_string()),
            temperature: Some(0.7),
            top_p: Some(0.9),
            max_tokens: Some(256),
            n: Some(2),
            stream: false,
            stream_options: None,
            stop: Some(crate::types::StopSequence::Single("\n".to_string())),
            frequency_penalty: Some(0.5),
            presence_penalty: Some(-0.5),
            logprobs: Some(3),
            user: Some("user-123".to_string()),
        };
        let chat = legacy_to_chat_completion_request(&req).unwrap();
        assert_eq!(chat.model, "gpt-4");
        assert_eq!(chat.temperature, Some(0.7));
        assert_eq!(chat.top_p, Some(0.9));
        assert_eq!(chat.max_tokens, Some(256));
        assert_eq!(chat.n, Some(2));
        assert_eq!(chat.frequency_penalty, Some(0.5));
        assert_eq!(chat.presence_penalty, Some(-0.5));
        assert_eq!(chat.user.as_deref(), Some("user-123"));
        // legacy logprobs (Option<u32>) is intentionally dropped —
        // ChatCompletionRequest.logprobs is Option<bool> and the
        // legacy provider request didn't carry token-count logprobs
        // either. Document the deliberate gap.
        assert_eq!(chat.logprobs, None);
        assert_eq!(chat.top_logprobs, None);
    }

    #[test]
    fn test_legacy_to_chat_single_prompt_becomes_one_user_message() {
        let req = CompletionRequest {
            extensions: None,
            model: "m".to_string(),
            prompt: PromptInput::Single("answer this".to_string()),
            temperature: None,
            top_p: None,
            max_tokens: None,
            n: None,
            stream: false,
            stream_options: None,
            stop: None,
            frequency_penalty: None,
            presence_penalty: None,
            logprobs: None,
            user: None,
        };
        let chat = legacy_to_chat_completion_request(&req).unwrap();
        assert_eq!(chat.messages.len(), 1);
        assert_eq!(chat.messages[0].role, "user");
        assert!(matches!(
            &chat.messages[0].content,
            Some(crate::types::MessageContent::Text(t)) if t == "answer this"
        ));
    }

    #[test]
    fn test_legacy_to_chat_multi_prompt_becomes_multiple_messages() {
        // Note: this preserves the original behavior of
        // `convert_prompt_to_messages` — each prompt entry maps to
        // its own user message rather than a single multi-prompt
        // batched call. Behavior may not match OpenAI's legacy
        // semantics for `n` parallel completions over an array
        // prompt; matches what the pre-migration handler did.
        let req = CompletionRequest {
            extensions: None,
            model: "m".to_string(),
            prompt: PromptInput::Multiple(vec!["a".to_string(), "b".to_string(), "c".to_string()]),
            temperature: None,
            top_p: None,
            max_tokens: None,
            n: None,
            stream: false,
            stream_options: None,
            stop: None,
            frequency_penalty: None,
            presence_penalty: None,
            logprobs: None,
            user: None,
        };
        let chat = legacy_to_chat_completion_request(&req).unwrap();
        assert_eq!(chat.messages.len(), 3);
        for (i, expected) in ["a", "b", "c"].iter().enumerate() {
            assert_eq!(chat.messages[i].role, "user");
            assert!(matches!(
                &chat.messages[i].content,
                Some(crate::types::MessageContent::Text(t)) if t == expected
            ));
        }
    }

    #[test]
    fn test_legacy_to_chat_zeros_chat_only_fields() {
        // Fields present on ChatCompletionRequest but not legacy
        // CompletionRequest must be `None` after conversion. A
        // regression that defaulted these to `Some(...)` would
        // accidentally enable features the legacy client never asked
        // for (e.g. tools, response_format, top_k).
        let req = CompletionRequest {
            extensions: None,
            model: "m".to_string(),
            prompt: PromptInput::Single("x".to_string()),
            temperature: None,
            top_p: None,
            max_tokens: None,
            n: None,
            stream: false,
            stream_options: None,
            stop: None,
            frequency_penalty: None,
            presence_penalty: None,
            logprobs: None,
            user: None,
        };
        let chat = legacy_to_chat_completion_request(&req).unwrap();
        assert!(chat.tools.is_none());
        assert!(chat.tool_choice.is_none());
        assert!(chat.response_format.is_none());
        assert!(chat.top_k.is_none());
        assert!(chat.seed.is_none());
        assert!(chat.repetition_penalty.is_none());
        assert!(chat.parallel_tool_calls.is_none());
        assert!(chat.logit_bias.is_none());
        assert!(chat.service_tier.is_none());
        assert!(chat.store.is_none());
        assert!(chat.metadata.is_none());
        assert!(chat.modalities.is_none());
        assert!(chat.audio.is_none());
        assert!(chat.prediction.is_none());
        assert!(chat.reasoning_effort.is_none());
        assert!(chat.extensions.is_none());
        assert!(chat.max_completion_tokens.is_none());
    }
}
