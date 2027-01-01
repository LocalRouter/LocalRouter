//! Pre-LLM pipeline stages shared by the three LLM HTTP surfaces
//! (`/v1/chat/completions`, `/v1/responses`, `/v1/completions`).
//!
//! Each stage is callable independently today; a higher-level
//! `run_turn_pipeline` entry point lives in future work (Commits
//! 2–4 of the shared-pipeline refactor).
//!
//! Stage order (assembled by `chat_completions` and followed by the
//! other adapters):
//!
//! 1. `validate_request`          — schema + bounds checks
//! 2. `apply_model_access_checks` — strategy / auto-routing / firewall
//! 3. `run_prompt_compression`    — optional message compression
//! 4. `run_guardrails_scan`       — request-side safety scan
//! 5. `run_secret_scan_check`     — outbound secret-leak scan
//! 6. `check_rate_limits`         — per-client quota gate
//! 7. `convert_to_provider_request` — ChatCompletionRequest → CompletionRequest
//!
//! Extracted from `chat.rs` — move only, no logic change.
//! Visibility flips: `apply_firewall_request_edits` and
//! `build_flagged_text_preview` were private in chat.rs; they are
//! `pub(crate)` here only because of the file split.

use axum::Extension;

use super::helpers::get_client_with_strategy;
use crate::middleware::client_auth::ClientAuthContext;
use crate::middleware::error::{ApiErrorResponse, ApiResult};
use crate::state::{AppState, AuthContext};
use crate::types::{ChatCompletionRequest, ChatMessage, MessageContent};
use lr_providers::{
    ChatMessage as ProviderChatMessage, ChatMessageContent as ProviderMessageContent,
    CompletionRequest as ProviderCompletionRequest, ContentPart as ProviderContentPart,
    ImageUrl as ProviderImageUrl, PreComputedRouting,
};

/// Validate the chat completion request
pub(crate) fn validate_request(request: &ChatCompletionRequest) -> ApiResult<()> {
    if request.model.is_empty() {
        return Err(ApiErrorResponse::bad_request("model is required").with_param("model"));
    }

    if request.messages.is_empty() {
        return Err(
            ApiErrorResponse::bad_request("messages cannot be empty").with_param("messages")
        );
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

    // Validate top_k (LocalRouter extension, not in OpenAI API)
    if let Some(top_k) = request.top_k {
        if top_k == 0 {
            return Err(
                ApiErrorResponse::bad_request("top_k must be greater than 0").with_param("top_k"),
            );
        }
    }

    // Validate repetition_penalty (LocalRouter extension, not in OpenAI API)
    // Range: 0.0-2.0 (LocalRouter-specific constraint)
    if let Some(rep_penalty) = request.repetition_penalty {
        if !(0.0..=2.0).contains(&rep_penalty) {
            return Err(ApiErrorResponse::bad_request(
                "repetition_penalty must be between 0 and 2",
            )
            .with_param("repetition_penalty"));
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

    // Validate top_logprobs (requires logprobs to be true)
    if let Some(top_logprobs) = request.top_logprobs {
        if request.logprobs != Some(true) {
            return Err(
                ApiErrorResponse::bad_request("top_logprobs requires logprobs to be true")
                    .with_param("top_logprobs"),
            );
        }
        if top_logprobs > 20 {
            return Err(
                ApiErrorResponse::bad_request("top_logprobs must be between 0 and 20")
                    .with_param("top_logprobs"),
            );
        }
    }

    // Validate max_tokens and max_completion_tokens are not both set
    if request.max_tokens.is_some() && request.max_completion_tokens.is_some() {
        return Err(ApiErrorResponse::bad_request(
            "Cannot specify both max_tokens and max_completion_tokens",
        ));
    }

    if let Some(crate::types::ResponseFormat::JsonSchema { json_schema }) = &request.response_format
    {
        if json_schema.schema.as_ref().is_some_and(|s| !s.is_object()) {
            return Err(ApiErrorResponse::bad_request(
                "response_format schema must be a JSON object",
            )
            .with_param("response_format"));
        }
    }

    Ok(())
}

/// Apply user-edited fields from the firewall approval popup to the request.
///
/// Supports model params (temperature, max_tokens, etc.) and messages.
/// Used by both the model firewall and auto-router approval flows.
pub(crate) fn apply_firewall_request_edits(
    request: &mut ChatCompletionRequest,
    edits: &serde_json::Value,
) {
    if let Some(model) = edits.get("model").and_then(|v| v.as_str()) {
        request.model = model.to_string();
    }
    if let Some(v) = edits.get("temperature") {
        request.temperature = if v.is_null() {
            None
        } else {
            v.as_f64().map(|f| f as f32)
        };
    }
    if let Some(v) = edits.get("max_tokens") {
        request.max_tokens = if v.is_null() {
            None
        } else {
            v.as_u64().and_then(|n| u32::try_from(n).ok())
        };
    }
    if let Some(v) = edits.get("max_completion_tokens") {
        request.max_completion_tokens = if v.is_null() {
            None
        } else {
            v.as_u64().and_then(|n| u32::try_from(n).ok())
        };
    }
    if let Some(v) = edits.get("top_p") {
        request.top_p = if v.is_null() {
            None
        } else {
            v.as_f64().map(|f| f as f32)
        };
    }
    if let Some(v) = edits.get("frequency_penalty") {
        request.frequency_penalty = if v.is_null() {
            None
        } else {
            v.as_f64().map(|f| f as f32)
        };
    }
    if let Some(v) = edits.get("presence_penalty") {
        request.presence_penalty = if v.is_null() {
            None
        } else {
            v.as_f64().map(|f| f as f32)
        };
    }
    if let Some(v) = edits.get("seed") {
        request.seed = if v.is_null() { None } else { v.as_i64() };
    }
    // Messages editing
    if let Some(messages) = edits.get("messages") {
        if let Ok(parsed) = serde_json::from_value::<Vec<ChatMessage>>(messages.clone()) {
            request.messages = parsed;
        }
    }
    // Stop sequences
    if let Some(v) = edits.get("stop") {
        if !v.is_null() {
            request.stop = serde_json::from_value(v.clone()).ok();
        }
    }
}

/// All pre-LLM model-access checks, shared between `/v1/chat/completions`
/// and `/v1/responses`:
///
/// 1. Normalize the custom auto-router model name to `localrouter/auto`.
/// 2. The refusals ([`super::access::chat_model_access`]): client and
///    strategy, auto routing configured, strategy permission, model
///    allow-list, client mode. The Secret Scan boundary runs the same check
///    before it scans, and both run before any approval popup.
/// 3. Auto-router firewall approval popup (captures user edits and an
///    optional specific-model override, which is checked like step 2).
/// 4. Per-model firewall permission (edits applied to `request`).
///
/// Mutates `request` in-place when the user edits the request via the
/// firewall popup; returns `Err` if access is denied.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_model_access_checks(
    state: &AppState,
    auth: &AuthContext,
    client_auth: Option<&Extension<ClientAuthContext>>,
    session_id: &str,
    request: &mut ChatCompletionRequest,
    llm_guard: &mut super::monitor_helpers::LlmCallGuard,
    is_duplicate: bool,
    endpoint: &str,
    runs_mcp_via_llm: bool,
) -> ApiResult<()> {
    // Normalize auto model name: bare "auto" or custom model_name →
    // "localrouter/auto" so all downstream hardcoded checks work
    // consistently.
    request.model = super::access::normalized_model(state, &auth.api_key_id, &request.model);
    super::access::chat_model_access(state, &auth.api_key_id, &request.model)
        .map_err(|e| llm_guard.capture_err(e))?;

    // Auto-routing firewall check — only for explicit localrouter/auto requests.
    if request.model == "localrouter/auto" {
        if let Ok((client, strategy)) = get_client_with_strategy(state, &auth.api_key_id) {
            if let Some(auto_config) = &strategy.auto_config {
                // Show approval popup if permission is Ask, or if monitor
                // intercept overrides Allow → Ask.
                if auto_config.permission.is_enabled()
                    && (auto_config.permission.requires_approval()
                        || state.mcp_gateway.firewall_manager.should_intercept(
                            &client.id,
                            lr_mcp::gateway::firewall::InterceptCategory::Llm,
                        ))
                {
                    let is_mcp_via_llm = runs_mcp_via_llm
                        && client.is_mcp_via_llm()
                        && !lr_providers::replay::tools_disabled(request.extensions.as_ref());

                    let mut request_json = serde_json::to_value(&request)
                        .map(|mut v| {
                            if let Some(obj) = v.as_object_mut() {
                                obj.remove("stream");
                            }
                            v
                        })
                        .unwrap_or_default();

                    if is_mcp_via_llm {
                        let allowed = client
                            .mcp_permissions
                            .allowed_server_ids(&state.config_manager.get().mcp_servers);
                        match state
                            .mcp_via_llm_manager
                            .list_tools_for_preview(state.mcp_gateway.clone(), &client, allowed)
                            .await
                        {
                            Ok(tools) => {
                                if let Some(obj) = request_json.as_object_mut() {
                                    obj.insert("tools".to_string(), tools);
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "Auto-router firewall: failed to pre-fetch MCP tools: {}",
                                    e,
                                );
                            }
                        }
                    }

                    if let Some(req_edits) = request_auto_router_popup(
                        state,
                        auth,
                        client_auth,
                        session_id,
                        &client,
                        auto_config,
                        request_json,
                        is_mcp_via_llm,
                        endpoint,
                        llm_guard,
                    )
                    .await?
                    {
                        apply_firewall_request_edits(request, &req_edits);

                        let selected_model = req_edits.get("model").and_then(|v| v.as_str());
                        if let Some(model) = selected_model {
                            if model != "localrouter/auto" {
                                tracing::info!(
                                    "Auto-routing overridden by user: using model '{}'",
                                    model
                                );
                                request.model = model.to_string();
                            }
                        }
                        // A model chosen in the popup is held to the same
                        // rules as a requested one.
                        request.model = super::access::normalized_model(
                            state,
                            &auth.api_key_id,
                            &request.model,
                        );
                        super::access::chat_model_access(state, &auth.api_key_id, &request.model)
                            .map_err(|e| llm_guard.capture_err(e))?;
                    }
                }
            }
        }
    }

    // Per-model firewall permission (skipped for auto-routing, and for
    // MCP-via-LLM turns where the endpoint runs their own firewall pass,
    // `check_mcp_via_llm_model_firewall`, which shows the request with
    // the MCP tools injected).
    if request.model != "localrouter/auto" {
        let has_own_pass = runs_mcp_via_llm
            && client_auth
                .as_ref()
                .and_then(|ext| state.client_manager.get_client(&ext.0.client_id))
                .is_some_and(|c| {
                    c.is_mcp_via_llm()
                        && !lr_providers::replay::tools_disabled(request.extensions.as_ref())
                });

        let strategy_permission = get_client_with_strategy(state, &auth.api_key_id)
            .ok()
            .and_then(|(_, s)| s.auto_config.map(|ac| ac.permission));

        // A duplicate hop never prompts: the first hop already got the
        // user's answer for this request.
        if !has_own_pass && !is_duplicate {
            let firewall_edits = check_model_firewall_permission(
                state,
                client_auth.map(|e| &e.0),
                request,
                strategy_permission,
                session_id,
            )
            .await
            .map_err(|e| llm_guard.capture_err(e))?;

            if let Some(edits) = firewall_edits {
                apply_firewall_request_edits(request, &edits);
            }
        }
    }

    Ok(())
}

/// Show the auto-router approval popup for a request to `localrouter/auto`.
///
/// `request_json` is what the popup shows and lets the user edit. Returns
/// `Ok(Some(edits))` with the (possibly edited) request fields when the user
/// approves with edits, `Ok(None)` when approved unchanged, and a 403 when
/// denied. Shared by chat, responses and System One.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn request_auto_router_popup(
    state: &AppState,
    auth: &AuthContext,
    client_auth: Option<&Extension<ClientAuthContext>>,
    session_id: &str,
    client: &lr_config::Client,
    auto_config: &lr_config::AutoModelConfig,
    request_json: serde_json::Value,
    is_mcp_via_llm: bool,
    endpoint: &str,
    llm_guard: &mut super::monitor_helpers::LlmCallGuard,
) -> ApiResult<Option<serde_json::Value>> {
    use lr_mcp::gateway::firewall::FirewallApprovalAction;

    let models_preview = auto_config
        .prioritized_models
        .iter()
        .take(5)
        .map(|(p, m)| format!("{}/{}", p, m))
        .collect::<Vec<_>>()
        .join(", ");

    let auto_full_args = serde_json::json!({
        "candidate_models": auto_config.prioritized_models.iter()
            .map(|(p, m)| format!("{}/{}", p, m))
            .collect::<Vec<_>>(),
        "request": request_json,
    });

    let response = state
        .mcp_gateway
        .firewall_manager
        .request_auto_router_approval(
            client.id.clone(),
            client.name.clone(),
            models_preview,
            Some(auto_full_args),
            is_mcp_via_llm,
        )
        .await
        .map_err(|e| {
            ApiErrorResponse::internal_error(format!("Auto-router approval failed: {}", e))
        })
        .map_err(|e| llm_guard.capture_err(e))?;

    let ar_action_str = format!("{:?}", response.action);
    super::monitor_helpers::emit_firewall_decision(
        state,
        client_auth.map(|e| &e.0),
        Some(session_id),
        "auto_router",
        &auto_config.model_name,
        &ar_action_str,
        None,
    );

    match response.action {
        FirewallApprovalAction::AllowOnce
        | FirewallApprovalAction::AllowSession
        | FirewallApprovalAction::Allow1Minute
        | FirewallApprovalAction::Allow1Hour
        | FirewallApprovalAction::AllowPermanent => Ok(response
            .edited_arguments
            .as_ref()
            .map(|edits| edits.get("request").unwrap_or(edits).clone())),
        _ => {
            super::monitor_helpers::emit_access_denied_for_client(
                state,
                &auth.api_key_id,
                Some(session_id),
                "auto_routing_denied",
                endpoint,
                "Auto-routing denied by user",
                403,
            );
            Err(llm_guard.capture_err(ApiErrorResponse::forbidden("Auto-routing denied by user")))
        }
    }
}

/// The approvals of a request that is no chat turn (images, embeddings,
/// audio): the auto-router popup for `localrouter/auto`, else the model's own.
///
/// `request` is what the popup shows: metadata and text, no file contents.
/// These routes cannot apply edits made there, so an edited request is
/// refused instead of being sent as it was.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn approve_native_request(
    state: &AppState,
    auth: &AuthContext,
    client_auth: Option<&Extension<ClientAuthContext>>,
    session_id: &str,
    model: &str,
    request: serde_json::Value,
    endpoint: &str,
    llm_guard: &mut super::monitor_helpers::LlmCallGuard,
) -> ApiResult<()> {
    if lr_types::is_duplicate_hop() {
        return Ok(());
    }
    let (client, strategy) =
        get_client_with_strategy(state, &auth.api_key_id).map_err(|e| llm_guard.capture_err(e))?;
    let edits = if model == "localrouter/auto" {
        let Some(auto_config) = strategy.auto_config.as_ref().filter(|auto| {
            auto.permission.is_enabled()
                && (auto.permission.requires_approval()
                    || state.mcp_gateway.firewall_manager.should_intercept(
                        &client.id,
                        lr_mcp::gateway::firewall::InterceptCategory::Llm,
                    ))
        }) else {
            return Ok(());
        };
        request_auto_router_popup(
            state,
            auth,
            client_auth,
            session_id,
            &client,
            auto_config,
            request.clone(),
            false,
            endpoint,
            llm_guard,
        )
        .await?
    } else {
        check_model_firewall_for(
            state,
            client_auth.map(|e| &e.0),
            model,
            || std::future::ready(request.clone()),
            false,
            strategy
                .auto_config
                .as_ref()
                .map(|ac| ac.permission.clone()),
            session_id,
        )
        .await
        .map_err(|e| llm_guard.capture_err(e))?
    };
    if edits.is_some_and(|edits| changes_request(&request, &edits)) {
        return Err(llm_guard.capture_err(ApiErrorResponse::bad_request(format!(
            "The request was edited in the approval popup, which {endpoint} does not support: \
             send it again with the changes"
        ))));
    }
    Ok(())
}

/// Whether the popup's `edits` ask for anything other than `request`. The
/// editor also sends the chat fields it offers, empty when the request has
/// none, and writes `1.0` as `1`.
fn changes_request(request: &serde_json::Value, edits: &serde_json::Value) -> bool {
    use serde_json::Value;
    let Some(edits) = edits.as_object() else {
        return !edits.is_null();
    };
    edits
        .iter()
        .any(|(field, edited)| match (request.get(field), edited) {
            (None | Some(Value::Null), Value::Null) => false,
            (None, Value::Array(items)) => !items.is_empty(),
            (Some(Value::Number(before)), Value::Number(after)) => {
                before.as_f64() != after.as_f64()
            }
            (before, after) => before != Some(after),
        })
}

/// Check model firewall permission for LLM access
///
/// This enforces the model_permissions firewall for clients. When a model
/// has "Ask" permission, the request is held pending user approval.
pub(crate) async fn check_model_firewall_permission(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    request: &ChatCompletionRequest,
    strategy_permission: Option<lr_config::PermissionState>,
    session_id: &str,
) -> ApiResult<Option<serde_json::Value>> {
    check_model_firewall_for(
        state,
        client_context,
        &request.model,
        || std::future::ready(popup_request(request)),
        false,
        strategy_permission,
        session_id,
    )
    .await
}

/// `request` as the approval popup shows it.
fn popup_request(request: &ChatCompletionRequest) -> serde_json::Value {
    let mut shown = serde_json::to_value(request).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = shown.as_object_mut() {
        obj.remove("stream"); // not user-editable
    }
    shown
}

/// Model firewall pass for an MCP-via-LLM turn, shared by every endpoint that
/// hands a turn to the orchestrator.
///
/// `apply_model_access_checks` skips the per-model check for these clients so
/// that the approval popup can show the request as the model will receive it:
/// with the gateway's MCP tools injected. Edits the user makes in the popup
/// are applied to `request`, and `provider_request` is rebuilt from it so the
/// edits reach the provider. A no-op for `localrouter/auto`, whose approval
/// is the auto-router popup.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn check_mcp_via_llm_model_firewall(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    client: &lr_config::Client,
    strategy: &lr_config::Strategy,
    allowed_servers: &[String],
    request: &mut ChatCompletionRequest,
    provider_request: &mut ProviderCompletionRequest,
    session_id: &str,
) -> ApiResult<()> {
    if request.model == "localrouter/auto" {
        return Ok(());
    }

    let strategy_permission = strategy
        .auto_config
        .as_ref()
        .map(|ac| ac.permission.clone());

    let edits = check_model_firewall_for(
        state,
        client_context,
        &request.model,
        // Listing the tools starts the client's MCP servers.
        || async {
            let tools = state
                .mcp_via_llm_manager
                .list_tools_for_preview(state.mcp_gateway.clone(), client, allowed_servers.to_vec())
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(
                        "MCP via LLM: failed to pre-fetch tools for firewall popup: {}",
                        e
                    );
                    serde_json::json!([])
                });
            let mut shown = popup_request(request);
            if let Some(obj) = shown.as_object_mut() {
                obj.insert("tools".to_string(), tools);
            }
            shown
        },
        true,
        strategy_permission,
        session_id,
    )
    .await?;

    if let Some(edits) = edits {
        apply_firewall_request_edits(request, &edits);
        let mut rebuilt = convert_to_provider_request(request)?;
        rebuilt.pre_computed_routing = provider_request.pre_computed_routing.take();
        *provider_request = rebuilt;
    }
    Ok(())
}

/// The model permissions of the strategy `client` uses (`strategy_id`, the
/// strategy `validate_strategy_model_access` checks); none when it is
/// missing.
fn client_model_permissions(
    state: &AppState,
    client: &lr_config::Client,
) -> lr_config::ModelPermissions {
    state
        .config_manager
        .get()
        .strategies
        .iter()
        .find(|s| s.id == client.strategy_id)
        .map(|s| s.model_permissions.clone())
        .unwrap_or_default()
}

/// Per-model firewall check for any request shape.
///
/// `model` is the requested model (`provider/model` or a bare id);
/// `build_request` produces the body shown (and editable) in the approval
/// popup, and is only called when a popup is needed. Returns the user's
/// edits, if any.
pub(crate) async fn check_model_firewall_for<F: std::future::Future<Output = serde_json::Value>>(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    model: &str,
    build_request: impl FnOnce() -> F,
    is_mcp_via_llm: bool,
    strategy_permission: Option<lr_config::PermissionState>,
    session_id: &str,
) -> ApiResult<Option<serde_json::Value>> {
    use lr_mcp::gateway::access_control;
    use lr_mcp::gateway::firewall::FirewallApprovalAction;

    // If no client context, skip firewall (using API key auth without client)
    let Some(client_ctx) = client_context else {
        return Ok(None);
    };

    // Get enabled client (skip firewall for clients not in manager, e.g. internal-test)
    let Some(client) = state.client_manager.get_client(&client_ctx.client_id) else {
        return Ok(None);
    };
    if !client.credentials_active() {
        return Err(ApiErrorResponse::forbidden(
            "Client is disabled or its credential has expired",
        ));
    }

    // Skip firewall for localrouter/auto (handled during routing)
    if model == "localrouter/auto" {
        return Ok(None);
    }

    // Extract provider and model from request
    let (provider, model_id) = if let Some((prov, model)) = model.split_once('/') {
        (prov.to_string(), model.to_string())
    } else {
        // No provider specified - need to find which provider has this model
        let all_models = state.provider_registry.list_all_models_instant();

        // Collect all matching models to handle duplicates across providers
        let matching_models: Vec<_> = all_models
            .iter()
            .filter(|m| m.id.eq_ignore_ascii_case(model))
            .collect();

        // Get model_permissions from the client's strategy for provider disambiguation
        let strat_perms = client_model_permissions(state, &client);

        // Prefer a model from a provider where the strategy has permission
        let matching_model = matching_models
            .iter()
            .find(|m| strat_perms.resolve_model(&m.provider, &m.id).is_enabled())
            .or(matching_models.first())
            .ok_or_else(|| {
                ApiErrorResponse::not_found(format!("Model not found: {}", model))
                    .with_param("model")
            })?;

        (matching_model.provider.clone(), matching_model.id.clone())
    };

    // Get model_permissions from the client's strategy
    let strategy_model_permissions = client_model_permissions(state, &client);

    // Use unified check_needs_approval
    use lr_mcp::gateway::access_control::{FirewallCheckContext, FirewallCheckResult};

    let has_time_based_approval = state
        .model_approval_tracker
        .has_valid_approval(&client.id, &provider, &model_id);

    let ctx = FirewallCheckContext::Model {
        permissions: &strategy_model_permissions,
        provider: &provider,
        model_id: &model_id,
        has_time_based_approval,
    };

    // Override resolution with strategy-level auto_config.permission (Ask forces popup)
    // Then monitor intercept can further override Allow → Ask
    let result = {
        let mut r = access_control::check_needs_approval(&ctx);

        // Strategy permission "Ask" overrides Allow → Ask for all models —
        // except grants made from the popup itself: an explicit per-model Allow
        // ("Allow Permanent") or a still-valid time-based approval
        // ("Allow 1 Minute"/"Allow 1 Hour"). Without this carve-out those
        // popup buttons would be no-ops and every request would re-ask.
        let has_explicit_model_allow = strategy_model_permissions.model_entry(&provider, &model_id)
            == Some(lr_config::PermissionState::Allow);
        if r == FirewallCheckResult::Allow && !has_explicit_model_allow && !has_time_based_approval
        {
            if let Some(ref sp) = strategy_permission {
                if sp.requires_approval() {
                    tracing::info!(
                        "Strategy permission override: Allow → Ask for model {} (client={})",
                        model,
                        client.id
                    );
                    r = FirewallCheckResult::Ask;
                }
            }
        }

        // Monitor intercept: override Allow → Ask if intercept rule matches
        if r == FirewallCheckResult::Allow
            && state.mcp_gateway.firewall_manager.should_intercept(
                &client.id,
                lr_mcp::gateway::firewall::InterceptCategory::Llm,
            )
        {
            tracing::info!(
                "Monitor intercept: overriding Allow → Ask for model {} (client={})",
                model,
                client.id
            );
            FirewallCheckResult::Ask
        } else {
            r
        }
    };

    match result {
        FirewallCheckResult::Allow => {
            tracing::debug!("Model firewall: {} allowed for client {}", model, client.id);
            Ok(None)
        }
        FirewallCheckResult::Deny => {
            tracing::warn!("Model firewall: {} denied for client {}", model, client.id);
            Err(ApiErrorResponse::forbidden(format!(
                "Access denied: Model '{}' is not allowed for this client",
                model
            ))
            .with_param("model"))
        }
        FirewallCheckResult::Ask => {
            tracing::info!(
                "Model firewall: {} requires approval for client {}",
                model,
                client.id
            );

            // Capture the full request for the edit mode popup
            let full_request = build_request().await;

            // Request approval from the firewall manager
            let response = state
                .mcp_gateway
                .firewall_manager
                .request_model_approval(
                    client.id.clone(),
                    client.name.clone(),
                    model_id.clone(),
                    provider.clone(),
                    Some(120),
                    Some(full_request),
                    is_mcp_via_llm,
                )
                .await
                .map_err(|e| {
                    ApiErrorResponse::internal_error(format!("Firewall approval failed: {}", e))
                })?;

            super::monitor_helpers::emit_firewall_decision(
                state,
                client_context,
                Some(session_id),
                "model",
                model,
                &format!("{:?}", response.action),
                None,
            );
            let edited_arguments = response.edited_arguments;

            match response.action {
                FirewallApprovalAction::AllowOnce
                | FirewallApprovalAction::AllowSession
                | FirewallApprovalAction::Allow1Minute
                | FirewallApprovalAction::Allow1Hour
                | FirewallApprovalAction::AllowPermanent
                | FirewallApprovalAction::AllowCategories => {
                    tracing::info!(
                        "Model firewall: {} approved ({:?}) for client {}",
                        model,
                        response.action,
                        client.id
                    );
                    Ok(edited_arguments)
                }
                FirewallApprovalAction::Deny
                | FirewallApprovalAction::DenySession
                | FirewallApprovalAction::ReplaceSecrets
                | FirewallApprovalAction::ContinueWithRedaction
                | FirewallApprovalAction::RedactOnce
                | FirewallApprovalAction::DenyAlways
                | FirewallApprovalAction::BlockCategories
                | FirewallApprovalAction::Deny1Hour
                | FirewallApprovalAction::DisableClient => {
                    tracing::warn!(
                        "Model firewall: {} denied by user for client {}",
                        model,
                        client.id
                    );
                    Err(ApiErrorResponse::forbidden(format!(
                        "Access denied: Model '{}' was denied by user",
                        model
                    ))
                    .with_param("model"))
                }
            }
        }
    }
}

/// Merge per-client guardrail `category_actions` overrides on top of the global list.
///
/// The frontend stores per-client `category_actions` as a sparse override list —
/// only categories explicitly customized for the client appear there. Categories not
/// listed in the per-client list must inherit from the global config. Both lists may
/// also contain a special `__global` ("All Categories") fallback entry; the per-client
/// `__global` (if present) overrides the global `__global`.
///
/// Merge rule: per-client wins per-category; otherwise fall back to the global entry.
/// When the per-client list is `None`, the global list is returned unchanged.
pub fn merge_guardrail_category_actions(
    client_overrides: Option<&[lr_config::CategoryActionEntry]>,
    global_actions: &[lr_config::CategoryActionEntry],
) -> Vec<lr_config::CategoryActionEntry> {
    match client_overrides {
        None => global_actions.to_vec(),
        Some(client_entries) => {
            let mut merged: Vec<lr_config::CategoryActionEntry> = global_actions
                .iter()
                .filter(|g| !client_entries.iter().any(|c| c.category == g.category))
                .cloned()
                .collect();
            merged.extend(client_entries.iter().cloned());
            merged
        }
    }
}

/// Whether a merged category-action policy can never require an action, making
/// a safety-model call pointless.
///
/// This is true only when the `__global` ("All Categories") fallback is `allow`
/// *and* no other entry raises a category above it. Without a `__global` entry,
/// categories that aren't listed keep the engine's default action (`Ask`), so
/// the scan still has to run.
pub fn guardrails_allow_everything(actions: &[lr_config::CategoryActionEntry]) -> bool {
    let has_global_allow = actions
        .iter()
        .any(|e| e.category == lr_guardrails::GLOBAL_DEFAULT_CATEGORY && e.action == "allow");

    has_global_allow && actions.iter().all(|e| e.action == "allow")
}

/// The text compression may shorten: a message's content when it is text and
/// nothing else. `None` for a message without content (tool calls only) or
/// with an image or a file.
fn compressible_text(message: &ChatMessage) -> Option<String> {
    match message.content.as_ref()? {
        MessageContent::Text(text) => Some(text.clone()),
        MessageContent::Parts(parts) => parts
            .iter()
            .map(|part| match part {
                crate::types::ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|texts| texts.join("\n")),
    }
}

/// Put the compressor's output back into the conversation. Only text that
/// changed is replaced; tool calls, tool call ids, names, reasoning, images
/// and unchanged messages stay exactly as they are.
fn apply_compressed_messages(
    messages: &mut [ChatMessage],
    compressed: &[lr_compression::CompressedMessage],
) {
    if messages.len() != compressed.len() {
        tracing::warn!(
            "Prompt compression returned {} messages for {}; sending the original",
            compressed.len(),
            messages.len()
        );
        return;
    }
    for (message, compressed) in messages.iter_mut().zip(compressed) {
        if compressible_text(message).is_some_and(|text| text != compressed.content) {
            message.content = Some(MessageContent::Text(compressed.content.clone()));
        }
    }
}

/// Run prompt compression if enabled for this client.
/// Returns compressed messages or None if compression is not needed/enabled.
pub(crate) async fn run_prompt_compression(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    request: &ChatCompletionRequest,
    session_id: &str,
) -> Result<Option<lr_compression::CompressionResult>, String> {
    // Need compression engine
    let engine = state.compression_service.read().clone();
    let Some(engine) = engine else {
        return Ok(None);
    };

    let config = state.config_manager.get();

    if compression_enabled_for(state, client_context) != Some(true) {
        return Ok(None);
    }

    // Use global settings for all compression parameters
    let min_messages = config.prompt_compression.min_messages;
    let preserve_recent = config.prompt_compression.preserve_recent;
    let rate = config.prompt_compression.default_rate;
    let compress_system = config.prompt_compression.compress_system_prompt;
    let min_message_words = config.prompt_compression.min_message_words;
    let preserve_quoted = config.prompt_compression.preserve_quoted_text;
    let compression_notice = config.prompt_compression.compression_notice;

    // Check minimum message count
    if request.messages.len() < min_messages as usize {
        return Ok(None);
    }

    // One entry per message, so that positions (`preserve_recent`) match. A
    // message that is not plain text goes in empty: the engine neither
    // changes nor counts it.
    let messages: Vec<lr_compression::CompressedMessage> = request
        .messages
        .iter()
        .map(|m| lr_compression::CompressedMessage {
            role: m.role.clone(),
            content: compressible_text(m).unwrap_or_default(),
        })
        .collect();

    let comp_start = std::time::Instant::now();
    let result = engine
        .compress_messages(
            &messages,
            rate,
            preserve_recent,
            compress_system,
            min_message_words,
            preserve_quoted,
            compression_notice,
        )
        .await?;
    let comp_duration = comp_start.elapsed().as_millis() as u64;

    // Only a compression that saved tokens is recorded in the monitor
    if result.compressed_tokens < result.original_tokens {
        let reduction_pct =
            (1.0 - (result.compressed_tokens as f64 / result.original_tokens as f64)) * 100.0;
        super::monitor_helpers::emit_prompt_compression(
            state,
            client_context,
            Some(session_id),
            result.original_tokens as u64,
            result.compressed_tokens as u64,
            reduction_pct,
            comp_duration,
            "llmlingua",
        );
    }

    Ok(Some(result))
}

/// Whether prompt compression applies to this request: the per-client
/// override (`Some(true)`/`Some(false)`) wins over the global switch.
/// `None` when the client is unknown.
pub(crate) fn compression_enabled_for(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
) -> Option<bool> {
    let config = state.config_manager.get();
    match client_context {
        Some(client_ctx) => state
            .client_manager
            .get_client(&client_ctx.client_id)
            .map(|client| {
                client
                    .prompt_compression
                    .enabled
                    .unwrap_or(config.prompt_compression.enabled)
            }),
        None => Some(config.prompt_compression.enabled),
    }
}

/// Mutable references to every string value in a JSON document, in document
/// order. Keys, numbers, booleans and structure are never touched.
pub(crate) fn json_string_leaves(value: &mut serde_json::Value) -> Vec<&mut String> {
    fn walk<'a>(v: &'a mut serde_json::Value, out: &mut Vec<&'a mut String>) {
        match v {
            serde_json::Value::String(s) => out.push(s),
            serde_json::Value::Array(items) => {
                for item in items {
                    walk(item, out);
                }
            }
            serde_json::Value::Object(map) => {
                for (_, item) in map.iter_mut() {
                    walk(item, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, &mut out);
    out
}

/// Token savings from compressing a System One `state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StateCompressionStats {
    pub original_tokens: u64,
    pub compressed_tokens: u64,
    pub duration_ms: u64,
}

/// Compress the text in a System One request's `state` with LLMLingua-2.
///
/// Only `state` is compressed: question instructions and option/level
/// descriptions define the decision and are left verbatim. A string state is
/// compressed as one text; in a structured state each string value is
/// compressed on its own, so keys, numbers and nesting survive. Uses the
/// same enable switches and settings as chat compression; the chat-only
/// `min_messages` / `preserve_recent` settings do not apply.
///
/// Returns `Ok(None)` when compression is off or nothing changed. On error
/// the request is left untouched.
pub(crate) async fn run_systemone_state_compression(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    request: &mut lr_providers::SystemOneRequest,
    session_id: &str,
) -> Result<Option<StateCompressionStats>, String> {
    // Decisions message envelopes contain image URLs/roles: never compress these as text.
    if request.decisions.is_some() && !request.state.is_string() {
        return Ok(None);
    }
    let Some(engine) = state.compression_service.read().clone() else {
        return Ok(None);
    };
    if compression_enabled_for(state, client_context) != Some(true) {
        return Ok(None);
    }
    let settings = state.config_manager.get().prompt_compression.clone();

    let mut leaves = json_string_leaves(&mut request.state);
    if leaves.is_empty() {
        return Ok(None);
    }
    let texts: Vec<String> = leaves.iter().map(|s| (**s).clone()).collect();
    let result = engine
        .compress_texts(
            &texts,
            settings.default_rate,
            settings.min_message_words,
            settings.preserve_quoted_text,
            settings.compression_notice,
        )
        .await?;

    let stats = apply_state_compression(
        &mut leaves,
        result.outputs,
        result.original_tokens,
        result.compressed_tokens,
        result.duration_ms,
    );
    if let Some(stats) = stats {
        let reduction_pct = if stats.original_tokens > 0 {
            (1.0 - stats.compressed_tokens as f64 / stats.original_tokens as f64) * 100.0
        } else {
            0.0
        };
        super::monitor_helpers::emit_prompt_compression(
            state,
            client_context,
            Some(session_id),
            stats.original_tokens,
            stats.compressed_tokens,
            reduction_pct,
            stats.duration_ms,
            "llmlingua",
        );
        if stats.original_tokens > stats.compressed_tokens {
            state.metrics_collector.record_feature_event(
                "feature_compression",
                stats.original_tokens - stats.compressed_tokens,
                0.0,
            );
        }
    }
    Ok(stats)
}

/// Write compressed outputs back into the string leaves. Returns stats only
/// when at least one leaf changed and the result is not longer than before.
pub(crate) fn apply_state_compression(
    leaves: &mut [&mut String],
    outputs: Vec<Option<String>>,
    original_tokens: usize,
    compressed_tokens: usize,
    duration_ms: u64,
) -> Option<StateCompressionStats> {
    if compressed_tokens >= original_tokens || outputs.iter().all(Option::is_none) {
        return None;
    }
    for (leaf, out) in leaves.iter_mut().zip(outputs) {
        if let Some(text) = out {
            **leaf = text;
        }
    }
    Some(StateCompressionStats {
        original_tokens: original_tokens as u64,
        compressed_tokens: compressed_tokens as u64,
        duration_ms,
    })
}

pub(crate) async fn run_guardrails_scan(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    request: &ChatCompletionRequest,
    session_id: &str,
) -> ApiResult<Option<lr_guardrails::SafetyCheckResult>> {
    let Some(client_ctx) = client_context else {
        return Ok(None);
    };
    let body = serde_json::to_value(request).unwrap_or_default();
    let (body, _) = crate::documents::scan_projection(&body).map_err(ApiErrorResponse::from)?;
    Ok(guardrails_scan_request(
        state,
        &client_ctx.client_id,
        &request.model,
        &body,
        Some(session_id),
    )
    .await)
}

/// Request-side guardrail scan against a raw request body.
///
/// Format-agnostic: it takes the request JSON, so the gateway (OpenAI chat
/// shape) and the HTTPS/WebSocket proxy (Anthropic Messages or OpenAI Responses
/// shape) share one implementation — including the monitor events and the
/// per-client category-action resolution. The shared text extractor understands
/// all of those shapes.
///
/// Returns `None` when the request is clear or guardrails don't apply, and
/// `Some(result)` with the flagged categories that still need handling.
pub async fn guardrails_scan_request(
    state: &AppState,
    client_id: &str,
    model: &str,
    request_json: &serde_json::Value,
    session_id: Option<&str>,
) -> Option<lr_guardrails::SafetyCheckResult> {
    guardrails_scan(
        state,
        client_id,
        model,
        GuardrailInput::Body(request_json),
        session_id,
    )
    .await
}

/// What a guardrail scan reads: a whole request body, or the texts already
/// extracted from one (the projection of a streamed proxy request, built by
/// [`lr_guardrails::text_extractor::RequestTextProjection`]). Both give the
/// same verdicts, monitor events and popups for the same request.
#[derive(Debug, Clone, Copy)]
pub enum GuardrailInput<'a> {
    Body(&'a serde_json::Value),
    Texts(&'a [lr_guardrails::text_extractor::ExtractedText]),
}

impl<'a> GuardrailInput<'a> {
    fn texts(self) -> std::borrow::Cow<'a, [lr_guardrails::text_extractor::ExtractedText]> {
        match self {
            Self::Body(body) => {
                std::borrow::Cow::Owned(lr_guardrails::text_extractor::extract_request_text(body))
            }
            Self::Texts(texts) => std::borrow::Cow::Borrowed(texts),
        }
    }
}

/// [`guardrails_scan_request`] for either kind of [`GuardrailInput`].
pub async fn guardrails_scan(
    state: &AppState,
    client_id: &str,
    model: &str,
    input: GuardrailInput<'_>,
    session_id: Option<&str>,
) -> Option<lr_guardrails::SafetyCheckResult> {
    let client_ctx = ClientAuthContext {
        client_id: client_id.to_string(),
    };
    let client_context = Some(&client_ctx);

    let engine = state.safety_engine.read().clone()?;

    if !engine.has_models() {
        return None;
    }

    let config = state.config_manager.get();
    let client = match state.client_manager.get_client(&client_ctx.client_id) {
        Some(c) if c.credentials_active() => c,
        Some(_) => return None,
        None => {
            // Client not found (e.g. internal-test) — no guardrails
            return None;
        }
    };

    if !config.guardrails.scan_requests {
        return None;
    }

    // Resolve effective category actions: per-client override merged over global default.
    let effective_category_actions = merge_guardrail_category_actions(
        client.guardrails.category_actions.as_deref(),
        &config.guardrails.category_actions,
    );

    if effective_category_actions.is_empty() {
        return None;
    }

    // "GuardRails off" is expressed in the UI as All Categories → Allow (the
    // `enabled` master toggle is a deserialize-only migration shim). A policy
    // that resolves every category to Allow can never flag anything, so running
    // the safety model would burn a full local LLM call whose verdict is
    // discarded a few lines below. Skip it — no model call, no monitor event.
    if guardrails_allow_everything(&effective_category_actions) {
        return None;
    }

    // Check for time-based guardrail bypass (unless monitor intercept overrides)
    if state
        .guardrail_approval_tracker
        .has_valid_bypass(&client.id)
        && !state.mcp_gateway.firewall_manager.should_intercept(
            &client.id,
            lr_mcp::gateway::firewall::InterceptCategory::Guardrails,
        )
    {
        tracing::debug!(
            "Guardrail check skipped: client {} has active bypass",
            client.id
        );
        return None;
    }

    let started = std::time::Instant::now();
    let result = match input {
        GuardrailInput::Body(body) => engine.check_input(body).await,
        GuardrailInput::Texts(texts) => engine.check_texts(texts).await,
    };
    let latency_ms = started.elapsed().as_millis() as u64;

    if result.is_safe {
        return None;
    }

    // Apply category action overrides
    let overrides: Vec<(String, lr_guardrails::CategoryAction)> = effective_category_actions
        .iter()
        .filter_map(|entry| {
            let action: lr_guardrails::CategoryAction =
                serde_json::from_value(serde_json::Value::String(entry.action.clone())).ok()?;
            Some((entry.category.clone(), action))
        })
        .collect();
    let result = result.apply_client_category_overrides(&overrides);
    if result.is_safe {
        return None;
    }

    // Only flagged requests are recorded in the monitor
    let flagged_cats: Vec<lr_monitor::FlaggedCategory> = result
        .actions_required
        .iter()
        .map(|a| lr_monitor::FlaggedCategory {
            category: a.category.to_string(),
            confidence: a.confidence.unwrap_or(0.0) as f64,
            action: format!("{:?}", a.action),
        })
        .collect();
    let text_preview = input
        .texts()
        .first()
        .map(|t| t.text.clone())
        .unwrap_or_default();
    super::monitor_helpers::record_guardrail_scan(
        state,
        client_context,
        session_id,
        "request",
        &text_preview,
        vec!["guardrails".to_string()],
        flagged_cats,
        "ask",
        latency_ms,
    );

    tracing::info!(
        "Safety check: {} flagged categories for client {} (model: {})",
        result.actions_required.len(),
        client.id,
        model,
    );

    Some(result)
}

/// Handle guardrail approval popup for detected violations
pub(crate) async fn handle_guardrail_approval(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    request: &ChatCompletionRequest,
    result: lr_guardrails::SafetyCheckResult,
    scan_direction: &str,
    llm_event_id: &str,
) -> ApiResult<()> {
    let session_id = state
        .monitor_store
        .get(llm_event_id)
        .and_then(|e| e.session_id);
    let Some(client_ctx) = client_context else {
        return Ok(());
    };
    let body = guardrail_popup_body(request);
    handle_guardrail_result(
        state,
        &client_ctx.client_id,
        &request.model,
        &body,
        result,
        scan_direction,
        session_id.as_deref(),
    )
    .await
}

/// The request as the approval popup describes it: the text the scan
/// judged, with text attachments decoded as [`run_guardrails_scan`]
/// projected them (outside the request scope, so an undecodable attachment
/// is not reported twice).
pub(crate) fn guardrail_popup_body(request: &ChatCompletionRequest) -> serde_json::Value {
    let body = serde_json::to_value(request).unwrap_or_default();
    if !crate::documents::has_file_parts(&body) {
        return body;
    }
    lr_types::secret_context::sync_scope(None, || {
        crate::documents::scan_projection(&body).map(|(projection, _)| projection)
    })
    .unwrap_or(body)
}

/// Apply a flagged [`lr_guardrails::SafetyCheckResult`]: silently block, notify,
/// or raise the approval popup. Body-shape agnostic, so the gateway and the
/// HTTPS proxy share one implementation.
pub async fn handle_guardrail_result(
    state: &AppState,
    client_id: &str,
    model: &str,
    request_json: &serde_json::Value,
    result: lr_guardrails::SafetyCheckResult,
    scan_direction: &str,
    session_id: Option<&str>,
) -> ApiResult<()> {
    handle_guardrail_outcome(
        state,
        client_id,
        model,
        GuardrailInput::Body(request_json),
        result,
        scan_direction,
        session_id,
    )
    .await
}

/// [`handle_guardrail_result`] for either kind of [`GuardrailInput`].
pub async fn handle_guardrail_outcome(
    state: &AppState,
    client_id: &str,
    model: &str,
    input: GuardrailInput<'_>,
    result: lr_guardrails::SafetyCheckResult,
    scan_direction: &str,
    session_id: Option<&str>,
) -> ApiResult<()> {
    use lr_mcp::gateway::firewall::{FirewallApprovalAction, GuardrailApprovalDetails};

    let client_ctx = ClientAuthContext {
        client_id: client_id.to_string(),
    };
    let client_context = Some(&client_ctx);

    // One flagged category set to "block" refuses the request without a
    // popup, whatever the other flagged categories are set to.
    if result.has_block() {
        tracing::info!("Guardrail: blocking request (a flagged category is set to block)");
        return Err(ApiErrorResponse::forbidden(
            "Request blocked by safety guardrails".to_string(),
        ));
    }

    // If only notifications are needed (no Ask actions), don't block
    if !result.needs_approval() {
        return Ok(());
    }

    // Use unified check for time-based bypass/denial
    use lr_mcp::gateway::access_control::{FirewallCheckContext, FirewallCheckResult};

    let client = state.client_manager.get_client(client_id);

    let ctx = FirewallCheckContext::Guardrail {
        has_time_based_bypass: state.guardrail_approval_tracker.has_valid_bypass(client_id),
        has_time_based_denial: state.guardrail_denial_tracker.has_valid_denial(client_id),
        category_actions_empty: client
            .as_ref()
            .map(|c| {
                c.guardrails
                    .category_actions
                    .as_ref()
                    .is_none_or(|a| a.is_empty())
                    && state
                        .config_manager
                        .get()
                        .guardrails
                        .category_actions
                        .is_empty()
            })
            .unwrap_or(true),
    };

    // Monitor intercept: override Allow → Ask for guardrails
    let guardrail_result = {
        let r = lr_mcp::gateway::access_control::check_needs_approval(&ctx);
        if r == FirewallCheckResult::Allow
            && state.mcp_gateway.firewall_manager.should_intercept(
                client_id,
                lr_mcp::gateway::firewall::InterceptCategory::Guardrails,
            )
        {
            tracing::info!(
                "Monitor intercept: overriding Allow → Ask for guardrails (client={})",
                client_id
            );
            FirewallCheckResult::Ask
        } else {
            r
        }
    };

    match guardrail_result {
        FirewallCheckResult::Allow => {
            tracing::debug!(
                "Guardrail: bypassed for client {} (time-based or empty categories)",
                client_id
            );
            return Ok(());
        }
        FirewallCheckResult::Deny => {
            tracing::info!(
                "Guardrail: auto-denying request for client {} (active denial)",
                client_id
            );
            return Err(ApiErrorResponse::forbidden(
                "Request blocked by safety guardrails (auto-denied)",
            ));
        }
        FirewallCheckResult::Ask => {
            // Fall through to popup
        }
    }

    let client_name = client
        .as_ref()
        .map(|c| c.name.clone())
        .unwrap_or_else(|| client_id.to_string());

    // Extract the scanned text for display in the approval popup
    let flagged_text = build_flagged_text_preview(&input.texts());

    let details = GuardrailApprovalDetails {
        verdicts: result
            .verdicts
            .iter()
            .map(|v| serde_json::to_value(v).unwrap_or_default())
            .collect(),
        actions_required: result
            .actions_required
            .iter()
            .map(|a| serde_json::to_value(a).unwrap_or_default())
            .collect(),
        total_duration_ms: result.total_duration_ms,
        scan_direction: scan_direction.to_string(),
        flagged_text,
    };

    let preview = result
        .actions_required
        .iter()
        .map(|a| {
            format!(
                "[{:?}] {} (confidence: {:.2})",
                a.action,
                a.category,
                a.confidence.unwrap_or(0.0)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let response = state
        .mcp_gateway
        .firewall_manager
        .request_guardrail_approval(
            client_id.to_string(),
            client_name,
            model.to_string(),
            "guardrails".to_string(),
            details,
            preview,
        )
        .await
        .map_err(|e| {
            ApiErrorResponse::internal_error(format!("Guardrail approval failed: {}", e))
        })?;

    let action_str = format!("{:?}", response.action);
    super::monitor_helpers::emit_firewall_decision(
        state,
        client_context,
        session_id,
        "guardrail",
        model,
        &action_str,
        None,
    );

    match response.action {
        FirewallApprovalAction::AllowOnce
        | FirewallApprovalAction::AllowSession
        | FirewallApprovalAction::Allow1Minute
        | FirewallApprovalAction::Allow1Hour
        | FirewallApprovalAction::AllowPermanent
        | FirewallApprovalAction::AllowCategories => {
            tracing::info!("Guardrail: request approved for client {}", client_id);
            Ok(())
        }
        FirewallApprovalAction::Deny
        | FirewallApprovalAction::DenySession
        | FirewallApprovalAction::ReplaceSecrets
        | FirewallApprovalAction::ContinueWithRedaction
        | FirewallApprovalAction::RedactOnce
        | FirewallApprovalAction::DenyAlways
        | FirewallApprovalAction::BlockCategories
        | FirewallApprovalAction::Deny1Hour
        | FirewallApprovalAction::DisableClient => {
            tracing::warn!("Guardrail: request denied for client {}", client_id);
            Err(ApiErrorResponse::forbidden(
                "Request blocked by safety check",
            ))
        }
    }
}

/// Whether a scanned request may proceed past guardrails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardrailScanOutcome {
    /// Nothing flagged, guardrails don't apply, or the user approved.
    Allow,
    /// The request must not reach the provider; carries the client-facing reason.
    Deny(String),
}

/// Scan one outbound request body against the configured guardrails and apply
/// the resolved category actions, including the approval popup.
///
/// This is the single-call form of [`guardrails_scan_request`] +
/// [`handle_guardrail_result`], for callers outside the gateway pipeline (the
/// HTTPS/WebSocket proxy) that just need an allow/deny verdict. Mirrors
/// [`scan_request_for_secrets`].
pub async fn scan_request_for_guardrails(
    state: &AppState,
    client_id: &str,
    model: &str,
    body: &serde_json::Value,
    session_id: Option<&str>,
) -> GuardrailScanOutcome {
    scan_for_guardrails(
        state,
        client_id,
        model,
        GuardrailInput::Body(body),
        session_id,
    )
    .await
}

/// [`scan_request_for_guardrails`] for either kind of [`GuardrailInput`]:
/// the streamed proxy path passes the projection it built while the body
/// arrived.
pub async fn scan_for_guardrails(
    state: &AppState,
    client_id: &str,
    model: &str,
    input: GuardrailInput<'_>,
    session_id: Option<&str>,
) -> GuardrailScanOutcome {
    let Some(result) = guardrails_scan(state, client_id, model, input, session_id).await else {
        return GuardrailScanOutcome::Allow;
    };

    match handle_guardrail_outcome(
        state, client_id, model, input, result, "request", session_id,
    )
    .await
    {
        Ok(()) => GuardrailScanOutcome::Allow,
        Err(e) => GuardrailScanOutcome::Deny(e.error.error.message),
    }
}

/// Build a truncated text preview from extracted texts for the guardrail approval popup.
/// Shows the last user message (most relevant) truncated to a reasonable size.
pub(crate) fn build_flagged_text_preview(
    texts: &[lr_guardrails::text_extractor::ExtractedText],
) -> String {
    const MAX_LEN: usize = 500;

    // Prefer the last user message as the most relevant context
    let best = texts
        .iter()
        .rev()
        .find(|t| t.label.starts_with("user"))
        .or_else(|| texts.last());

    match best {
        Some(t) => {
            let prefix = format!("[{}] ", t.label);
            let available = MAX_LEN.saturating_sub(prefix.len());
            if t.text.len() <= available {
                format!("{}{}", prefix, t.text)
            } else {
                // Find a safe char boundary to avoid panicking on multi-byte UTF-8
                let mut safe_end = available.saturating_sub(3).min(t.text.len());
                while safe_end > 0 && !t.text.is_char_boundary(safe_end) {
                    safe_end -= 1;
                }
                format!("{}{}...", prefix, &t.text[..safe_end])
            }
        }
        None => String::new(),
    }
}

/// Check outbound request for leaked secrets and handle based on configured action.
///
/// Runs before the guardrails, so that nothing is sent to a safety model
/// before the user has decided about it.
/// If action=Ask, blocks the request and shows a popup for user decision.
/// If action=Notify, allows the request but emits a notification event.
pub(crate) async fn run_secret_scan_check(
    state: &AppState,
    client_ctx: Option<&ClientAuthContext>,
    request: &mut ChatCompletionRequest,
    session_id: &str,
) -> ApiResult<()> {
    let Some(client_ctx) = client_ctx else {
        return Ok(());
    };
    let Ok(mut original) = serde_json::to_value(&*request) else {
        secret_scan_warning(
            state,
            &client_ctx.client_id,
            Some(session_id),
            "Secret Scan could not serialize this request; content forwarded",
        );
        return Ok(());
    };
    if let Some(context) = lr_types::secret_context::current() {
        crate::documents::protect_text_files_async(&mut original, &context)
            .await
            .map_err(ApiErrorResponse::from)?;
        lr_types::secret_context::prepare(&context, &mut original)
            .await
            .map_err(ApiErrorResponse::from)?;
        match serde_json::from_value(original.clone()) {
            Ok(candidate) => *request = candidate,
            Err(_) => {
                context.protection_diagnostic(
                    "Masked request could not be represented; original request forwarded",
                );
                original = serde_json::to_value(&*request).unwrap_or_default();
            }
        }
    }
    let (body, _) =
        crate::documents::scan_projection(&original).unwrap_or_else(|_| (original.clone(), true));
    match scan_request_for_secrets_with_source(
        state,
        &client_ctx.client_id,
        &request.model,
        &body,
        None,
        Some(session_id),
    )
    .await
    {
        SecretScanOutcome::Allow => Ok(()),
        SecretScanOutcome::Redact(redaction) => {
            crate::documents::redact_text_files(&mut original, &redaction)
                .map_err(ApiErrorResponse::from)?;
            redaction.apply(&mut original);
            match serde_json::from_value(original) {
                Ok(candidate) => *request = candidate,
                Err(_) => secret_scan_warning(
                    state,
                    &client_ctx.client_id,
                    Some(session_id),
                    "Redacted request could not be represented; original request forwarded",
                ),
            }
            Ok(())
        }
        SecretScanOutcome::Deny(_) => Err(lr_types::AppError::SecretScanDenied.into()),
    }
}

/// Whether a scanned request may proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretScanOutcome {
    /// No secrets found, action is Notify/Off, or the user approved.
    Allow,
    /// Apply this in-memory plan to the outbound payload before forwarding.
    Redact(lr_secret_scanner::redaction::Redaction),
    /// The request must not reach the provider; carries the client-facing reason.
    Deny(String),
}

/// Scan one outbound request body for leaked secrets and apply the configured
/// action. Format-agnostic: it takes the raw request JSON, so the gateway
/// (OpenAI chat shape) and the HTTPS/WebSocket proxy (Anthropic Messages or
/// OpenAI Responses shape) share one implementation — including the monitor
/// events, the approval popup, and the per-client action override.
///
/// The scan of a large request runs on the blocking pool: it takes some
/// milliseconds for each 100 KB of text.
pub async fn scan_request_for_secrets(
    state: &AppState,
    client_id: &str,
    model: &str,
    body: &serde_json::Value,
) -> SecretScanOutcome {
    scan_request_for_secrets_with_source(state, client_id, model, body, None, None).await
}

/// Metadata only: unavailable inspection must never become a request denial.
pub fn secret_scan_warning(
    state: &AppState,
    client_id: &str,
    session: Option<&str>,
    message: &str,
) {
    if let Some(context) = lr_types::secret_context::current() {
        context.protection_diagnostic(message);
    } else {
        super::monitor_helpers::record_secret_scan(
            state,
            Some(&ClientAuthContext {
                client_id: client_id.into(),
            }),
            session,
            message,
            0,
            0,
            serde_json::json!([]),
            "protect_warning",
            0,
        );
    }
}

/// Native proxy requests already know their provider before scanning.
pub async fn scan_request_for_secrets_with_source(
    state: &AppState,
    client_id: &str,
    model: &str,
    body: &serde_json::Value,
    source_hint: Option<&str>,
    session_id: Option<&str>,
) -> SecretScanOutcome {
    if lr_types::secret_context::current().is_some_and(|context| context.scanned()) {
        return SecretScanOutcome::Allow;
    }
    scan_request_for_secrets_fresh(state, client_id, model, body, source_hint, session_id).await
}

/// Scan new tool content or approval edits even after initial ingress was scanned.
pub async fn scan_request_for_secrets_fresh(
    state: &AppState,
    client_id: &str,
    model: &str,
    body: &serde_json::Value,
    source_hint: Option<&str>,
    session_id: Option<&str>,
) -> SecretScanOutcome {
    let outcome = scan_by_policy(state, client_id, model, body, source_hint, session_id).await;
    // Where nothing can be restored later (batches), the request has no vault
    // to mask known secrets: they are taken out instead.
    if lr_types::secret_context::current().is_some() || !state.known_secrets.in_use() {
        return outcome;
    }
    let known = known_secrets_in(state, client_id, body);
    match outcome {
        SecretScanOutcome::Allow if !known.is_empty() => SecretScanOutcome::Redact(known),
        SecretScanOutcome::Redact(mut redaction) => {
            redaction.extend(known);
            SecretScanOutcome::Redact(redaction)
        }
        outcome => outcome,
    }
}

/// The known secrets in the text of `body`, without those the client marked
/// as not a secret.
fn known_secrets_in(
    state: &AppState,
    client_id: &str,
    body: &serde_json::Value,
) -> lr_secret_scanner::redaction::Redaction {
    let mut redaction = lr_secret_scanner::redaction::Redaction::default();
    for text in lr_guardrails::text_extractor::extract_request_text(body) {
        for range in state.known_secrets.find(&text.text) {
            let value = &text.text[range];
            let exempt = crate::secret_policies::exemptions(
                &state.config_manager,
                &state.secret_dismissal_cache,
                client_id,
                &[value],
            );
            if exempt != [true] {
                redaction.add(value);
            }
        }
    }
    redaction
}

/// Detect secrets and carry out the client's Secret Scan action. Known
/// secrets are left to the caller's vault.
pub(crate) async fn scan_by_policy(
    state: &AppState,
    client_id: &str,
    model: &str,
    body: &serde_json::Value,
    source_hint: Option<&str>,
    session_id: Option<&str>,
) -> SecretScanOutcome {
    // Standalone scans still need one identity shared by the scan and all of
    // its approval decisions. Gateway/proxy callers supply the parent request.
    let fallback_session = uuid::Uuid::new_v4().to_string();
    let session_id = session_id.unwrap_or(&fallback_session);
    let client = state.client_manager.get_client(client_id);
    // The policy context: effective action, bypass, scanner and remembered
    // decisions. Shared with the streamed request path.
    let Some(policy) = stream_scan::SecretScanPolicy::resolve(state, client_id, session_id) else {
        return SecretScanOutcome::Allow;
    };
    let effective_action = policy.action.clone();
    let bypass = policy.bypass;
    let scanner = policy.scanner.clone();

    let inspected = if lr_types::secret_context::is_large(body) {
        let state = state.clone();
        let (client_id, model) = (client_id.to_owned(), model.to_owned());
        let source_hint = source_hint.map(str::to_owned);
        let body = body.clone();
        lr_types::spawn_blocking_traced(move || {
            inspect_for_secrets(
                &state,
                &client_id,
                &model,
                &body,
                source_hint.as_deref(),
                &policy,
            )
        })
        .await
    } else {
        Ok(inspect_for_secrets(
            state,
            client_id,
            model,
            body,
            source_hint,
            &policy,
        ))
    };
    let inspected = inspected.unwrap_or_else(|e| {
        tracing::error!("Secret scan failed: {e}");
        secret_scan_warning(
            state,
            client_id,
            Some(session_id),
            "Secret Scan failed on this request; content forwarded",
        );
        None
    });
    let Some(SecretInspection {
        texts,
        result,
        mut popup_details,
        mut redaction,
        dismissed_count,
        scan_latency,
    }) = inspected
    else {
        return SecretScanOutcome::Allow;
    };

    // The event store masks only secrets selected for redaction. Notify/allowed
    // findings retain their actual content for local inspection.
    let monitor_preview = texts.first().map(|t| t.text.clone()).unwrap_or_default();

    if result.findings.is_empty()
        || (bypass && effective_action != lr_config::SecretScanAction::Redact)
    {
        if dismissed_count > 0 {
            tracing::debug!(
                "Secret scan: {dismissed_count} finding(s) ignored by client {client_id}'s dismissed-secret list"
            );
        }
        return if redaction.is_empty() {
            SecretScanOutcome::Allow
        } else {
            SecretScanOutcome::Redact(redaction)
        };
    }

    // Non-empty findings above guarantee a popup payload was built.
    let mut popup_details = popup_details.take().expect("findings have popup details");
    popup_details.findings.retain(|summary| {
        result
            .findings
            .iter()
            .any(|f| f.raw_text == summary.raw_text)
    });

    tracing::info!(
        "Secret scan found {} potential secrets in request from client {}",
        result.findings.len(),
        client_id
    );

    let action_name = format!("{:?}", effective_action).to_lowercase();
    // Only scans with findings are recorded in the monitor
    let client_ctx = ClientAuthContext {
        client_id: client_id.to_string(),
    };

    let outcome = match effective_action {
        lr_config::SecretScanAction::Redact => {
            let Some(context) = lr_types::secret_context::current() else {
                secret_scan_warning(
                    state,
                    client_id,
                    Some(session_id),
                    "Secret replacement unsupported on this transport; request forwarded unchanged",
                );
                return SecretScanOutcome::Allow;
            };
            // Writes to the system keychain.
            let found: Vec<_> = result.findings.iter().map(|f| f.raw_text.clone()).collect();
            let registered = lr_types::spawn_blocking_traced(move || {
                context.register_all(&found.iter().map(String::as_str).collect::<Vec<_>>())
            })
            .await;
            if !matches!(registered, Ok(Ok(()))) {
                secret_scan_warning(
                    state,
                    client_id,
                    Some(session_id),
                    "Secret mapping could not be stored; request forwarded with incomplete coverage",
                );
            }
            SecretScanOutcome::Allow
        }
        lr_config::SecretScanAction::Notify => {
            // Open the standalone secret-scan popup in notify-only mode (the
            // same window the Ask action uses, so it shows even when the main
            // window is closed). Non-blocking: the request proceeds regardless.
            let client_name = client
                .as_ref()
                .map(|c| c.name.clone())
                .unwrap_or_else(|| client_id.to_string());
            let preview = secret_scan_popup_preview(&popup_details);
            state.mcp_gateway.firewall_manager.notify_secret_scan(
                client_id.to_string(),
                client_name,
                model.to_string(),
                popup_details,
                preview,
            );
            SecretScanOutcome::Allow
        }
        lr_config::SecretScanAction::Ask => {
            handle_secret_scan_approval(state, &client_ctx, model, popup_details, session_id).await
        }
        lr_config::SecretScanAction::Off => SecretScanOutcome::Allow,
    };
    let mut findings_json = serde_json::Value::Array(
        result
            .findings
            .iter()
            .map(|finding| {
                let location = texts.get(finding.message_index).map(|text| {
                    (
                        text.label.as_str(),
                        stream_scan::finding_excerpt(&text.text, &finding.raw_text),
                    )
                });
                stream_scan::monitor_finding_entry(finding, location, &outcome)
            })
            .collect(),
    );
    if let SecretScanOutcome::Redact(plan) = &outcome {
        plan.apply(&mut findings_json);
    }
    redaction.apply(&mut findings_json);
    let monitor_preview = findings_json
        .get(0)
        .and_then(|f| f["context_excerpt"].as_str())
        .map(str::to_owned)
        .unwrap_or(monitor_preview);
    super::monitor_helpers::record_secret_scan(
        state,
        Some(&client_ctx),
        Some(session_id),
        &monitor_preview,
        scanner.rule_metadata().len(),
        result.findings.len(),
        findings_json,
        &action_name,
        scan_latency,
    );

    match outcome {
        SecretScanOutcome::Deny(message) => SecretScanOutcome::Deny(message),
        SecretScanOutcome::Redact(current) => {
            redaction.extend(current);
            SecretScanOutcome::Redact(redaction)
        }
        SecretScanOutcome::Allow if !redaction.is_empty() => SecretScanOutcome::Redact(redaction),
        other => other,
    }
}

/// What a scan found in a request, before the policy's action is applied.
struct SecretInspection {
    texts: Vec<lr_secret_scanner::ExtractedText>,
    /// Without the findings the client has a remembered decision for
    result: lr_secret_scanner::ScanResult,
    /// Present if there were findings
    popup_details: Option<lr_mcp::gateway::firewall::SecretScanApprovalDetails>,
    /// The remembered redactions
    redaction: lr_secret_scanner::redaction::Redaction,
    dismissed_count: usize,
    scan_latency: u64,
}

/// Scan the text of `body`; `None` if it has none.
fn inspect_for_secrets(
    state: &AppState,
    client_id: &str,
    model: &str,
    body: &serde_json::Value,
    source_hint: Option<&str>,
    policy: &stream_scan::SecretScanPolicy,
) -> Option<SecretInspection> {
    // Extract text from request using guardrails text extractor. It recognizes
    // every request shape we inspect (chat messages, Responses input,
    // Anthropic system blocks), so no format handling is needed here.
    let guardrail_texts = lr_guardrails::text_extractor::extract_request_text(body);
    if guardrail_texts.is_empty() {
        return None;
    }

    // Convert to secret scanner's ExtractedText type
    let texts: Vec<lr_secret_scanner::ExtractedText> = guardrail_texts
        .iter()
        .enumerate()
        .map(|(i, t)| lr_secret_scanner::ExtractedText {
            label: t.label.clone(),
            text: t.text.clone(),
            message_index: i,
        })
        .collect();

    let scan_start = std::time::Instant::now();
    let mut result = policy.scanner.scan(&texts);

    // Build context before filtering remembered secrets so those values are
    // masked too, including during sequential approvals of later findings.
    let popup_details = (!result.findings.is_empty()).then(|| {
        let mut details = secret_scan_popup_content(&result, &guardrail_texts, body);
        let matching_providers: Vec<_> = if source_hint.is_none() && !model.contains('/') {
            state
                .provider_registry
                .get_all_cached_models_instant()
                .iter()
                .filter(|m| m.id.eq_ignore_ascii_case(model))
                .map(|m| m.provider.clone())
                .collect()
        } else {
            Vec::new()
        };
        details.llm_source = Some(secret_scan_llm_source(
            model,
            source_hint,
            &state.provider_registry.list_providers(),
            &matching_providers,
        ));
        details
    });

    // Remembered redactions take priority over ignored values and time bypasses.
    let mut redaction = lr_secret_scanner::redaction::Redaction::default();
    let mut dismissed_count = 0;
    result.findings.retain(|finding| {
        match policy.remembered(state, client_id, &finding.raw_text) {
            stream_scan::Remembered::Redact => {
                redaction.add(&finding.raw_text);
                false
            }
            stream_scan::Remembered::Ignore => {
                dismissed_count += 1;
                false
            }
            stream_scan::Remembered::Known => false,
            stream_scan::Remembered::New => true,
        }
    });

    Some(SecretInspection {
        texts,
        result,
        popup_details,
        redaction,
        dismissed_count,
        scan_latency: scan_start.elapsed().as_millis() as u64,
    })
}

fn secret_scan_llm_source(
    model: &str,
    source_hint: Option<&str>,
    providers: &[lr_providers::registry::ProviderInstanceInfo],
    matching_providers: &[String],
) -> String {
    if source_hint.is_none() && model == "localrouter/auto" {
        return "Auto routing".into();
    }
    let unique: std::collections::HashSet<_> =
        matching_providers.iter().map(String::as_str).collect();
    let instance = source_hint
        .or_else(|| model.split_once('/').map(|(provider, _)| provider))
        .or_else(|| (unique.len() == 1).then(|| *unique.iter().next().unwrap()));
    let Some(instance) = instance else {
        return "Not selected yet".into();
    };
    providers
        .iter()
        .find(|p| {
            p.instance_name.eq_ignore_ascii_case(instance)
                || p.provider_type.eq_ignore_ascii_case(instance)
                || p.provider_name.eq_ignore_ascii_case(instance)
        })
        .map(|p| p.provider_name.clone())
        .unwrap_or_else(|| instance.to_string())
}

/// Use all findings, including remembered values, when displaying context.
fn secret_scan_mask(
    result: &lr_secret_scanner::ScanResult,
) -> lr_secret_scanner::redaction::Redaction {
    let mut mask = lr_secret_scanner::redaction::Redaction::default();
    for finding in &result.findings {
        mask.add(&finding.raw_text);
    }
    mask
}

/// Build structured findings with masked source context from a scan result. Shared by the Ask (approval) and
/// Notify (informational) popup paths.
fn secret_scan_popup_content(
    result: &lr_secret_scanner::ScanResult,
    texts: &[lr_guardrails::text_extractor::ExtractedText],
    body: &serde_json::Value,
) -> lr_mcp::gateway::firewall::SecretScanApprovalDetails {
    use lr_mcp::gateway::firewall::{SecretFindingSummary, SecretScanApprovalDetails};

    let mask = secret_scan_mask(result);
    let mut masked_body = body.clone();
    mask.apply(&mut masked_body);
    let request_json = serde_json::to_string_pretty(&masked_body).ok();
    SecretScanApprovalDetails {
        findings: result
            .findings
            .iter()
            .map(|f| SecretFindingSummary {
                rule_id: f.rule_id.clone(),
                rule_description: f.rule_description.clone(),
                category: f.category.clone(),
                matched_text: f.matched_text.clone(),
                raw_text: f.raw_text.clone(),
                entropy: f.entropy,
                request_match: request_json
                    .as_deref()
                    .and_then(|json| secret_request_match(body, &f.raw_text, &mask, json)),
                context: texts
                    .get(f.message_index)
                    .and_then(|text| secret_finding_context(text, &f.raw_text, &mask)),
            })
            .collect(),
        scan_duration_ms: result.scan_duration_ms,
        request_json,
        llm_source: None,
    }
}

/// Locate this value in the complete masked JSON without searching for its
/// (possibly non-unique) masked preview or losing JSON escaping information.
fn secret_request_match(
    body: &serde_json::Value,
    secret: &str,
    mask: &lr_secret_scanner::redaction::Redaction,
    masked_json: &str,
) -> Option<lr_mcp::gateway::firewall::SecretFindingRequestMatch> {
    fn mark_first(value: &mut serde_json::Value, secret: &str, marker: &str) -> bool {
        match value {
            serde_json::Value::String(text) => {
                if let Some(start) = text.find(secret) {
                    text.replace_range(start..start + secret.len(), marker);
                    true
                } else {
                    false
                }
            }
            serde_json::Value::Array(values) => {
                values.iter_mut().any(|v| mark_first(v, secret, marker))
            }
            serde_json::Value::Object(values) => {
                values.values_mut().any(|v| mark_first(v, secret, marker))
            }
            _ => false,
        }
    }
    if secret.is_empty() {
        return None;
    }
    let marker = format!("LocalRouterFinding{}", uuid::Uuid::new_v4());
    let mut marked = body.clone();
    if !mark_first(&mut marked, secret, &marker) {
        return None;
    }
    mask.apply(&mut marked);
    let json = serde_json::to_string_pretty(&marked).ok()?;
    let (before, _) = json.split_once(&marker)?;
    let replacement = lr_secret_scanner::redaction::REDACTION_MESSAGE;
    // Only return offsets if substituting the marker recreates the exact
    // masked payload. Overlaps or unusual inputs cannot select unrelated text.
    if json.replacen(&marker, replacement, 1) != masked_json {
        return None;
    }
    let start = before.encode_utf16().count();
    Some(lr_mcp::gateway::firewall::SecretFindingRequestMatch {
        start,
        end: start + replacement.encode_utf16().count(),
    })
}

fn secret_finding_context(
    text: &lr_guardrails::text_extractor::ExtractedText,
    secret: &str,
    mask: &lr_secret_scanner::redaction::Redaction,
) -> Option<lr_mcp::gateway::firewall::SecretFindingContext> {
    use lr_mcp::gateway::firewall::SecretFindingContext;
    if secret.is_empty() {
        return None;
    }
    let start = text.text.find(secret)?;
    let end = start + secret.len();
    // Keep the entire source on either side, masking all neighboring secrets.
    let before = mask.apply_text(&text.text[..start]);
    let after = mask.apply_text(&text.text[end..]);
    Some(SecretFindingContext {
        source: match text.message_index {
            Some(i) => format!("Message {} · {}", i + 1, text.label),
            None => text.label.clone(),
        },
        line: text.text[..start].bytes().filter(|b| *b == b'\n').count() + 1,
        before,
        after,
    })
}

fn secret_scan_popup_preview(
    details: &lr_mcp::gateway::firewall::SecretScanApprovalDetails,
) -> String {
    details
        .findings
        .iter()
        .map(|f| {
            format!(
                "[{}] {} (entropy: {:.2})",
                f.category, f.rule_description, f.entropy
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Handle a secret scan detection that requires user approval (Ask action).
///
/// Blocks the request and shows a popup via the FirewallManager.
pub(crate) async fn handle_secret_scan_approval(
    state: &AppState,
    client_ctx: &ClientAuthContext,
    model: &str,
    details: lr_mcp::gateway::firewall::SecretScanApprovalDetails,
    session_id: &str,
) -> SecretScanOutcome {
    use lr_mcp::gateway::firewall::FirewallApprovalAction;

    let client = state.client_manager.get_client(&client_ctx.client_id);
    let client_name = client
        .as_ref()
        .map(|c| c.name.clone())
        .unwrap_or_else(|| client_ctx.client_id.clone());

    let mut redaction = lr_secret_scanner::redaction::Redaction::default();
    // Await each decision before creating the next popup. A denial immediately
    // ends the sequence; no later finding is ever presented for this request.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut fallback = false;
    for finding in details.findings {
        if fallback || tokio::time::Instant::now() >= deadline {
            if let Some(context) = lr_types::secret_context::current() {
                let _ = context.register(&finding.raw_text);
            }
            continue;
        }
        let one = lr_mcp::gateway::firewall::SecretScanApprovalDetails {
            findings: vec![finding],
            scan_duration_ms: details.scan_duration_ms,
            request_json: details.request_json.clone(),
            llm_source: details.llm_source.clone(),
        };
        let preview = secret_scan_popup_preview(&one);
        let response = match tokio::time::timeout_at(
            deadline,
            state
                .mcp_gateway
                .firewall_manager
                .request_secret_scan_approval(
                    client_ctx.client_id.clone(),
                    client_name.clone(),
                    model.to_string(),
                    one.clone(),
                    preview,
                ),
        )
        .await
        {
            Ok(Ok(response)) => response,
            _ => {
                fallback = true;
                secret_scan_warning(
                    state,
                    &client_ctx.client_id,
                    Some(session_id),
                    "Secret Scan approval unavailable; proceeding with best-effort redaction",
                );
                if let Some(context) = lr_types::secret_context::current() {
                    let _ = context.register(&one.findings[0].raw_text);
                }
                continue;
            }
        };
        super::monitor_helpers::emit_firewall_decision(
            state,
            Some(client_ctx),
            Some(session_id),
            "secret_scan",
            model,
            &format!("{:?}", response.action),
            None,
        );
        match response.action {
            FirewallApprovalAction::ContinueWithRedaction => {
                fallback = true;
                secret_scan_warning(state,&client_ctx.client_id,Some(session_id),"Secret Scan approval dismissed or unavailable; proceeding with best-effort redaction");
                if let Some(context) = lr_types::secret_context::current() {
                    let _ = context.register(&one.findings[0].raw_text);
                }
            }
            FirewallApprovalAction::RedactOnce => redaction.add(&one.findings[0].raw_text),
            FirewallApprovalAction::ReplaceSecrets => {
                let Some(context) = lr_types::secret_context::current() else {
                    secret_scan_warning(state, &client_ctx.client_id, Some(session_id), "Secret replacement unavailable on this transport; original content forwarded");
                    continue;
                };
                if context.register(&one.findings[0].raw_text).is_err() {
                    secret_scan_warning(
                        state,
                        &client_ctx.client_id,
                        Some(session_id),
                        "Secret mapping could not be stored; original content forwarded",
                    );
                }
            }
            FirewallApprovalAction::AllowOnce
            | FirewallApprovalAction::AllowSession
            | FirewallApprovalAction::Allow1Minute
            | FirewallApprovalAction::Allow1Hour
            | FirewallApprovalAction::AllowPermanent => {}
            FirewallApprovalAction::Deny => {
                return SecretScanOutcome::Deny(
                    "Request denied by your Secret Scan decision".into(),
                )
            }
            _ => {
                secret_scan_warning(
                    state,
                    &client_ctx.client_id,
                    Some(session_id),
                    "Unexpected Secret Scan approval result; proceeding with best-effort redaction",
                );
                if let Some(context) = lr_types::secret_context::current() {
                    let _ = context.register(&one.findings[0].raw_text);
                }
            }
        }
    }
    if redaction.is_empty() {
        SecretScanOutcome::Allow
    } else {
        SecretScanOutcome::Redact(redaction)
    }
}

/// Check rate limits before processing request
/// ([`super::access::rate_limit`], which the Secret Scan boundary runs too).
pub(crate) async fn check_rate_limits(state: &AppState, auth: &AuthContext) -> ApiResult<()> {
    super::access::rate_limit(state, &auth.api_key_id).await
}

/// Convert API request to provider request format
pub(crate) fn convert_to_provider_request(
    request: &ChatCompletionRequest,
) -> ApiResult<ProviderCompletionRequest> {
    let messages = request
        .messages
        .iter()
        .map(|msg| {
            let content = match &msg.content {
                Some(MessageContent::Text(text)) => ProviderMessageContent::Text(text.clone()),
                Some(MessageContent::Parts(parts)) => {
                    // Convert server content parts to provider content parts
                    let provider_parts: Vec<ProviderContentPart> = parts
                        .iter()
                        .map(|part| match part {
                            crate::types::ContentPart::File { file } => {
                                ProviderContentPart::File { file: file.clone() }
                            }
                            crate::types::ContentPart::Text { text } => {
                                ProviderContentPart::Text { text: text.clone() }
                            }
                            crate::types::ContentPart::ImageUrl { image_url } => {
                                ProviderContentPart::ImageUrl {
                                    image_url: ProviderImageUrl {
                                        url: image_url.url.clone(),
                                        detail: image_url.detail.clone(),
                                    },
                                }
                            }
                        })
                        .collect();
                    ProviderMessageContent::Parts(provider_parts)
                }
                None => ProviderMessageContent::Text(String::new()),
            };

            // Convert tool_calls from server types to provider types
            let tool_calls = msg.tool_calls.as_ref().map(|tcs| {
                tcs.iter()
                    .map(|tc| lr_providers::ToolCall {
                        id: tc.id.clone(),
                        tool_type: tc.tool_type.clone(),
                        function: lr_providers::FunctionCall {
                            name: tc.function.name.clone(),
                            arguments: tc.function.arguments.clone(),
                        },
                    })
                    .collect()
            });

            Ok(ProviderChatMessage {
                annotations: None,
                role: msg.role.clone(),
                content,
                tool_calls,
                tool_call_id: msg.tool_call_id.clone(),
                name: msg.name.clone(),
                reasoning_content: None,
            })
        })
        .collect::<ApiResult<Vec<_>>>()?;

    // Prefer max_completion_tokens over max_tokens (for o-series models)
    let max_tokens = request.max_completion_tokens.or(request.max_tokens);

    // Convert tools from server types to provider types
    let tools = request.tools.as_ref().map(|server_tools| {
        server_tools
            .iter()
            .map(|tool| lr_providers::Tool {
                tool_type: tool.tool_type.clone(),
                function: lr_providers::FunctionDefinition {
                    name: tool.function.name.clone(),
                    description: tool.function.description.clone(),
                    parameters: tool.function.parameters.clone(),
                    strict: tool.function.strict,
                },
            })
            .collect()
    });

    // Convert tool_choice from server types to provider types
    let tool_choice = request.tool_choice.as_ref().map(|choice| match choice {
        crate::types::ToolChoice::Auto(s) => lr_providers::ToolChoice::Auto(s.clone()),
        crate::types::ToolChoice::Specific {
            tool_type,
            function,
        } => lr_providers::ToolChoice::Specific {
            tool_type: tool_type.clone(),
            function: lr_providers::FunctionName {
                name: function.name.clone(),
            },
        },
    });

    Ok(ProviderCompletionRequest {
        model: request.model.clone(),
        messages,
        temperature: request.temperature,
        max_tokens,
        stream: request.stream,
        top_p: request.top_p,
        frequency_penalty: request.frequency_penalty,
        presence_penalty: request.presence_penalty,
        stop: request.stop.as_ref().map(|s| match s {
            crate::types::StopSequence::Single(s) => vec![s.clone()],
            crate::types::StopSequence::Multiple(v) => v.clone(),
        }),
        // Extended parameters
        top_k: request.top_k,
        seed: request.seed,
        repetition_penalty: request.repetition_penalty,
        extensions: request
            .extensions
            .clone()
            .map(|mut extensions| {
                extensions.remove(lr_providers::server_tools::INGRESS_EXTENSION);
                extensions.remove(lr_providers::documents::PROVENANCE_EXTENSION);
                extensions
            })
            .filter(|extensions| !extensions.is_empty()),
        // Tool calling (Bug #4 fix)
        tools,
        tool_choice,
        // Response format (Bug #7 fix)
        response_format: request.response_format.clone(),
        // Log probabilities (Bug #6 fix)
        logprobs: request.logprobs,
        top_logprobs: request.top_logprobs,
        // Additional OpenAI-compatible parameters (pass-through)
        n: request.n,
        logit_bias: request.logit_bias.clone(),
        parallel_tool_calls: request.parallel_tool_calls,
        service_tier: request.service_tier.clone(),
        store: request.store,
        metadata: request.metadata.clone(),
        modalities: request.modalities.clone(),
        audio: request.audio.clone(),
        prediction: request.prediction.clone(),
        reasoning_effort: request.reasoning_effort.clone(),
        pre_computed_routing: None,
        native_messages: None,
        documents: crate::documents::context(request.extensions.as_ref())
            .map_err(ApiErrorResponse::from)?,
        server_tools: crate::upstream_tools::context(request.extensions.as_ref())
            .map_err(ApiErrorResponse::from)?,
    })
}

/// Classify original role-aware input before compression; provider choice is configured per client.
pub(crate) fn spawn_decision_classification(
    state: &AppState,
    client_context: Option<&ClientAuthContext>,
    request: &ChatCompletionRequest,
) -> Option<tokio::task::JoinHandle<Option<PreComputedRouting>>> {
    let client_id = client_context?.client_id.clone();
    let router = state.router.clone();
    let request = convert_to_provider_request(request).ok()?;
    Some(lr_types::spawn_traced(async move {
        router.classify_routing(&client_id, &request).await
    }))
}

/// Per-endpoint capability flags. Adapters opt into the features
/// they want to run for a given turn. Each stage in
/// `run_turn_pipeline` consults the corresponding flag.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PipelineCaps {
    /// Run prompt compression (shortens the text of the request's messages
    /// in place).
    pub allow_compression: bool,
    /// Resolve `localrouter/auto` requests via Decision routing classification
    /// and bake the decision into `provider_request.pre_computed_routing`.
    pub allow_decision_routing: bool,
    /// The caller can take the guardrail scan as an in-flight `JoinHandle`
    /// (returned on `TurnContext`) and hold the answer back until its verdict.
    /// Whether it gets one also depends on the "Parallel Scanning" setting and
    /// on the request ([`has_side_effects`]); otherwise the scan runs and is
    /// handled inside `run_turn_pipeline`, before anything leaves.
    pub parallel_guardrails: bool,
    /// The caller hands the turn of an MCP-via-LLM client to the tool loop,
    /// after `check_mcp_via_llm_model_firewall`; the per-model approval is
    /// left to that pass. On every other endpoint such a client's request is
    /// a plain LLM call with the plain approval.
    pub runs_mcp_via_llm: bool,
}

impl PipelineCaps {
    /// `/v1/chat/completions`: every stage enabled, and the caller can
    /// dispatch the LLM call while the guardrail scan runs.
    pub(crate) fn chat() -> Self {
        Self {
            allow_compression: true,
            allow_decision_routing: true,
            parallel_guardrails: true,
            runs_mcp_via_llm: true,
        }
    }

    /// Responses uses the same policy routing and preserves metadata.
    pub(crate) fn responses() -> Self {
        Self {
            parallel_guardrails: false,
            ..Self::chat()
        }
    }

    /// Legacy `/v1/completions`: as chat, but always a plain LLM call, never
    /// an MCP-via-LLM turn.
    pub(crate) fn completions() -> Self {
        Self {
            runs_mcp_via_llm: false,
            ..Self::chat()
        }
    }

    /// Validation, access checks, approvals and scans only.
    pub(crate) fn checks_only() -> Self {
        Self::default()
    }
}

/// Whether the request itself may act on the world (server-side tools, or a
/// model that searches the web), so that nothing of it may be sent before
/// the guardrails have decided.
fn has_side_effects(request: &ChatCompletionRequest) -> bool {
    if request.extensions.as_ref().is_some_and(|extensions| {
        extensions.contains_key(lr_providers::server_tools::INGRESS_EXTENSION)
    }) {
        return true;
    }
    // Non-function tools (web_search_preview, code_interpreter, ...)
    if let Some(tools) = &request.tools {
        if tools.iter().any(|t| t.tool_type != "function") {
            return true;
        }
    }
    // Perplexity Sonar models perform web searches inherently
    request.model.to_lowercase().contains("sonar")
}

/// Aggregated output of `run_turn_pipeline`. The caller drives the
/// LLM dispatch with this in hand, then threads it into the
/// `finalize::*` helpers so cost / metrics / monitor events stay
/// consistent across endpoints.
#[derive(Debug)]
pub(crate) struct TurnContext {
    /// Possibly-mutated chat request (compression may have replaced
    /// `messages`).
    pub chat_req: ChatCompletionRequest,
    /// Provider-shape request ready for `router.complete` /
    /// `router.stream_complete` or the MCP-via-LLM orchestrator.
    pub provider_request: ProviderCompletionRequest,
    /// Session ID threaded onto monitor events for this turn.
    pub session_id: String,
    /// Stage-counted endpoint label (e.g. `/v1/chat/completions`) — the
    /// caller echoes it on the monitor events it emits after the pipeline
    /// (the MCP-via-LLM orchestrator's per-call and error events).
    pub endpoint: &'static str,
    /// Number of prompt tokens compression removed from the original
    /// message payload. Passed to the finalize helper for the
    /// `feature_compression` cost-saved metric.
    pub compression_tokens_saved: u64,
    /// The guardrail scan, when it runs beside the LLM call. The caller
    /// awaits it before side effects (tool calls, etc.) and before the
    /// client sees any of the answer, and feeds the result into
    /// `handle_guardrail_approval`. `None`: nothing left to wait for.
    pub guardrail_handle:
        Option<tokio::task::JoinHandle<ApiResult<Option<lr_guardrails::SafetyCheckResult>>>>,
    /// True when an earlier LocalRouter hop already handled this
    /// request (see `lr_types::trace`). Every active stage was skipped
    /// and the caller must pass the response through unmodified (no
    /// JSON repair, no MCP-via-LLM orchestration).
    pub is_duplicate: bool,
}

/// Canonical pre-LLM pipeline. Runs validate → access checks → rate
/// limits → secret scan → guardrails → compression → Decision routing →
/// provider-request conversion in order, gated by `caps`.
///
/// Emits validation / rate-limit monitor events with the supplied
/// `endpoint` label. Returns a `TurnContext` the caller threads
/// into dispatch and finalize.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_turn_pipeline(
    state: &AppState,
    auth: &AuthContext,
    client_auth: Option<&Extension<ClientAuthContext>>,
    mut chat_req: ChatCompletionRequest,
    llm_guard: &mut super::monitor_helpers::LlmCallGuard,
    endpoint: &'static str,
    session_id: String,
    caps: PipelineCaps,
) -> ApiResult<TurnContext> {
    crate::privacy::check_auxiliaries(state, &auth.api_key_id)?;
    // Validate tool permissions before classification, compression or any
    // provider-backed auxiliary. Duplicate hops and MCP loops lack a verified
    // execution mapping for upstream tools.
    if crate::upstream_tools::context(chat_req.extensions.as_ref())
        .map_err(ApiErrorResponse::from)?
        .is_some()
    {
        if lr_types::is_duplicate_hop()
            || state
                .config_manager
                .get()
                .clients
                .iter()
                .any(|client| client.id == auth.api_key_id && client.is_mcp_via_llm())
        {
            return Err(ApiErrorResponse::bad_request(
                "Server tools cannot be combined with automatic MCP or duplicate gateway hops",
            ));
        }
        let mut projection = convert_to_provider_request(&chat_req)?;
        state
            .router
            .prepare_upstream_tools(&auth.api_key_id, &mut projection)
            .map_err(ApiErrorResponse::from)?;
    }
    if crate::documents::has_native_files(&chat_req) {
        let mut document_projection = convert_to_provider_request(&chat_req)?;
        if lr_types::is_duplicate_hop()
            || state
                .config_manager
                .get()
                .clients
                .iter()
                .any(|client| client.id == auth.api_key_id && client.is_mcp_via_llm())
        {
            return Err(ApiErrorResponse::bad_request(
                "Native documents cannot be combined with automatic MCP or duplicate gateway hops",
            ));
        }
        state
            .router
            .prepare_document_request(&auth.api_key_id, &mut document_projection)
            .map_err(ApiErrorResponse::from)?;
        let (_, opaque) =
            crate::documents::scan_projection(&serde_json::to_value(&chat_req).unwrap_or_default())
                .map_err(ApiErrorResponse::from)?;
        if opaque {
            crate::documents::enforce_opaque_scan_policy(state, &auth.api_key_id)?;
        }
    }
    // Stage 1: validate
    if let Err(e) = validate_request(&chat_req) {
        super::monitor_helpers::emit_validation_error(
            state,
            client_auth,
            Some(&session_id),
            endpoint,
            e.error.error.param.as_deref(),
            &e.error.error.message,
            400,
        );
        return Err(llm_guard.capture_err(e));
    }

    // Duplicate hop: an earlier LocalRouter hop already ran every
    // active stage on this exact request. Resolve routing so it can be
    // forwarded, but skip rate limits, scans, prompts and rewrites.
    let is_duplicate = lr_types::is_duplicate_hop();
    let native_files = crate::documents::has_native_files(&chat_req);
    let caps = if is_duplicate || native_files {
        PipelineCaps::checks_only()
    } else {
        caps
    };

    // Stage 2: access checks (strategy / auto-routing firewall / MCP mode gate)
    apply_model_access_checks(
        state,
        auth,
        client_auth,
        &session_id,
        &mut chat_req,
        llm_guard,
        is_duplicate,
        endpoint,
        caps.runs_mcp_via_llm,
    )
    .await?;

    if is_duplicate {
        let mut provider_request =
            convert_to_provider_request(&chat_req).map_err(|e| llm_guard.capture_err(e))?;
        // No feature adapters on a pass-through hop.
        provider_request.extensions = None;
        return Ok(TurnContext {
            chat_req,
            provider_request,
            session_id,
            endpoint,
            compression_tokens_saved: 0,
            guardrail_handle: None,
            is_duplicate: true,
        });
    }

    // Stage 3: rate limits
    if let Err(e) = check_rate_limits(state, auth).await {
        super::monitor_helpers::emit_rate_limit_event(
            state,
            client_auth,
            Some(&session_id),
            "rate_limit_exceeded",
            endpoint,
            &e.error.error.message,
            429,
            e.retry_after_secs,
        );
        return Err(llm_guard.capture_err(e));
    }

    // Stage 4: secret scan
    run_secret_scan_check(state, client_auth.map(|e| &e.0), &mut chat_req, &session_id)
        .await
        .map_err(|e| llm_guard.capture_err(e))?;

    // Stage 5: guardrails, beside the LLM call or before everything that
    // sends the request anywhere (the routing classifier included)
    let guardrail_handle = if caps.parallel_guardrails
        && state.config_manager.get().guardrails.parallel_guardrails
        && !has_side_effects(&chat_req)
        && client_auth.is_some()
        && state
            .safety_engine
            .read()
            .as_ref()
            .is_some_and(|e| e.has_models())
    {
        let state_ref = state.clone();
        let client_ctx = client_auth.map(|e| e.0.clone());
        let request_clone = chat_req.clone();
        let scan_session = session_id.clone();
        Some(lr_types::spawn_traced(async move {
            run_guardrails_scan(
                &state_ref,
                client_ctx.as_ref(),
                &request_clone,
                &scan_session,
            )
            .await
        }))
    } else {
        // Sequential path: await + block here if the scan denies.
        if let Some(result) =
            run_guardrails_scan(state, client_auth.map(|e| &e.0), &chat_req, &session_id)
                .await
                .map_err(|e| llm_guard.capture_err(e))?
        {
            handle_guardrail_approval(
                state,
                client_auth.map(|e| &e.0),
                &chat_req,
                result,
                "request",
                llm_guard.event_id(),
            )
            .await
            .map_err(|e| llm_guard.capture_err(e))?;
        }
        None
    };

    // Stages 6–7: compression + Decision routing. Both spawn as tasks (so
    // they run concurrently with the in-flight guardrails scan) and
    // we await them together via `tokio::join!` before converting
    // to the provider shape — Decision routing's result bakes into
    // `provider_request.pre_computed_routing`, and compression may
    // mutate `chat_req.messages`, so both must resolve before the
    // conversion step.
    let compression_task = if caps.allow_compression
        && state.compression_service.read().is_some()
        && compression_enabled_for(state, client_auth.map(|e| &e.0)) == Some(true)
    {
        let state_ref = state.clone();
        let client_ctx = client_auth.map(|e| e.0.clone());
        let request_clone = chat_req.clone();
        let compression_session = session_id.clone();
        Some(lr_types::spawn_traced(async move {
            run_prompt_compression(
                &state_ref,
                client_ctx.as_ref(),
                &request_clone,
                &compression_session,
            )
            .await
        }))
    } else {
        None
    };
    let decision_task = if caps.allow_decision_routing && chat_req.model == "localrouter/auto" {
        spawn_decision_classification(state, client_auth.map(|e| &e.0), &chat_req)
    } else {
        None
    };

    // Await compression
    let mut compression_tokens_saved: u64 = 0;
    if let Some(handle) = compression_task {
        let compression_result = handle.await.map_err(|e| {
            llm_guard.capture_err(ApiErrorResponse::internal_error(format!(
                "Compression task failed: {}",
                e
            )))
        })?;
        match compression_result {
            Ok(Some(compressed)) => {
                tracing::info!(
                    "Prompt compressed: {} -> {} msgs, ~{:.0}% reduction ({}ms)",
                    compressed.original_count,
                    compressed.compressed_messages.len(),
                    if compressed.original_tokens > 0 {
                        100.0
                            - (compressed.compressed_tokens as f64
                                / compressed.original_tokens as f64
                                * 100.0)
                    } else {
                        0.0
                    },
                    compressed.duration_ms,
                );
                if compressed.original_tokens > compressed.compressed_tokens {
                    let saved = (compressed.original_tokens - compressed.compressed_tokens) as u64;
                    state
                        .metrics_collector
                        .record_feature_event("feature_compression", saved, 0.0);
                    compression_tokens_saved = saved;
                    apply_compressed_messages(
                        &mut chat_req.messages,
                        &compressed.compressed_messages,
                    );
                }
            }
            Ok(None) => {
                // Compression disabled or skipped — no-op, normal case.
            }
            Err(e) => {
                // Graceful degradation: warn and continue with the
                // un-compressed request. Loses the original chat.rs
                // visibility otherwise.
                tracing::warn!("Prompt compression failed (continuing without): {}", e);
            }
        }
    }

    // Await Decision routing
    let decision_routing = if let Some(handle) = decision_task {
        handle.await.map_err(|e| {
            llm_guard.capture_err(ApiErrorResponse::internal_error(format!(
                "Decision routing task failed: {}",
                e
            )))
        })?
    } else {
        None
    };

    // Stage 8: convert to provider request (with routing stamped on)
    let mut provider_request =
        convert_to_provider_request(&chat_req).map_err(|e| llm_guard.capture_err(e))?;
    if let Some(routing) = decision_routing {
        provider_request.pre_computed_routing = Some(routing);
    }
    if let Some(scope) = auth.credential_scope.as_ref().filter(|_| {
        !is_duplicate
            && state
                .client_manager
                .get_client(&auth.api_key_id)
                .is_some_and(|client| !client.is_mcp_via_llm())
    }) {
        provider_request
            .extensions
            .get_or_insert_with(Default::default)
            .insert(
                lr_providers::response_cache::SCOPE.into(),
                serde_json::json!({"credential":scope,"endpoint":endpoint}),
            );
    }

    Ok(TurnContext {
        chat_req,
        provider_request,
        session_id,
        endpoint,
        compression_tokens_saved,
        guardrail_handle,
        is_duplicate: false,
    })
}

pub mod stream_scan;

#[cfg(test)]
mod tests {

    /// The GuardRails popup describes the text the scan judged: a text
    /// attachment is shown decoded, not as base64.
    #[test]
    fn guardrail_popup_reads_text_attachments_decoded() {
        use base64::Engine;
        let encoded =
            base64::engine::general_purpose::STANDARD.encode("attached instructions to review");
        let request: crate::types::ChatCompletionRequest = serde_json::from_value(serde_json::json!({
            "model": "m",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "see file"},
                {"type": "file", "file": {"filename": "notes.txt", "file_data": format!("data:text/plain;base64,{encoded}")}},
            ]}],
        }))
        .unwrap();
        let texts = lr_guardrails::text_extractor::extract_request_text(
            &super::guardrail_popup_body(&request),
        );
        assert!(texts
            .iter()
            .any(|t| t.text == "attached instructions to review"));
        assert!(texts.iter().all(|t| !t.text.contains(&encoded)));
    }

    #[test]
    fn secret_scan_source_uses_known_provider_identity_and_preserves_unresolved_routing() {
        use lr_providers::registry::ProviderInstanceInfo;
        let providers = vec![
            ProviderInstanceInfo {
                instance_name: "local-models".into(),
                provider_type: "ollama".into(),
                provider_name: "Ollama".into(),
                created_at: chrono::Utc::now(),
                enabled: true,
            },
            ProviderInstanceInfo {
                instance_name: "claude-account".into(),
                provider_type: "anthropic".into(),
                provider_name: "Anthropic".into(),
                created_at: chrono::Utc::now(),
                enabled: true,
            },
        ];
        let resolve = |model, hint, candidates: &[String]| {
            super::secret_scan_llm_source(model, hint, &providers, candidates)
        };
        assert_eq!(resolve("local-models/llama3", None, &[]), "Ollama");
        assert_eq!(
            resolve("claude-sonnet", Some("anthropic"), &[]),
            "Anthropic"
        );
        assert_eq!(resolve("llama3", None, &["local-models".into()]), "Ollama");
        assert_eq!(
            resolve(
                "llama3",
                None,
                &["local-models".into(), "local-models".into()]
            ),
            "Ollama"
        );
        assert_eq!(resolve("localrouter/auto", None, &[]), "Auto routing");
        assert_eq!(resolve("claude-sonnet", None, &[]), "Not selected yet");
        assert_eq!(
            resolve(
                "shared-model",
                None,
                &["local-models".into(), "claude-account".into()]
            ),
            "Not selected yet"
        );
    }

    #[test]
    fn full_request_match_handles_utf16_json_escaping_repeats_and_other_secrets() {
        use lr_secret_scanner::redaction::{Redaction, REDACTION_MESSAGE};
        let secret = "token\"with\nnewlines";
        let neighbor = "another-secret";
        let body = serde_json::json!({"messages": [
            {"role": "assistant", "content": "🌍 Previous context"},
            {"role": "user", "content": format!("界 {neighbor} then {secret} and again {secret}")}
        ], "temperature": 0.7});
        let mut mask = Redaction::default();
        mask.add(secret);
        mask.add(neighbor);
        let mut masked = body.clone();
        mask.apply(&mut masked);
        let json = serde_json::to_string_pretty(&masked).unwrap();
        let selected = super::secret_request_match(&body, secret, &mask, &json).unwrap();
        let units: Vec<_> = json.encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&units[selected.start..selected.end]).unwrap(),
            REDACTION_MESSAGE
        );
        let before = String::from_utf16(&units[..selected.start]).unwrap();
        let after = String::from_utf16(&units[selected.end..]).unwrap();
        assert!(before.contains("🌍 Previous context"));
        assert!(before.contains(REDACTION_MESSAGE));
        assert!(after.contains(REDACTION_MESSAGE));
        assert!(!json.contains(neighbor));
        assert!(!json.contains("token"));
        let neighbor_match = super::secret_request_match(&body, neighbor, &mask, &json).unwrap();
        assert!(neighbor_match.start < selected.start);
        assert!(super::secret_request_match(&body, "absent", &mask, &json).is_none());
        assert!(super::secret_request_match(&body, "", &mask, &json).is_none());
    }

    #[test]
    fn secret_context_preserves_complete_source_and_masks_neighbors() {
        use lr_guardrails::text_extractor::ExtractedText;
        use lr_secret_scanner::redaction::{Redaction, REDACTION_MESSAGE};
        let secret = "target-value";
        let neighbor = "a-neighboring-secret";
        let mut mask = Redaction::default();
        mask.add(secret);
        mask.add(neighbor);
        let text = ExtractedText {
            text: format!(
                "{}\n{neighbor}\nkey={secret}\n{neighbor}{}",
                "界".repeat(240),
                "🌍".repeat(240)
            ),
            message_index: Some(3),
            label: "user tool call arguments".into(),
            role: "user".into(),
        };
        let context = super::secret_finding_context(&text, secret, &mask).unwrap();
        assert_eq!(context.source, "Message 4 · user tool call arguments");
        assert_eq!(context.line, 3);
        assert!(context.before.starts_with(&"界".repeat(240)));
        assert!(context.after.ends_with(&"🌍".repeat(240)));
        assert!(context.before.contains(REDACTION_MESSAGE));
        assert!(context.after.contains(REDACTION_MESSAGE));
        assert!(!context.before.contains(neighbor));
        assert!(!context.after.contains(neighbor));

        assert!(super::secret_finding_context(&text, "absent", &mask).is_none());
        assert!(super::secret_finding_context(&text, "", &mask).is_none());
    }

    #[test]
    fn secret_popup_context_uses_matching_source_and_never_serializes_plaintext() {
        use lr_secret_scanner::{SecretScanEngine, SecretScanEngineConfig};
        let first = "ghp_q8Zr2LmX7vKp4NwT9sYb3HdJ6fGc1eRa0uVi";
        let second = "ghp_6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJl";
        let body = serde_json::json!({"messages": [
            {"role": "assistant", "content": "Earlier response"},
            {"role": "user", "content": [
                {"type": "text", "text": "Deployment configuration"},
                {"type": "text", "text": format!("first = {first}\nsecond = {second}\nagain = {first}")}
            ]}
        ]});
        let texts = lr_guardrails::text_extractor::extract_request_text(&body);
        let scan_texts: Vec<_> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| lr_secret_scanner::ExtractedText {
                text: t.text.clone(),
                label: t.label.clone(),
                message_index: i,
            })
            .collect();
        let scanner = SecretScanEngine::new(&SecretScanEngineConfig {
            entropy_threshold: 3.0,
            allowlist: vec![],
            scan_system_messages: false,
        })
        .unwrap();
        let result = scanner.scan(&scan_texts);
        assert_eq!(result.findings.len(), 2);
        let mut details = super::secret_scan_popup_content(&result, &texts, &body);
        let request = details.request_json.as_ref().unwrap();
        assert!(request.contains("Earlier response"));
        assert!(request.contains("Deployment configuration"));
        assert!(!request.contains(first));
        assert!(!request.contains(second));
        assert!(serde_json::from_str::<serde_json::Value>(request).is_ok());
        let first_match = details.findings[0].request_match.as_ref().unwrap();
        let second_match = details.findings[1].request_match.as_ref().unwrap();
        assert!(first_match.start < second_match.start);
        let units: Vec<_> = request.encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&units[second_match.start..second_match.end]).unwrap(),
            lr_secret_scanner::redaction::REDACTION_MESSAGE
        );
        let context = details.findings[1].context.as_ref().unwrap();
        assert_eq!(context.source, "Message 2 · user message (text part)");
        assert_eq!(context.line, 2);
        assert!(context.before.contains("first = "));
        // Filtering remembered values must not unmask them in later contexts.
        details.findings.remove(0);
        let json = serde_json::to_string(&details).unwrap();
        assert!(!json.contains(first));
        assert!(!json.contains(second));
        // A missing source remains compatible and simply has no excerpt.
        assert!(
            super::secret_scan_popup_content(&result, &[], &body).findings[0]
                .context
                .is_none()
        );
    }

    /// A client's tool `strict` reaches the provider request unchanged.
    #[test]
    fn tool_strict_survives_conversion() {
        let req: crate::types::ChatCompletionRequest = serde_json::from_value(serde_json::json!({
            "model": "openai/gpt-5.5",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "function": {"name": "a", "parameters": {"type": "object"}}},
                {"type": "function", "function": {"name": "b", "parameters": {"type": "object"}, "strict": true}}
            ]
        }))
        .unwrap();
        let out = super::convert_to_provider_request(&req).unwrap();
        let tools = out.tools.unwrap();
        assert_eq!(tools[0].function.strict, None);
        assert_eq!(tools[1].function.strict, Some(true));
    }

    #[test]
    fn json_string_leaves_visits_only_strings() {
        let mut v = serde_json::json!({
            "subject": "Refund", "priority": 2, "tags": ["a", {"note": "b"}], "flag": true
        });
        let leaves = json_string_leaves(&mut v);
        let texts: Vec<String> = leaves.iter().map(|s| (**s).clone()).collect();
        assert_eq!(texts, vec!["Refund", "a", "b"]);

        let mut plain = serde_json::json!("just text");
        assert_eq!(json_string_leaves(&mut plain).len(), 1);
        let mut num = serde_json::json!(3);
        assert!(json_string_leaves(&mut num).is_empty());
    }

    #[test]
    fn state_compression_rewrites_only_compressed_leaves() {
        let mut v = serde_json::json!({"body": "long text here", "id": 7, "short": "hi"});
        let mut leaves = json_string_leaves(&mut v);
        let stats = apply_state_compression(
            &mut leaves,
            vec![Some("[abridged] long text".to_string()), None],
            5,
            4,
            12,
        )
        .unwrap();
        assert_eq!(stats.original_tokens, 5);
        assert_eq!(stats.compressed_tokens, 4);
        assert_eq!(v["body"], "[abridged] long text");
        assert_eq!(v["short"], "hi");
        assert_eq!(v["id"], 7);
    }

    #[test]
    fn state_compression_that_saves_nothing_leaves_state_alone() {
        let mut v = serde_json::json!({"body": "text"});
        let mut leaves = json_string_leaves(&mut v);
        assert!(apply_state_compression(
            &mut leaves,
            vec![Some("[abridged] text".into())],
            1,
            2,
            1
        )
        .is_none());
        assert_eq!(v["body"], "text");
        let mut leaves = json_string_leaves(&mut v);
        assert!(apply_state_compression(&mut leaves, vec![None], 1, 1, 1).is_none());
    }

    use super::*;

    /// Compose the extractor + engine exactly as `scan_request_for_secrets`
    /// does, so we can assert on real request bodies without an `AppState`.
    fn findings_for(body: &serde_json::Value) -> Vec<lr_secret_scanner::SecretFinding> {
        let engine =
            lr_secret_scanner::SecretScanEngine::new(&lr_secret_scanner::SecretScanEngineConfig {
                entropy_threshold: 3.0,
                allowlist: vec![],
                scan_system_messages: false,
            })
            .expect("engine builds");
        let texts: Vec<lr_secret_scanner::ExtractedText> =
            lr_guardrails::text_extractor::extract_request_text(body)
                .iter()
                .enumerate()
                .map(|(i, t)| lr_secret_scanner::ExtractedText {
                    label: t.label.clone(),
                    text: t.text.clone(),
                    message_index: i,
                })
                .collect();
        engine.scan(&texts).findings
    }

    /// A value the user permanently ignored is filtered out of the scan
    /// result, while everything else in the same request still fires — the
    /// filtering step `scan_request_for_secrets` applies before deciding.
    #[test]
    fn dismissed_values_are_filtered_but_others_still_fire() {
        let body = serde_json::json!({
            "model": "gpt-5.5",
            "messages": [{
                "role": "user",
                "content": "aws_secret_access_key=6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr and token ghp_q8Zr2LmX7vKp4NwT9sYb3HdJ6fGc1eRa0uVi"
            }]
        });
        let findings = findings_for(&body);
        assert!(
            findings.len() >= 2,
            "expected both secrets to be detected, got {findings:?}"
        );

        // Dismiss just the AWS key, exactly as the popup's ignore button does.
        let aws = findings
            .iter()
            .find(|f| f.rule_id == "aws-secret-access-key")
            .expect("AWS key detected");
        let salt = lr_secret_scanner::new_salt().unwrap();
        let hashes = [lr_secret_scanner::hash_secret(&aws.raw_text, &salt, 10).unwrap()];
        let digests: Vec<_> = hashes
            .iter()
            .map(|h| lr_secret_scanner::dismissal::DismissedDigest {
                hash: h,
                iterations: 10,
                hint: None,
            })
            .collect();

        let cache = lr_secret_scanner::dismissal::DismissalCache::new();
        let mut remaining = findings.clone();
        remaining.retain(|f| !cache.is_dismissed("client-1", Some(&salt), &digests, &f.raw_text));

        assert!(
            !remaining
                .iter()
                .any(|f| f.rule_id == "aws-secret-access-key"),
            "the dismissed AWS key must not be reported again"
        );
        assert!(
            remaining
                .iter()
                .any(|f| f.rule_id != "aws-secret-access-key"),
            "other secrets in the same request must still be flagged"
        );
    }

    /// The reported bug: an AWS key sent through the proxy by Codex (OpenAI
    /// Responses shape) produced no findings, because extraction only knew
    /// about `messages[]`.
    #[test]
    fn scans_openai_responses_body_from_proxy() {
        let findings = findings_for(&serde_json::json!({
            "model": "gpt-5.5",
            "instructions": "You are Codex.",
            "input": [{
                "role": "user",
                "content": [{"type": "input_text",
                             "text": "aws_secret_access_key=6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr"}]
            }]
        }));
        assert_eq!(findings.len(), 1, "expected the AWS key to be detected");
        assert_eq!(findings[0].rule_id, "aws-secret-access-key");
    }

    /// The same body as a websocket `response.create` message, which the proxy
    /// firewalls per-message.
    #[test]
    fn scans_websocket_response_create_message() {
        let findings = findings_for(&serde_json::json!({
            "type": "response.create",
            "model": "gpt-5.5",
            "input": [{
                "role": "user",
                "content": [{"type": "input_text",
                             "text": "aws_secret_access_key=6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr"}]
            }]
        }));
        assert_eq!(findings.len(), 1, "websocket messages must be scanned too");
    }

    /// Claude Code over the proxy speaks Anthropic Messages.
    #[test]
    fn scans_anthropic_messages_body_from_proxy() {
        let findings = findings_for(&serde_json::json!({
            "model": "claude-fable-5",
            "system": "You are Claude.",
            "messages": [{
                "role": "user",
                "content": [{"type": "text",
                             "text": "aws_secret_access_key=6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr"}]
            }]
        }));
        assert_eq!(findings.len(), 1, "expected the AWS key to be detected");
    }

    /// A secret in the system prompt is skipped by default, in every format —
    /// system prompts are full of tool docs that trip entropy rules.
    #[test]
    fn skips_system_prompts_across_formats() {
        assert!(findings_for(&serde_json::json!({
            "instructions": "aws_secret_access_key=6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr",
        }))
        .is_empty());
        assert!(findings_for(&serde_json::json!({
            "system": "aws_secret_access_key=6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr",
        }))
        .is_empty());
        assert!(findings_for(&serde_json::json!({
            "messages": [{"role": "system", "content": "aws_secret_access_key=6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr"}],
        }))
        .is_empty());
    }

    /// Clean traffic must not trip the scanner in any format.
    #[test]
    fn clean_bodies_produce_no_findings() {
        assert!(findings_for(&serde_json::json!({
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "hello"}]}]
        }))
        .is_empty());
        assert!(findings_for(&serde_json::json!({
            "messages": [{"role": "user", "content": "hello"}]
        }))
        .is_empty());
    }

    #[test]
    fn pipeline_caps_chat_enables_everything() {
        // The chat endpoint is the most aggressive — it parallelizes
        // guardrails with dispatch, runs Decision routing for `localrouter/auto`,
        // and spawns prompt compression. A regression that quietly
        // disables one of these would silently degrade
        // `/v1/chat/completions`.
        let caps = PipelineCaps::chat();
        assert!(caps.allow_compression);
        assert!(caps.allow_decision_routing);
        assert!(caps.parallel_guardrails);
    }

    #[test]
    fn pipeline_caps_responses_routes_and_runs_serial() {
        // Responses preserves the auto model and explicit mode metadata.
        // Sequential guardrails remain intentional for this adapter.
        let caps = PipelineCaps::responses();
        assert!(caps.allow_compression);
        assert!(caps.allow_decision_routing);
        assert!(!caps.parallel_guardrails);
    }

    #[test]
    fn pipeline_caps_completions_matches_chat() {
        // Legacy `/v1/completions` inherits the chat feature set
        // through the CompletionRequest → ChatCompletionRequest
        // adapter. If completions ever needed to differ from chat
        // (e.g. compression off because legacy clients never benefit
        // from collapsed prompts), this test guards the diff.
        let caps = PipelineCaps::completions();
        assert!(caps.allow_compression);
        assert!(caps.allow_decision_routing);
        assert!(caps.parallel_guardrails);
    }

    fn entry(category: &str, action: &str) -> lr_config::CategoryActionEntry {
        lr_config::CategoryActionEntry {
            category: category.to_string(),
            action: action.to_string(),
        }
    }

    #[test]
    fn merge_category_actions_returns_global_when_no_client_override() {
        let global = vec![entry("jailbreak", "ask"), entry("hate", "block")];
        let merged = merge_guardrail_category_actions(None, &global);
        assert_eq!(merged, global);
    }

    #[test]
    fn merge_category_actions_preserves_global_for_unspecified_client_categories() {
        // Sparse per-client override: only one category overridden, the rest must
        // continue to inherit from the global list (regression test for the bug
        // where a per-client list silently dropped global entries).
        let global = vec![entry("jailbreak", "ask"), entry("hate", "block")];
        let client = vec![entry("jailbreak", "allow")];
        let merged = merge_guardrail_category_actions(Some(&client), &global);

        assert!(merged.contains(&entry("hate", "block")));
        assert!(merged.contains(&entry("jailbreak", "allow")));
        assert!(!merged.contains(&entry("jailbreak", "ask")));
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn merge_category_actions_per_client_global_overrides_global_global() {
        // Per-client `__global` ("All Categories") must beat the global `__global`.
        // This is the user-reported scenario: global=Ask, per-client=Off (Allow).
        let global = vec![entry("__global", "ask")];
        let client = vec![entry("__global", "allow")];
        let merged = merge_guardrail_category_actions(Some(&client), &global);

        assert_eq!(merged, vec![entry("__global", "allow")]);
    }

    // ---- guardrails_allow_everything ----

    #[test]
    fn all_allow_policy_short_circuits_the_scan() {
        // The user-reported "GuardRails is off but still runs" config: All
        // Categories → Allow, plus the UI's per-model-type grouping node.
        let actions = vec![
            entry("__global", "allow"),
            entry("__model:llama_guard", "allow"),
        ];
        assert!(guardrails_allow_everything(&actions));
    }

    #[test]
    fn specific_block_prevents_the_short_circuit() {
        let actions = vec![entry("__global", "allow"), entry("hate", "block")];
        assert!(!guardrails_allow_everything(&actions));
    }

    #[test]
    fn model_type_group_block_prevents_the_short_circuit() {
        // A model-type group set above Allow can still flag, so the scan must run.
        let actions = vec![
            entry("__global", "allow"),
            entry("__model:llama_guard", "ask"),
        ];
        assert!(!guardrails_allow_everything(&actions));
    }

    #[test]
    fn missing_global_entry_prevents_the_short_circuit() {
        // Without a `__global` fallback, categories that aren't listed keep the
        // engine's default action (Ask), so the scan is still meaningful.
        let actions = vec![entry("hate", "allow"), entry("jailbreak", "allow")];
        assert!(!guardrails_allow_everything(&actions));
    }

    #[test]
    fn global_ask_prevents_the_short_circuit() {
        let actions = vec![entry("__global", "ask")];
        assert!(!guardrails_allow_everything(&actions));
    }

    // === prompt compression ===

    #[test]
    fn empty_chat_fields_of_the_popup_editor_are_no_change() {
        use serde_json::json;
        let request = json!({"model": "a/b", "input": "Hi", "speed": 1.0, "size": null});
        for same in [
            json!(null),
            json!({}),
            request.clone(),
            json!({"model": "a/b", "speed": 1, "size": null}),
            json!({"model": "a/b", "messages": [], "max_tokens": null}),
        ] {
            assert!(!changes_request(&request, &same), "{same}");
        }
        for changed in [
            json!({"model": "a/c"}),
            json!({"input": null}),
            json!({"speed": 1.5}),
            json!({"size": "1024x1024"}),
            json!({"max_tokens": 5}),
            json!("text"),
        ] {
            assert!(changes_request(&request, &changed), "{changed}");
        }
    }

    /// Only plain text that got shorter is replaced; everything else of the
    /// conversation reaches the provider as the client sent it.
    #[test]
    fn compression_changes_only_text() {
        let request: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
            "model": "p/m",
            "messages": [
                {"role": "user", "content": "a long question", "name": "ann"},
                {"role": "assistant", "content": null, "reasoning_content": "hm",
                 "tool_calls": [{"id": "call_1", "type": "function",
                                 "function": {"name": "look", "arguments": "{}"}}]},
                {"role": "tool", "content": "a long result", "tool_call_id": "call_1"},
                {"role": "user", "content": [
                    {"type": "text", "text": "what is this"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}]},
                {"role": "user", "content": "short"}
            ]
        }))
        .unwrap();
        let mut messages = request.messages.clone();
        let inputs: Vec<_> = messages.iter().map(compressible_text).collect();
        assert_eq!(inputs[1], None, "tool calls only");
        assert_eq!(inputs[3], None, "an image");

        let compressed: Vec<_> = ["long question", "", "long result", "", "short"]
            .iter()
            .zip(&messages)
            .map(|(content, message)| lr_compression::CompressedMessage {
                role: message.role.clone(),
                content: content.to_string(),
            })
            .collect();
        apply_compressed_messages(&mut messages, &compressed);

        let mut expected = serde_json::to_value(&request.messages).unwrap();
        expected[0]["content"] = "long question".into();
        expected[2]["content"] = "long result".into();
        assert_eq!(serde_json::to_value(&messages).unwrap(), expected);

        // A result that does not line up is not applied.
        apply_compressed_messages(&mut messages, &compressed[1..]);
        assert_eq!(serde_json::to_value(&messages).unwrap(), expected);
    }

    // === build_flagged_text_preview tests ===

    use lr_guardrails::text_extractor::ExtractedText;

    #[test]
    fn test_build_flagged_text_preview_ascii() {
        let texts = vec![ExtractedText {
            text: "a".repeat(600),
            message_index: Some(0),
            label: "user".to_string(),
            role: "user".to_string(),
        }];
        let result = build_flagged_text_preview(&texts);
        assert!(result.len() <= 500);
        assert!(result.ends_with("..."));
        assert!(result.starts_with("[user] "));
    }

    #[test]
    fn test_build_flagged_text_preview_empty() {
        let result = build_flagged_text_preview(&[]);
        assert_eq!(result, "");
    }

    #[test]
    fn test_build_flagged_text_preview_multibyte_utf8() {
        // Each Chinese character is 3 bytes. Fill with enough to exceed MAX_LEN.
        let text = "你好世界".repeat(200); // 4 chars * 200 = 800 chars, 2400 bytes
        let texts = vec![ExtractedText {
            text,
            message_index: Some(0),
            label: "user".to_string(),
            role: "user".to_string(),
        }];
        let result = build_flagged_text_preview(&texts);
        // Must not panic and must be valid UTF-8
        assert!(result.ends_with("..."));
        assert!(result.starts_with("[user] "));
    }

    #[test]
    fn test_build_flagged_text_preview_emoji() {
        // Emoji are 4 bytes each
        let text = "😀".repeat(200);
        let texts = vec![ExtractedText {
            text,
            message_index: Some(0),
            label: "user".to_string(),
            role: "user".to_string(),
        }];
        let result = build_flagged_text_preview(&texts);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_build_flagged_text_preview_short_text() {
        let texts = vec![ExtractedText {
            text: "Hello".to_string(),
            message_index: Some(0),
            label: "user".to_string(),
            role: "user".to_string(),
        }];
        let result = build_flagged_text_preview(&texts);
        assert_eq!(result, "[user] Hello");
        assert!(!result.ends_with("..."));
    }

    #[test]
    fn test_build_flagged_text_preview_prefers_user() {
        let texts = vec![
            ExtractedText {
                text: "system prompt".to_string(),
                message_index: Some(0),
                label: "system".to_string(),
                role: "system".to_string(),
            },
            ExtractedText {
                text: "user message".to_string(),
                message_index: Some(1),
                label: "user".to_string(),
                role: "user".to_string(),
            },
        ];
        let result = build_flagged_text_preview(&texts);
        assert_eq!(result, "[user] user message");
    }
}

#[cfg(test)]
mod secret_scan_quality_tests {
    use super::*;

    #[test]
    fn structured_tool_private_keys_redact_the_original_multiline_value() {
        let material = "whtWShJK3py2Nh1bWey7TsPWCMmmPRsRIs0cg240wR5nPxMgnPFkNj6Dl0IbSfxxVikEf/GcBB/TEZ5PhCH5a2Px9L8ihbSWxS+T2qPjUrE3Xtt5QSqydTGneV72XJxG";
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{material}\n-----END PRIVATE KEY-----\n");
        let mut body = serde_json::json!({"messages":[{"role":"assistant", "content":[{
            "type":"tool_use", "name":"write", "input":{"private_key":pem}
        }]}]});
        let texts = lr_guardrails::text_extractor::extract_request_text(&body);
        let engine =
            lr_secret_scanner::SecretScanEngine::new(&lr_secret_scanner::SecretScanEngineConfig {
                entropy_threshold: 3.5,
                allowlist: vec![],
                scan_system_messages: false,
            })
            .unwrap();
        let result = engine.scan(
            &texts
                .iter()
                .enumerate()
                .map(|(i, t)| lr_secret_scanner::ExtractedText {
                    text: t.text.clone(),
                    label: t.label.clone(),
                    message_index: i,
                })
                .collect::<Vec<_>>(),
        );
        assert_eq!(result.findings.len(), 1);
        assert_eq!(result.findings[0].raw_text, pem);
        let mask = secret_scan_mask(&result);
        let details = secret_scan_popup_content(&result, &texts, &body);
        assert!(!details.request_json.unwrap().contains(material));
        mask.apply(&mut body);
        assert!(!body.to_string().contains(material));
        assert_eq!(
            body["messages"][0]["content"][0]["input"]["private_key"],
            lr_secret_scanner::redaction::REDACTION_MESSAGE
        );
    }

    #[test]
    fn scanner_extracts_anthropic_tools_and_masks_monitor_excerpt() {
        let secret = "6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr";
        for content in [
            serde_json::json!({"type":"tool_use", "id":"1", "name":"run", "input":{"AWS_SECRET_ACCESS_KEY":secret}}),
            serde_json::json!({"type":"tool_result", "tool_use_id":"1", "content":[{"type":"text", "text":format!("AWS_SECRET_ACCESS_KEY={secret}")}]}),
        ] {
            let body = serde_json::json!({"messages":[{"role":"user", "content":[content]}]});
            let texts = lr_guardrails::text_extractor::extract_request_text(&body);
            let engine = lr_secret_scanner::SecretScanEngine::new(
                &lr_secret_scanner::SecretScanEngineConfig {
                    entropy_threshold: 3.0,
                    allowlist: vec![],
                    scan_system_messages: false,
                },
            )
            .unwrap();
            let result = engine.scan(
                &texts
                    .iter()
                    .enumerate()
                    .map(|(i, t)| lr_secret_scanner::ExtractedText {
                        label: t.label.clone(),
                        text: t.text.clone(),
                        message_index: i,
                    })
                    .collect::<Vec<_>>(),
            );
            assert_eq!(result.findings.len(), 1);
            assert_eq!(result.findings[0].raw_text, secret);
            let preview = secret_scan_mask(&result).apply_text(&texts[0].text);
            assert!(!preview.contains(secret));
            assert!(preview.contains(lr_secret_scanner::redaction::REDACTION_MESSAGE));
        }
    }
}
