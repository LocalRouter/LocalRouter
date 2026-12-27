//! Post-LLM response finalization helpers shared across the three
//! LLM-facing HTTP surfaces (`/v1/chat/completions`, `/v1/responses`,
//! `/v1/completions`).
//!
//! Every endpoint needs the same bookkeeping after a provider call
//! completes: cost computation, metrics recording (which also feeds
//! the tray graph via the metrics collector's `on_metrics_recorded`
//! callback), access log write, `metrics-updated` tray event,
//! `update_llm_call_routing` / `complete_llm_call` /
//! `update_llm_call_response_body` monitor events, and
//! `generation_tracker.record(...)`. This module centralizes those
//! operations so each adapter owns only wire-format conversion.
//!
//! Extracted from `chat.rs` (Commit 1 of the shared-pipeline refactor).

use std::collections::HashMap;
use std::time::Instant;

use chrono::{DateTime, Utc};

use crate::state::{AppState, AuthContext, GenerationDetails};
use crate::types::{ChatCompletionRequest, ChatMessage, CostDetails, MessageContent, TokenUsage};

// ---- utility helpers (moved from chat.rs, now pub(crate)) ---------------

/// Estimate token count from messages (rough estimate: ~4 chars/token).
///
/// Used by rate-limit estimation and incremental-prompt-tokens
/// accounting across the three LLM endpoints.
pub(crate) fn estimate_token_count(messages: &[ChatMessage]) -> u64 {
    messages
        .iter()
        .map(|msg| match &msg.content {
            Some(MessageContent::Text(text)) => (text.len() / 4).max(1) as u64,
            Some(MessageContent::Parts(parts)) => parts
                .iter()
                .map(|part| match part {
                    crate::types::ContentPart::Text { text } => (text.len() / 4).max(1) as u64,
                    crate::types::ContentPart::ImageUrl { .. } => 100,
                    crate::types::ContentPart::File { .. } => 0,
                })
                .sum(),
            None => 0,
        })
        .sum()
}

/// Repair JSON response content when `response_format` requests it.
///
/// No-op when `response_format` is not JSON, when repair is disabled
/// globally and for this client, or when the content is already valid.
/// When repair was actually applied, records a `feature_json_repair`
/// metrics event and a JsonRepair monitor event next to `llm_event_id`.
pub(crate) fn maybe_repair_json_content(
    content: String,
    request: &ChatCompletionRequest,
    state: &AppState,
    auth: &AuthContext,
    llm_event_id: &str,
) -> String {
    // A duplicate hop passes the upstream response through untouched.
    if lr_types::is_duplicate_hop() {
        return content;
    }
    let schema = match &request.response_format {
        Some(crate::types::ResponseFormat::JsonObject) => None,
        Some(crate::types::ResponseFormat::JsonSchema { json_schema }) => {
            json_schema.schema.as_ref()
        }
        Some(crate::types::ResponseFormat::Text) | None => return content,
    };

    let config = state.config_manager.get();
    let repair_config = &config.json_repair;

    let client = state.client_manager.get_client(&auth.api_key_id);
    let enabled = client
        .as_ref()
        .and_then(|c| c.json_repair.enabled)
        .unwrap_or(repair_config.enabled);
    if !enabled {
        return content;
    }

    let syntax_repair = client
        .as_ref()
        .and_then(|c| c.json_repair.syntax_repair)
        .unwrap_or(repair_config.syntax_repair);
    let schema_coercion = client
        .as_ref()
        .and_then(|c| c.json_repair.schema_coercion)
        .unwrap_or(repair_config.schema_coercion);

    let options = lr_json_repair::RepairOptions {
        syntax_repair,
        schema_coercion,
        strip_extra_fields: repair_config.strip_extra_fields,
        add_defaults: repair_config.add_defaults,
        normalize_enums: repair_config.normalize_enums,
    };

    let result = lr_json_repair::repair_content(&content, schema, &options);
    if result.was_modified {
        tracing::info!(
            repairs = result.repairs.len(),
            "JSON repair applied {} fix(es) to response",
            result.repairs.len()
        );
        state
            .metrics_collector
            .record_feature_event("feature_json_repair", 0, 0.0);
        super::monitor_helpers::record_json_repair(
            state,
            llm_event_id,
            &request.model,
            false,
            &result.repairs,
            Some(&result.original),
            Some(&result.repaired),
        );
    }
    result.repaired
}

/// Streaming JSON repair for one chat response. Records a JsonRepair monitor
/// event next to the LLM call when the finished stream needed repairs.
pub(crate) struct StreamingRepair {
    /// One per choice, by its index.
    repairers: HashMap<u32, lr_json_repair::StreamingJsonRepairer>,
    state: AppState,
    llm_event_id: String,
    model: String,
}

impl StreamingRepair {
    /// `None` unless the request asks for JSON and syntax repair is enabled
    /// for the client. A duplicate hop passes the stream through untouched.
    pub(crate) fn for_request(
        state: &AppState,
        auth: &AuthContext,
        request: &ChatCompletionRequest,
        llm_event_id: &str,
    ) -> Option<Self> {
        if !matches!(
            request.response_format,
            Some(crate::types::ResponseFormat::JsonObject)
                | Some(crate::types::ResponseFormat::JsonSchema { .. })
        ) || lr_types::is_duplicate_hop()
        {
            return None;
        }
        let config = state.config_manager.get();
        let client = state.client_manager.get_client(&auth.api_key_id);
        let enabled = client
            .as_ref()
            .and_then(|c| c.json_repair.enabled)
            .unwrap_or(config.json_repair.enabled);
        let syntax_repair = client
            .as_ref()
            .and_then(|c| c.json_repair.syntax_repair)
            .unwrap_or(config.json_repair.syntax_repair);
        (enabled && syntax_repair).then(|| Self {
            repairers: HashMap::new(),
            state: state.clone(),
            llm_event_id: llm_event_id.to_string(),
            model: request.model.clone(),
        })
    }

    /// Repair the content of a chunk's choices in place and record the repairs
    /// of those that end with it.
    pub(crate) fn apply(&mut self, choices: &mut [crate::types::ChatCompletionChunkChoice]) {
        for choice in choices {
            let actions = repair_choice(&mut self.repairers, choice);
            if !actions.is_empty() {
                super::monitor_helpers::record_json_repair(
                    &self.state,
                    &self.llm_event_id,
                    &self.model,
                    true,
                    &actions,
                    None,
                    None,
                );
            }
        }
    }
}

/// Repair the content of one choice of a chunk in place. A finish reason
/// flushes its repairer; the repairs made are returned then.
fn repair_choice(
    repairers: &mut HashMap<u32, lr_json_repair::StreamingJsonRepairer>,
    choice: &mut crate::types::ChatCompletionChunkChoice,
) -> Vec<lr_json_repair::RepairAction> {
    let repairer = repairers.entry(choice.index).or_insert_with(|| {
        lr_json_repair::StreamingJsonRepairer::new(None, lr_json_repair::RepairOptions::default())
    });
    if let Some(text) = choice.delta.content.take() {
        let repaired = repairer.push_content(&text);
        if !repaired.is_empty() {
            choice.delta.content = Some(repaired);
        }
    }
    if choice.finish_reason.is_none() {
        return Vec::new();
    }
    let flushed = repairer.finish();
    if !flushed.is_empty() {
        choice
            .delta
            .content
            .get_or_insert_default()
            .push_str(&flushed);
    }
    repairer.take_actions()
}

/// The usage a turn is charged for: the upstream's, with `prompt_tokens`
/// the caller settled on (the upstream's own, or an estimate when it
/// reported none).
fn charged_usage(prompt_tokens: u32, usage: &lr_providers::TokenUsage) -> lr_providers::TokenUsage {
    lr_providers::TokenUsage {
        prompt_tokens,
        total_tokens: prompt_tokens.saturating_add(usage.completion_tokens),
        ..usage.clone()
    }
}

// ---- finalize_non_streaming -----------------------------------------------

/// Inputs that the caller computes once per turn and passes through
/// the finalize stages. Kept as a struct so the two finalize halves
/// (metrics + wire-format-body update + generation record) agree on
/// the same numbers without the caller juggling many arguments.
pub(crate) struct FinalizeInputs<'a> {
    pub state: &'a AppState,
    pub auth: &'a AuthContext,
    pub llm_event_id: &'a str,
    pub generation_id: &'a str,
    pub started_at: Instant,
    pub created_at: DateTime<Utc>,
    /// Prompt tokens the upstream processed for this turn (its reported
    /// usage, or an estimate of the whole prompt when it reports none).
    pub prompt_tokens: u32,
    /// Compression savings for the optional `feature_compression`
    /// metric event. `0` when compression didn't run or saved
    /// nothing.
    pub compression_tokens_saved: u64,
    /// Routing decision payload for `update_llm_call_routing`. `None`
    /// skips the update.
    pub routing_metadata: Option<&'a serde_json::Value>,
    /// Value of `user` from the original request — attached to
    /// GenerationDetails for per-user cost attribution.
    pub user: Option<String>,
    /// True for streaming endpoints — recorded in
    /// `complete_llm_call` and `GenerationDetails`.
    pub streamed: bool,
    /// The MCP-via-LLM orchestrator completes the turn's monitor event call
    /// by call, with tool-call metadata that the generic view would
    /// overwrite. The finalize helpers then complete the event only if the
    /// orchestrator did not (a stream passed through without a tool loop, a
    /// first call that broke off or was abandoned). All other telemetry
    /// (cost / metrics / tray / access log / `metrics-updated` / generation
    /// tracker) fires either way.
    pub skip_monitor_completion: bool,
    /// Set when the turn failed although the provider answered (at least in
    /// part). Tokens and cost are recorded all the same, since the provider
    /// charges for them; the request is recorded as failed.
    pub failure: Option<&'a CallFailure>,
}

/// Why a turn failed after its provider call had started: the stream broke
/// off, or the guardrails withheld the answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CallFailure {
    pub status: u16,
    pub message: String,
    /// The routing explanation the error carried, if any.
    pub routing: Option<serde_json::Value>,
}

impl From<&crate::middleware::error::ApiErrorResponse> for CallFailure {
    fn from(error: &crate::middleware::error::ApiErrorResponse) -> Self {
        Self {
            status: error.status.as_u16(),
            message: error.error.error.message.clone(),
            routing: error
                .error
                .extensions
                .as_ref()
                .and_then(|extensions| extensions.get("localrouter.routing"))
                .cloned(),
        }
    }
}

/// Per-turn numbers computed by `finalize_metrics_and_monitor`. The
/// caller threads these into the subsequent wire-format conversion
/// and `record_generation` step so both halves agree on the cost /
/// latency figures.
pub(crate) struct FinalizeMetrics {
    pub cost: f64,
    pub cost_known: bool,
    pub pricing: lr_providers::PricingInfo,
    pub completed_at: Instant,
    /// The monitor event was completed here, not by the orchestrator.
    completed_event: bool,
}

/// Record cost / metrics / tray graph / access log / monitor
/// completion events for a finished (non-streaming) LLM turn. The
/// caller feeds this the already-resolved `CompletionResponse` from
/// the router or MCP-via-LLM orchestrator.
///
/// The wire-format response is emitted by the caller *after* this
/// returns — `update_response_body_and_record_generation` then wraps
/// up the remaining monitor-event and generation-tracker writes.
pub(crate) async fn finalize_metrics_and_monitor(
    inputs: &FinalizeInputs<'_>,
    response: &lr_providers::CompletionResponse,
) -> FinalizeMetrics {
    let FinalizeInputs {
        state,
        auth,
        llm_event_id,
        generation_id,
        started_at,
        created_at,
        prompt_tokens,
        compression_tokens_saved,
        routing_metadata,
        streamed,
        failure,
        ..
    } = *inputs;

    let completed_at = Instant::now();

    let provider_instance = state.provider_registry.get_provider(&response.provider);
    // The instance's per-model price override first, then the provider's.
    let pricing = state
        .provider_registry
        .get_pricing(&response.provider, &response.model)
        .await;
    let cached_tokens = response
        .usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cache_read_tokens.or(d.cached_tokens))
        .map(u64::from);
    super::monitor_helpers::update_llm_call_upstream(
        state,
        llm_event_id,
        provider_instance.as_ref().map(|p| p.upstream_api()),
        cached_tokens,
    );

    if compression_tokens_saved > 0 && pricing.input_cost_per_1k > 0.0 {
        let cost_saved = (compression_tokens_saved as f64 / 1000.0) * pricing.input_cost_per_1k;
        state
            .metrics_collector
            .record_feature_event("feature_compression", 0, cost_saved);
    }

    // Cached prompt tokens and reasoning tokens are charged at their own
    // rates
    let reported_cost = lr_providers::gateway::reported_cost(response.extensions.as_ref());
    let cost_known = reported_cost.is_some()
        || !lr_providers::documents::input_usage_unknown(response.extensions.as_ref());
    // Numeric aggregate metrics store only known subtotals. Public accounting
    // remains unknown when opaque input usage was never reported.
    let cost = reported_cost.unwrap_or_else(|| {
        if cost_known {
            pricing.cost(&charged_usage(prompt_tokens, &response.usage))
        } else {
            0.0
        }
    });

    let strategy_id = state
        .client_manager
        .get_client(&auth.api_key_id)
        .map(|c| c.strategy_id.clone())
        .unwrap_or_else(|| "default".to_string());

    let latency_ms = completed_at.duration_since(started_at).as_millis() as u64;
    let request_metrics = lr_monitoring::metrics::RequestMetrics {
        api_key_name: &auth.api_key_id,
        provider: &response.provider,
        model: &response.model,
        strategy_id: &strategy_id,
        input_tokens: prompt_tokens as u64,
        output_tokens: response.usage.completion_tokens as u64,
        cost_usd: cost,
        latency_ms,
    };
    if failure.is_some() {
        state
            .metrics_collector
            .record_failure_with_usage(&request_metrics);
    } else {
        state.metrics_collector.record_success(&request_metrics);
    }

    // Per-account usage ledger: API-equivalent cost of subscription traffic
    // and spend of API keys, for the Dashboard's usage view.
    let usage_account = provider_instance
        .as_ref()
        .and_then(|p| p.usage_account())
        .or_else(|| {
            state
                .provider_registry
                .get_provider_type_for_instance(&response.provider)
                .and_then(|t| lr_usage::account_for_provider_type(&t))
        });
    if let Some(((tracker, account), entry)) =
        lr_usage::global()
            .zip(usage_account)
            .zip(upstream_ledger_entry(
                response,
                prompt_tokens,
                cached_tokens,
                cost,
            ))
    {
        tracker.record_request(&account, entry);
    }

    // Tray graph tokens flow through the metrics collector's
    // on_metrics_recorded callback (fed by the metrics recorded above) — no
    // direct record_tokens call here or it would double-count.

    if let Err(e) = if let Some(failure) = failure {
        state.access_logger.log_failure(
            &auth.api_key_id,
            &response.provider,
            &response.model,
            latency_ms,
            generation_id,
            failure.status,
        )
    } else if cost_known {
        state.access_logger.log_success(
            &auth.api_key_id,
            &response.provider,
            &response.model,
            prompt_tokens as u64,
            response.usage.completion_tokens as u64,
            cost,
            latency_ms,
            generation_id,
        )
    } else {
        Ok(())
    } {
        tracing::warn!("Failed to write access log: {}", e);
    }

    state.emit_event(
        "metrics-updated",
        &serde_json::json!({
            "timestamp": created_at.to_rfc3339(),
        })
        .to_string(),
    );

    let content_preview = response
        .choices
        .first()
        .map(|c| match &c.message.content {
            lr_providers::ChatMessageContent::Text(t) => t.clone(),
            lr_providers::ChatMessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    lr_providers::ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(""),
        })
        .unwrap_or_default();
    let finish_reason = response
        .choices
        .first()
        .and_then(|c| c.finish_reason.as_deref());
    let reasoning_tokens = response
        .usage
        .completion_tokens_details
        .as_ref()
        .and_then(|d| d.reasoning_tokens.or(d.thinking_tokens))
        .map(|t| t as u64);

    if let Some(meta) = failure
        .and_then(|failure| failure.routing.as_ref())
        .or_else(|| {
            response
                .extensions
                .as_ref()
                .and_then(|extensions| extensions.get("localrouter.routing"))
        })
        .or(routing_metadata)
    {
        super::monitor_helpers::update_llm_call_routing(state, llm_event_id, meta);
    }
    if inputs.skip_monitor_completion && !state.monitor_store.is_pending(llm_event_id) {
        // The calls recorded on the event finished; the turn did not.
        if let Some(failure) = failure {
            super::monitor_helpers::mark_llm_call_failed(state, llm_event_id, &failure.message);
        }
        return FinalizeMetrics {
            cost,
            cost_known,
            pricing,
            completed_at,
            completed_event: false,
        };
    }
    super::monitor_helpers::complete_llm_call(
        state,
        llm_event_id,
        &response.provider,
        &response.model,
        failure.map_or(200, |failure| failure.status),
        prompt_tokens as u64,
        response.usage.completion_tokens as u64,
        reasoning_tokens,
        cost_known.then_some(cost),
        latency_ms,
        finish_reason,
        &content_preview,
        streamed,
    );
    if let Some(failure) = failure {
        super::monitor_helpers::mark_llm_call_failed(state, llm_event_id, &failure.message);
    }

    FinalizeMetrics {
        cost,
        cost_known,
        pricing,
        completed_at,
        completed_event: true,
    }
}

/// Minimum streaming-turn state the caller assembles from SSE chunks
/// so the shared finalize path can run against it at end-of-stream.
/// The fields mirror the pieces `complete_llm_call` + access log +
/// metrics consume; each adapter feeds what its chunks expose.
pub(crate) struct StreamingFinalizeSummary {
    pub extensions: Option<std::collections::HashMap<String, serde_json::Value>>,
    pub provider: String,
    pub model: String,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub reasoning_tokens: Option<u64>,
    /// Cached parts of the prompt, when the upstream reported them
    pub prompt_tokens_details: Option<lr_providers::PromptTokensDetails>,
    pub finish_reason: Option<String>,
    pub content_preview: String,
}

/// Finalize a streaming turn once the upstream chunk stream is
/// exhausted. Synthesizes a shim `CompletionResponse` from the
/// caller's accumulated `StreamingFinalizeSummary` and runs the same
/// cost / metrics / monitor-event / access-log writes as the non-
/// streaming path.
///
/// The caller passes the wire-format response body separately via
/// `wire_body` (e.g. the final `response.completed` envelope for
/// `/v1/responses`, or a reconstructed chat-completion JSON for chat
/// / completions). Generation-tracker recording also happens here
/// so every endpoint's streams show up in `/v1/generation/{id}`.
pub(crate) async fn finalize_streaming_at_end(
    inputs: &FinalizeInputs<'_>,
    summary: StreamingFinalizeSummary,
    wire_body: &serde_json::Value,
) -> FinalizeMetrics {
    let synthetic = lr_providers::CompletionResponse {
        id: inputs.generation_id.to_string(),
        object: "chat.completion".to_string(),
        created: inputs.created_at.timestamp(),
        provider: summary.provider.clone(),
        model: summary.model.clone(),
        choices: vec![lr_providers::CompletionChoice {
            index: 0,
            message: lr_providers::ChatMessage {
                annotations: None,
                role: "assistant".to_string(),
                content: lr_providers::ChatMessageContent::Text(summary.content_preview.clone()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            finish_reason: summary.finish_reason.clone(),
            logprobs: None,
        }],
        usage: lr_providers::TokenUsage {
            prompt_tokens: summary.prompt_tokens,
            completion_tokens: summary.completion_tokens,
            total_tokens: summary.prompt_tokens + summary.completion_tokens,
            prompt_tokens_details: summary.prompt_tokens_details.clone(),
            completion_tokens_details: summary.reasoning_tokens.map(|rt| {
                lr_providers::CompletionTokensDetails {
                    reasoning_tokens: Some(rt as u32),
                    thinking_tokens: None,
                    audio_tokens: None,
                }
            }),
        },
        system_fingerprint: None,
        service_tier: None,
        extensions: summary.extensions.clone(),
        routellm_win_rate: None,
        request_usage_entries: None,
    };

    let metrics = finalize_metrics_and_monitor(inputs, &synthetic).await;

    let tokens = crate::types::TokenUsage {
        prompt_tokens: inputs.prompt_tokens,
        completion_tokens: summary.completion_tokens,
        total_tokens: inputs.prompt_tokens + summary.completion_tokens,
        prompt_tokens_details: summary.prompt_tokens_details,
        completion_tokens_details: synthetic.usage.completion_tokens_details.clone(),
    };
    update_response_body_and_record_generation(
        inputs,
        &synthetic,
        &metrics,
        wire_body,
        summary.finish_reason,
        tokens,
    );
    metrics
}

/// After the wire-format API response has been built, attach the
/// serialized body to the `LlmCall` monitor event and record a
/// `GenerationDetails` row for the generation endpoint.
///
/// Each adapter owns its own wire format, so the caller serializes
/// their response to `serde_json::Value` and hands it here.
pub(crate) fn update_response_body_and_record_generation(
    inputs: &FinalizeInputs<'_>,
    response: &lr_providers::CompletionResponse,
    metrics: &FinalizeMetrics,
    wire_body: &serde_json::Value,
    finish_reason: Option<String>,
    tokens: TokenUsage,
) {
    let FinalizeInputs {
        state,
        auth,
        llm_event_id,
        generation_id,
        started_at,
        created_at,
        prompt_tokens,
        streamed,
        ..
    } = *inputs;

    // An event the orchestrator completed has the response body of its call,
    // with full tool-call metadata.
    if metrics.completed_event {
        super::monitor_helpers::update_llm_call_response_body(state, llm_event_id, wire_body);
    }

    let prompt_cost = metrics
        .pricing
        .input_cost(&charged_usage(prompt_tokens, &response.usage));
    let completion_cost = metrics.pricing.output_cost(&response.usage);

    let details = GenerationDetails {
        id: generation_id.to_string(),
        model: response.model.clone(),
        provider: response.provider.clone(),
        created_at,
        finish_reason: finish_reason.unwrap_or_else(|| "unknown".to_string()),
        tokens,
        cost: metrics.cost_known.then_some(CostDetails {
            prompt_cost,
            completion_cost,
            reasoning_cost: None,
            total_cost: metrics.cost,
            currency: "USD".to_string(),
        }),
        started_at,
        completed_at: metrics.completed_at,
        provider_health: None,
        api_key_id: auth.api_key_id.clone(),
        user: inputs.user.clone(),
        stream: streamed,
    };

    state.generation_tracker.record(details.id.clone(), details);
}

/// Local response reuse is a served client request, not upstream account usage.
fn upstream_ledger_entry(
    response: &lr_providers::CompletionResponse,
    prompt_tokens: u32,
    cached_tokens: Option<u64>,
    cost: f64,
) -> Option<lr_usage::LedgerEntry> {
    if lr_providers::response_cache::is_hit(response.extensions.as_ref())
        || (lr_providers::documents::input_usage_unknown(response.extensions.as_ref())
            && lr_providers::gateway::reported_cost(response.extensions.as_ref()).is_none())
    {
        return None;
    }
    // `prompt_tokens` is the whole prompt on the native path, whatever the
    // provider's own format (OpenAI's `prompt_tokens` includes its
    // `cached_tokens`; Anthropic's input is summed with its cache reads and
    // writes). The ledger keeps uncached input apart from cache reads and
    // writes, as its total adds all three. Clamped like
    // `PricingInfo::input_cost`, so reads and writes never exceed the prompt.
    let prompt = u64::from(prompt_tokens);
    let cache_read = cached_tokens.unwrap_or(0).min(prompt);
    let cache_write = response
        .usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cache_creation_tokens)
        .map(u64::from)
        .unwrap_or(0)
        .min(prompt - cache_read);
    Some(lr_usage::LedgerEntry {
        requests: 1,
        input_tokens: prompt - cache_read - cache_write,
        output_tokens: response.usage.completion_tokens as u64,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        cost_usd: cost,
    })
}
#[cfg(test)]
mod streaming_repair_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_choices_of_a_stream_are_repaired_apart() {
        let mut repairers = HashMap::new();
        let mut texts = [String::new(), String::new()];
        for (index, content, finish_reason) in [
            (0, "{\"a\": ", None),
            (1, "I can't help ", None),
            (0, "\"x\ny", None),
            (1, "with that.", Some("stop")),
            (0, "\",", Some("stop")),
        ] {
            let mut choice = serde_json::from_value(json!({
                "index": index, "delta": {"content": content}, "finish_reason": finish_reason
            }))
            .unwrap();
            let actions = repair_choice(&mut repairers, &mut choice);
            let repaired = index == 0 && finish_reason.is_some();
            assert_eq!(!actions.is_empty(), repaired, "{index} {content}");
            texts[index].push_str(&choice.delta.content.unwrap_or_default());
        }
        assert_eq!(texts, [r#"{"a": "x\ny"}"#, "I can't help with that."]);
    }
}
#[cfg(test)]
mod response_cache_ledger_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn free_upstream_calls_consume_account_usage_but_local_cache_hits_do_not() {
        let mut response:lr_providers::CompletionResponse=serde_json::from_value(json!({"id":"reply","object":"chat.completion","created":1,"model":"m","provider":"p","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}})).unwrap();
        let upstream = upstream_ledger_entry(&response, 10, Some(3), 0.0).unwrap();
        assert_eq!(upstream.requests, 1);
        assert_eq!(upstream.input_tokens, 7);
        assert_eq!(upstream.output_tokens, 2);
        assert_eq!(upstream.cache_read_tokens, 3);
        response.extensions=Some([(lr_providers::response_cache::EXTENSION.into(),json!({"hit":true,"upstream_spend_usd":0.0,"billed_input_tokens":0,"billed_output_tokens":0}))].into_iter().collect());
        assert!(upstream_ledger_entry(&response, 10, Some(3), 0.0).is_none());
    }

    fn response_with_usage(usage: serde_json::Value) -> lr_providers::CompletionResponse {
        serde_json::from_value(json!({"id":"reply","object":"chat.completion","created":1,"model":"m","provider":"p","choices":[],"usage":usage})).unwrap()
    }

    /// The ledger's total adds input, cache reads and cache writes: each
    /// prompt token must be in exactly one of them, whatever the provider's
    /// own format.
    #[test]
    fn ledger_counts_every_prompt_token_once() {
        // OpenAI: `prompt_tokens` (1000) includes `cached_tokens` (800).
        let openai = response_with_usage(json!({
            "prompt_tokens": 1000, "completion_tokens": 50, "total_tokens": 1050,
            "prompt_tokens_details": {"cached_tokens": 800}
        }));
        let entry = upstream_ledger_entry(&openai, 1000, Some(800), 0.0).unwrap();
        assert_eq!(
            (
                entry.input_tokens,
                entry.cache_read_tokens,
                entry.cache_write_tokens
            ),
            (200, 800, 0)
        );
        assert_eq!(entry.total_tokens(), 1050);

        // Anthropic: input 100 excluding cache, read 2000, write 300; the
        // provider maps it to a whole prompt of 2400.
        let anthropic = response_with_usage(json!({
            "prompt_tokens": 2400, "completion_tokens": 10, "total_tokens": 2410,
            "prompt_tokens_details": {"cached_tokens": 2000, "cache_read_tokens": 2000,
                "cache_creation_tokens": 300}
        }));
        let entry = upstream_ledger_entry(&anthropic, 2400, Some(2000), 0.0).unwrap();
        assert_eq!(
            (
                entry.input_tokens,
                entry.cache_read_tokens,
                entry.cache_write_tokens
            ),
            (100, 2000, 300)
        );
        assert_eq!(entry.total_tokens(), 2410);

        // An estimate below the reported cache parts never goes negative.
        let entry = upstream_ledger_entry(&anthropic, 1000, Some(2000), 0.0).unwrap();
        assert_eq!(
            (
                entry.input_tokens,
                entry.cache_read_tokens,
                entry.cache_write_tokens
            ),
            (0, 1000, 0)
        );
    }
}
