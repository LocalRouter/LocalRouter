//! POST /v1/embeddings endpoint
//!
//! Convert text to vector embeddings.

use axum::{
    extract::State,
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::Engine;
use std::time::Instant;
use uuid::Uuid;

use super::access;
use crate::middleware::client_auth::ClientAuthContext;
use crate::middleware::error::{ApiErrorResponse, ApiResult};
use crate::state::{AppState, AuthContext};
use crate::types::{
    EmbeddingData, EmbeddingInput, EmbeddingRequest, EmbeddingResponse, EmbeddingVector,
};

/// POST /v1/embeddings
/// Generate embeddings for input text(s)
#[utoipa::path(
    post,
    path = "/v1/embeddings",
    tag = "embeddings",
    request_body = EmbeddingRequest,
    responses(
        (status = 200, description = "Successful response", body = crate::types::EmbeddingResponse),
        (status = 400, description = "Bad request", body = crate::types::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::types::ErrorResponse),
        (status = 402, description = "Free tier exhausted and the client may not pay", body = crate::types::ErrorResponse),
        (status = 501, description = "Not implemented yet", body = crate::types::ErrorResponse),
        (status = 500, description = "Internal server error", body = crate::types::ErrorResponse)
    ),
    security(
        ("bearer_auth" = [])
    )
)]
pub async fn embeddings(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    client_auth: Option<Extension<ClientAuthContext>>,
    super::gateway_json::TypedJson(mut request): super::gateway_json::TypedJson<EmbeddingRequest>,
) -> ApiResult<Response> {
    // Emit LLM request event to trigger tray icon indicator
    state.emit_event("llm-request", "embedding");

    // Generate session ID for correlated monitor events
    let session_id = uuid::Uuid::new_v4().to_string();

    // Emit monitor event for traffic inspection
    let request_json = serde_json::to_value(&request).unwrap_or_default();
    let mut llm_guard = super::monitor_helpers::emit_llm_call(
        &state,
        client_auth.as_ref(),
        Some(&session_id),
        "/v1/embeddings",
        &request.model,
        false,
        &request_json,
    );

    // Record client activity for connection graph
    state.record_client_activity(&auth.api_key_id);

    // Validate client is enabled and mode allows LLM access. These checks
    // and the strategy and rate-limit checks below are `access::precheck`'s
    // for this route, which the Secret Scan boundary runs before it scans.
    access::client_llm_access(&state, &auth.api_key_id).map_err(|e| llm_guard.capture_err(e))?;

    // Validate request
    if let Err(e) = validate_request(&request) {
        super::monitor_helpers::emit_validation_error(
            &state,
            client_auth.as_ref(),
            Some(&session_id),
            "/v1/embeddings",
            e.error.error.param.as_deref(),
            &e.error.error.message,
            400,
        );
        return Err(llm_guard.capture_err(e));
    }

    // Normalize auto model name: bare "auto" or custom model_name → "localrouter/auto"
    request.model = access::normalized_model(&state, &auth.api_key_id, &request.model);

    // Strategy-level model access checks
    access::strategy_model_access(&state, &auth.api_key_id, &request.model)
        .map_err(|e| llm_guard.capture_err(e))?;

    // Check rate limits
    if let Err(e) = access::rate_limit(&state, &auth.api_key_id).await {
        super::monitor_helpers::emit_rate_limit_event(
            &state,
            client_auth.as_ref(),
            Some(&session_id),
            "rate_limit_exceeded",
            "/v1/embeddings",
            &e.error.error.message,
            429,
            e.retry_after_secs,
        );
        return Err(llm_guard.capture_err(e));
    }

    super::pipeline::approve_native_request(
        &state,
        &auth,
        client_auth.as_ref(),
        &session_id,
        &request.model,
        request_json,
        "/v1/embeddings",
        &mut llm_guard,
    )
    .await?;

    // Log request summary
    {
        let client_id_short = &auth.api_key_id[..8.min(auth.api_key_id.len())];
        let input_count = match &request.input {
            EmbeddingInput::Single(_) => 1,
            EmbeddingInput::Multiple(v) => v.len(),
            EmbeddingInput::Tokens(_) => 1,
            EmbeddingInput::TokenBatches(v) => v.len(),
        };
        tracing::info!(
            "Embedding request: client={}, model={}, inputs={}",
            client_id_short,
            request.model,
            input_count,
        );
    }

    // Generate a unique ID for this request
    let request_id = format!("emb-{}", Uuid::new_v4());
    let started_at = Instant::now();

    let wants_base64 = request.encoding_format.as_deref() == Some("base64");

    // Convert server EmbeddingInput to provider EmbeddingInput
    let provider_input = match request.input.clone() {
        crate::types::EmbeddingInput::Single(s) => lr_providers::EmbeddingInput::Single(s),
        crate::types::EmbeddingInput::Multiple(v) => lr_providers::EmbeddingInput::Multiple(v),
        crate::types::EmbeddingInput::Tokens(v) => lr_providers::EmbeddingInput::Tokens(vec![v]),
        crate::types::EmbeddingInput::TokenBatches(v) => lr_providers::EmbeddingInput::Tokens(v),
    };

    // Convert to provider format
    let provider_request = lr_providers::EmbeddingRequest {
        model: request.model.clone(),
        input: provider_input,
        // Floats are the default, and the answer is encoded below. Servers
        // that do not know the field get it only from a client that sent it.
        encoding_format: (request.encoding_format.as_deref() == Some("float"))
            .then_some(lr_providers::EncodingFormat::Float),
        dimensions: request.dimensions,
        user: request.user.clone(),
    };

    // Call router to get embeddings
    let outcome = match state
        .router
        .embed(&auth.api_key_id, provider_request.clone())
        .await
    {
        Err(lr_types::AppError::FreeTierFallbackAvailable {
            retry_after_secs,
            exhausted_models,
        }) => {
            super::chat::check_free_tier_fallback(
                &state,
                &auth.api_key_id,
                &exhausted_models,
                retry_after_secs,
            )
            .await
            .map_err(|e| llm_guard.capture_err(e))?;
            state
                .router
                .embed_with_paid_fallback(&auth.api_key_id, provider_request)
                .await
        }
        other => other,
    };
    let response = match outcome {
        Ok(resp) => resp,
        Err(e) => {
            // Record failure metrics
            let err_text = e.to_string();
            let api_err: ApiErrorResponse = e.into();
            let status_code = api_err.status.as_u16();
            let latency = Instant::now().duration_since(started_at).as_millis() as u64;
            let strategy_id = state
                .client_manager
                .get_client(&auth.api_key_id)
                .map(|c| c.strategy_id.clone())
                .unwrap_or_else(|| "default".to_string());
            state.metrics_collector.record_failure(
                &auth.api_key_id,
                "unknown",
                &request.model,
                &strategy_id,
                latency,
            );

            // Log to access log (persistent storage)
            if let Err(log_err) = state.access_logger.log_failure(
                &auth.api_key_id,
                "unknown",
                &request.model,
                latency,
                &request_id,
                status_code,
            ) {
                tracing::warn!("Failed to write access log: {}", log_err);
            }

            // Emit monitor error event
            llm_guard.complete_error(&state, "unknown", &request.model, status_code, &err_text);

            tracing::error!("Embedding request failed: {}", err_text);
            return Err(api_err);
        }
    };

    let completed_at = Instant::now();
    let latency_ms = completed_at.duration_since(started_at).as_millis() as u64;

    // Get pricing info for cost calculation
    let (provider, model) = response
        .model
        .split_once('/')
        .unwrap_or(("unknown", response.model.as_str()));
    let provider = provider.to_string();
    let pricing = state.provider_registry.get_pricing(&provider, model).await;

    let cost = (response.usage.prompt_tokens as f64 / 1000.0) * pricing.input_cost_per_1k;

    // Get client's strategy_id for metrics
    let strategy_id = state
        .client_manager
        .get_client(&auth.api_key_id)
        .map(|c| c.strategy_id.clone())
        .unwrap_or_else(|| "default".to_string());

    // Record success metrics
    state
        .metrics_collector
        .record_success(&lr_monitoring::metrics::RequestMetrics {
            api_key_name: &auth.api_key_id,
            provider: &provider,
            model: &response.model,
            strategy_id: &strategy_id,
            input_tokens: response.usage.prompt_tokens as u64,
            output_tokens: 0, // Embeddings don't have output tokens
            cost_usd: cost,
            latency_ms,
        });

    // Tray graph tokens flow through the metrics collector's
    // on_metrics_recorded callback (fed by record_success above).

    // Log to access log (persistent storage)
    if let Err(e) = state.access_logger.log_success(
        &auth.api_key_id,
        &provider,
        &response.model,
        response.usage.prompt_tokens as u64,
        0, // Embeddings don't have output tokens
        cost,
        latency_ms,
        &request_id,
    ) {
        tracing::warn!("Failed to write access log: {}", e);
    }

    // Emit monitor response event
    llm_guard.complete(
        &state,
        &provider,
        &response.model,
        200,
        response.usage.prompt_tokens as u64,
        0,
        None,
        Some(cost),
        latency_ms,
        None,
        "",
        false,
    );

    // Convert provider response to API response
    let api_response = EmbeddingResponse {
        object: response.object,
        data: response
            .data
            .into_iter()
            .map(|emb| EmbeddingData {
                object: emb.object,
                embedding: embedding_vector(emb.embedding.unwrap_or_default(), wants_base64),
                index: emb.index as u32,
            })
            .collect(),
        model: response.model,
        usage: crate::types::EmbeddingUsage {
            prompt_tokens: response.usage.prompt_tokens,
            total_tokens: response.usage.total_tokens,
        },
    };

    // Log success
    tracing::info!(
        "Embedding request completed: id={}, model={}, tokens={}, latency={}ms",
        request_id,
        api_response.model,
        api_response.usage.total_tokens,
        latency_ms
    );

    // Return JSON response
    Ok(Json(api_response).into_response())
}

/// The vector in the encoding the client asked for. Base64 holds the values as
/// little-endian 32-bit floats, like OpenAI's.
fn embedding_vector(values: Vec<f32>, as_base64: bool) -> EmbeddingVector {
    if !as_base64 {
        return EmbeddingVector::Float(values);
    }
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    EmbeddingVector::Base64(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// Validate embedding request
fn validate_request(request: &EmbeddingRequest) -> ApiResult<()> {
    if request.model.is_empty() {
        return Err(ApiErrorResponse::bad_request("model is required").with_param("model"));
    }

    // Validate input is not empty
    match &request.input {
        EmbeddingInput::Single(s) => {
            if s.is_empty() {
                return Err(
                    ApiErrorResponse::bad_request("input cannot be empty").with_param("input")
                );
            }
        }
        EmbeddingInput::Multiple(v) => {
            if v.is_empty() {
                return Err(ApiErrorResponse::bad_request("input array cannot be empty")
                    .with_param("input"));
            }
            // Also check that individual strings in the array are not empty
            if v.iter().any(|s| s.is_empty()) {
                return Err(
                    ApiErrorResponse::bad_request("input array contains empty strings")
                        .with_param("input"),
                );
            }
        }
        // An empty array is read as an empty array of strings.
        EmbeddingInput::Tokens(_) => {}
        EmbeddingInput::TokenBatches(v) => {
            if v.iter().any(|tokens| tokens.is_empty()) {
                return Err(ApiErrorResponse::bad_request(
                    "input array contains empty token arrays",
                )
                .with_param("input"));
            }
        }
    }

    // Validate encoding format
    if let Some(format) = &request.encoding_format {
        if format != "float" && format != "base64" {
            return Err(ApiErrorResponse::bad_request(
                "encoding_format must be 'float' or 'base64'",
            )
            .with_param("encoding_format"));
        }
    }

    // Validate dimensions if provided
    if let Some(dimensions) = request.dimensions {
        if dimensions == 0 {
            return Err(
                ApiErrorResponse::bad_request("dimensions must be greater than 0")
                    .with_param("dimensions"),
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_request(model: &str) -> EmbeddingRequest {
        EmbeddingRequest {
            model: model.to_string(),
            input: EmbeddingInput::Single("test input".to_string()),
            encoding_format: None,
            dimensions: None,
            user: None,
        }
    }

    #[test]
    fn test_validate_embedding_request_valid() {
        let request = make_request("text-embedding-ada-002");
        assert!(validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_embedding_request_empty_model() {
        let request = make_request("");
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_embedding_request_empty_single_input() {
        let mut request = make_request("text-embedding-ada-002");
        request.input = EmbeddingInput::Single("".to_string());
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_embedding_request_empty_array() {
        let mut request = make_request("text-embedding-ada-002");
        request.input = EmbeddingInput::Multiple(vec![]);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_embedding_request_array_with_empty_string() {
        let mut request = make_request("text-embedding-ada-002");
        request.input = EmbeddingInput::Multiple(vec!["hello".to_string(), "".to_string()]);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_embedding_request_invalid_encoding_format() {
        let mut request = make_request("text-embedding-ada-002");
        request.encoding_format = Some("invalid".to_string());
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_embedding_request_valid_encoding_formats() {
        let mut request = make_request("text-embedding-ada-002");
        request.encoding_format = Some("float".to_string());
        assert!(validate_request(&request).is_ok());

        request.encoding_format = Some("base64".to_string());
        assert!(validate_request(&request).is_ok());
    }

    #[test]
    fn test_validate_embedding_request_zero_dimensions() {
        let mut request = make_request("text-embedding-ada-002");
        request.dimensions = Some(0);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn test_validate_embedding_request_valid_dimensions() {
        let mut request = make_request("text-embedding-ada-002");
        request.dimensions = Some(256);
        assert!(validate_request(&request).is_ok());
    }
}
