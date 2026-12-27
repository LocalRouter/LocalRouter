//! llama.cpp (llama-server) provider implementation
//!
//! llama.cpp provides a high-performance local inference server with an OpenAI-compatible API.
//! Default endpoint: http://localhost:8080/v1

use async_trait::async_trait;
use chrono::Utc;
use futures::Stream;
use reqwest_middleware::ClientWithMiddleware;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::time::Instant;
use tracing::debug;

use super::{
    Capability, ChatMessage, ChunkChoice, ChunkDelta, CompletionChoice, CompletionChunk,
    CompletionRequest, CompletionResponse, HealthStatus, ModelInfo, ModelProvider, PricingInfo,
    ProviderHealth, TokenUsage, Tool, ToolCallDelta, ToolChoice,
};
use crate::openai_compatible::stream_usage;
use lr_types::{AppError, AppResult};

/// llama.cpp provider for local model inference
pub struct LlamaCppProvider {
    base_url: String,
    api_key: Option<String>,
    client: ClientWithMiddleware,
}

impl LlamaCppProvider {
    /// Creates a new llama.cpp provider with default settings
    pub fn new() -> Self {
        Self {
            base_url: "http://localhost:8080/v1".to_string(),
            api_key: None,
            client: crate::http_client::default_client(),
        }
    }

    /// Creates a new llama.cpp provider with custom base URL
    pub fn with_base_url(base_url: String) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: None,
            client: crate::http_client::default_client(),
        }
    }

    /// Creates a new llama.cpp provider with optional API key
    pub fn with_api_key(mut self, api_key: Option<String>) -> Self {
        self.api_key = api_key;
        self
    }

    /// Create from configuration
    pub fn from_config(config: Option<&serde_json::Value>) -> AppResult<Self> {
        let base_url = if let Some(cfg) = config {
            cfg.get("base_url")
                .and_then(|v| v.as_str())
                .unwrap_or("http://localhost:8080/v1")
                .to_string()
        } else {
            "http://localhost:8080/v1".to_string()
        };

        let api_key = config
            .and_then(|cfg| cfg.get("api_key"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        Ok(Self::with_base_url(base_url).with_api_key(api_key))
    }

    /// Build authorization header if API key is present
    fn auth_header(&self) -> Option<String> {
        self.api_key.as_ref().map(|key| format!("Bearer {}", key))
    }
}

impl Default for LlamaCppProvider {
    fn default() -> Self {
        Self::new()
    }
}

// llama.cpp API response types (OpenAI-compatible)

#[derive(Debug, Deserialize)]
struct LlamaCppModel {
    id: String,
    #[allow(dead_code)]
    // Deserialized from the API response; required, so it stays part of the shape.
    object: String,
}

#[derive(Debug, Deserialize)]
struct LlamaCppModelsResponse {
    data: Vec<LlamaCppModel>,
}

#[derive(Debug, Serialize)]
struct LlamaCppChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Tool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<ToolChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logprobs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_logprobs: Option<u32>,
    #[serde(default)]
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct LlamaCppChatResponse {
    id: String,
    object: String,
    created: i64,
    model: String,
    choices: Vec<LlamaCppChoice>,
    usage: LlamaCppUsage,
}

#[derive(Debug, Deserialize)]
struct LlamaCppChoice {
    index: u32,
    message: ChatMessage,
    finish_reason: Option<String>,
    #[serde(default)]
    logprobs: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct LlamaCppUsage {
    prompt_tokens: u32,
    completion_tokens: u32,
    total_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct LlamaCppStreamChunk {
    id: String,
    object: String,
    created: i64,
    model: String,
    choices: Vec<LlamaCppStreamChoice>,
    /// Upstream usage, when the server reports it (on the final chunk or
    /// a usage-only chunk with empty `choices`).
    #[serde(default)]
    usage: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct LlamaCppStreamChoice {
    index: u32,
    delta: LlamaCppDelta,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LlamaCppDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[async_trait]
impl ModelProvider for LlamaCppProvider {
    /// llama-server returns OpenAI-format `logprobs` / `top_logprobs` on
    /// `/v1/chat/completions`.
    fn supports_feature(&self, feature: &str) -> bool {
        feature == "logprobs"
    }

    fn name(&self) -> &str {
        "llamacpp"
    }

    async fn health_check(&self) -> ProviderHealth {
        let start = Instant::now();

        // llama.cpp has a dedicated /health endpoint at the server root (not under /v1)
        let health_url = self
            .base_url
            .trim_end_matches("/v1")
            .trim_end_matches('/')
            .to_string()
            + "/health";

        let mut request = self.client.get(&health_url);

        if let Some(auth) = self.auth_header() {
            request = request.header("Authorization", auth);
        }

        let result = request.send().await;
        let latency_ms = start.elapsed().as_millis() as u64;

        match result {
            Ok(response) => {
                if response.status().is_success() {
                    ProviderHealth {
                        status: HealthStatus::Healthy,
                        latency_ms: Some(latency_ms),
                        last_checked: Utc::now(),
                        error_message: None,
                    }
                } else {
                    ProviderHealth {
                        status: HealthStatus::Unhealthy,
                        latency_ms: Some(latency_ms),
                        last_checked: Utc::now(),
                        error_message: Some(format!(
                            "llama.cpp API returned status: {}",
                            response.status()
                        )),
                    }
                }
            }
            Err(e) => ProviderHealth {
                status: HealthStatus::Unhealthy,
                latency_ms: None,
                last_checked: Utc::now(),
                error_message: Some(format!("Failed to connect to llama.cpp: {}", e)),
            },
        }
    }

    async fn list_models(&self) -> AppResult<Vec<ModelInfo>> {
        debug!("Fetching llama.cpp models from {}", self.base_url);

        let mut request = self.client.get(format!("{}/models", self.base_url));

        if let Some(auth) = self.auth_header() {
            request = request.header("Authorization", auth);
        }

        let response = request
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to fetch llama.cpp models: {}", e)))?;

        if !response.status().is_success() {
            return Err(AppError::Provider(format!(
                "llama.cpp API returned status: {}",
                response.status()
            )));
        }

        let models_response: LlamaCppModelsResponse = response.json().await.map_err(|e| {
            AppError::Provider(format!("Failed to parse llama.cpp models response: {}", e))
        })?;

        let models: Vec<ModelInfo> = models_response
            .data
            .into_iter()
            .map(|model| {
                ModelInfo {
                    id: model.id.clone(),
                    name: model.id,
                    provider: "llamacpp".to_string(),
                    parameter_count: None,
                    context_window: 4096,
                    supports_streaming: true,
                    capabilities: vec![Capability::Chat, Capability::Completion],
                    detailed_capabilities: None,
                }
                .enrich_with_catalog_by_name()
            })
            .collect();

        debug!("Found {} llama.cpp models", models.len());
        Ok(models)
    }

    async fn get_pricing(&self, _model: &str) -> AppResult<PricingInfo> {
        Ok(PricingInfo::free())
    }

    fn enforces_json(&self) -> bool {
        true
    }

    async fn complete(&self, mut request: CompletionRequest) -> AppResult<CompletionResponse> {
        debug!("Sending completion request to llama.cpp: {}", self.base_url);

        let response_format =
            crate::chat_translate::json_setting(&mut request, |output| output.openai());
        let llamacpp_request = LlamaCppChatRequest {
            model: request.model.clone(),
            messages: request.messages.clone(),
            temperature: request.temperature,
            max_tokens: request.max_tokens,
            top_p: request.top_p,
            frequency_penalty: request.frequency_penalty,
            presence_penalty: request.presence_penalty,
            stop: request.stop.clone(),
            tools: request.tools.clone(),
            tool_choice: request.tool_choice.clone(),
            response_format,
            logprobs: request.logprobs,
            top_logprobs: request.top_logprobs,
            stream: false,
        };

        let mut req = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("Content-Type", "application/json")
            .json(&llamacpp_request);

        if let Some(auth) = self.auth_header() {
            req = req.header("Authorization", auth);
        }

        let response = req
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("llama.cpp request failed", e))?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("llama.cpp", response).await);
        }

        let llamacpp_response: LlamaCppChatResponse = response.json().await.map_err(|e| {
            AppError::Provider(format!("Failed to parse llama.cpp response: {}", e))
        })?;

        Ok(CompletionResponse {
            id: llamacpp_response.id,
            object: llamacpp_response.object,
            created: llamacpp_response.created,
            model: llamacpp_response.model,
            provider: self.name().to_string(),
            choices: llamacpp_response
                .choices
                .into_iter()
                .map(|choice| CompletionChoice {
                    index: choice.index,
                    message: choice.message,
                    finish_reason: choice.finish_reason,
                    logprobs: choice
                        .logprobs
                        .as_ref()
                        .and_then(super::Logprobs::from_wire),
                })
                .collect(),
            usage: TokenUsage {
                prompt_tokens: llamacpp_response.usage.prompt_tokens,
                completion_tokens: llamacpp_response.usage.completion_tokens,
                total_tokens: llamacpp_response.usage.total_tokens,
                prompt_tokens_details: None,
                completion_tokens_details: None,
            },
            system_fingerprint: None,
            service_tier: None,
            extensions: None,
            routellm_win_rate: None,
            request_usage_entries: None,
        })
    }

    async fn stream_complete(
        &self,
        mut request: CompletionRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<CompletionChunk>> + Send>>> {
        debug!(
            "Sending streaming completion request to llama.cpp: {}",
            self.base_url
        );

        let response_format =
            crate::chat_translate::json_setting(&mut request, |output| output.openai());
        let llamacpp_request = LlamaCppChatRequest {
            model: request.model.clone(),
            messages: request.messages.clone(),
            temperature: request.temperature,
            max_tokens: request.max_tokens,
            top_p: request.top_p,
            frequency_penalty: request.frequency_penalty,
            presence_penalty: request.presence_penalty,
            stop: request.stop,
            tools: request.tools,
            tool_choice: request.tool_choice,
            response_format,
            logprobs: None,
            top_logprobs: None,
            stream: true,
        };

        let mut req = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("Content-Type", "application/json")
            .json(&stream_usage::streaming_body(
                &llamacpp_request,
                "llamacpp",
            )?);

        if let Some(auth) = self.auth_header() {
            req = req.header("Authorization", auth);
        }

        let response = req.send().await.map_err(|e| {
            crate::http_client::transport_error("llama.cpp streaming request failed", e)
        })?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("llama.cpp", response).await);
        }

        Ok(stream_usage::usage_once_at_end(parse_stream(
            response.bytes_stream(),
        )))
    }
}

/// Map a streamed SSE body to completion chunks. Lines are framed across
/// reads by [`crate::sse_lines::lines`], so a frame split between network
/// reads is parsed whole.
fn parse_stream<S, B>(bytes: S) -> impl Stream<Item = AppResult<CompletionChunk>> + Send + 'static
where
    S: Stream<Item = Result<B, reqwest::Error>> + Send + 'static,
    B: AsRef<[u8]>,
{
    use futures::StreamExt;

    crate::sse_lines::lines(bytes).filter_map(|line| {
        futures::future::ready(match line {
            Ok(line) => parse_line(&line),
            Err(e) => Some(Err(AppError::Provider(
                crate::http_client::format_stream_error(&e),
            ))),
        })
    })
}

/// Parse one SSE line (`data: {...}`). Other lines and `[DONE]` yield nothing.
fn parse_line(line: &str) -> Option<AppResult<CompletionChunk>> {
    let json_str = line.strip_prefix("data: ")?;
    if json_str.trim() == "[DONE]" {
        return None;
    }
    Some(
        match serde_json::from_str::<LlamaCppStreamChunk>(json_str) {
            Ok(chunk) => Ok(CompletionChunk {
                id: chunk.id,
                object: chunk.object,
                created: chunk.created,
                model: chunk.model,
                choices: chunk
                    .choices
                    .into_iter()
                    .map(|choice| ChunkChoice {
                        index: choice.index,
                        delta: ChunkDelta {
                            annotations: None,
                            role: choice.delta.role,
                            content: choice.delta.content,
                            tool_calls: choice.delta.tool_calls,
                            reasoning_content: None,
                        },
                        finish_reason: choice.finish_reason,
                    })
                    .collect(),
                extensions: None,
                usage: chunk
                    .usage
                    .as_ref()
                    .and_then(stream_usage::parse_openai_usage),
                provider: None,
            }),
            Err(e) => Err(AppError::Provider(format!(
                "Failed to parse llama.cpp chunk: {}",
                e
            ))),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_provider_name() {
        let provider = LlamaCppProvider::new();
        assert_eq!(provider.name(), "llamacpp");
    }

    #[test]
    fn test_default_base_url() {
        let provider = LlamaCppProvider::new();
        assert_eq!(provider.base_url, "http://localhost:8080/v1");
    }

    #[test]
    fn test_custom_base_url() {
        let provider = LlamaCppProvider::with_base_url("http://localhost:9090/v1".to_string());
        assert_eq!(provider.base_url, "http://localhost:9090/v1");
    }

    #[tokio::test]
    async fn test_pricing_is_free() {
        let provider = LlamaCppProvider::new();
        let pricing = provider.get_pricing("any-model").await.unwrap();
        assert_eq!(pricing.input_cost_per_1k, 0.0);
        assert_eq!(pricing.output_cost_per_1k, 0.0);
    }

    /// llama-server only sends its usage chunk when asked through `stream_options.include_usage`.
    #[tokio::test]
    async fn stream_reports_upstream_usage() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let server = sse_server("/chat/completions", openai_stream(UsageAt::UsageOnlyChunk)).await;
        let provider = LlamaCppProvider::with_base_url(server.uri());
        let stream = provider
            .stream_complete(stream_request("test-model"))
            .await
            .unwrap();
        assert_openai_stream(&collect(stream).await);
        assert!(asked_for_usage(&received_body(&server).await));
    }

    #[tokio::test]
    async fn stream_survives_frames_split_across_reads() {
        use crate::openai_compatible::stream_usage::test_support::*;
        use crate::sse_lines::test_support::{reads_split_at, split_variants};

        let body = openai_stream(UsageAt::UsageOnlyChunk);
        for cuts in split_variants(&body) {
            let stream =
                stream_usage::usage_once_at_end(parse_stream(reads_split_at(&body, &cuts)));
            assert_openai_stream(&collect(stream).await);
        }
    }

    #[tokio::test]
    async fn stream_survives_utf8_char_and_usage_line_split_across_reads() {
        use crate::openai_compatible::stream_usage::test_support::*;
        use crate::sse_lines::test_support::reads_split_at;

        let body = openai_stream(UsageAt::UsageOnlyChunk).replace("Hello", "H\u{e9}llo");
        let mid_char = body.find('\u{e9}').unwrap() + 1;
        let mid_usage = body.rfind("\"total_tokens\"").unwrap();
        let stream = stream_usage::usage_once_at_end(parse_stream(reads_split_at(
            &body,
            &[mid_char, mid_usage],
        )));
        let chunks = collect(stream).await;
        assert_eq!(chunks.len(), 5, "role, 2 content, finish, usage");
        assert_eq!(content(&chunks), "H\u{e9}llo world");
        assert_eq!(finish_reasons(&chunks), vec!["stop"]);
        let usage = single_trailing_usage(&chunks);
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens
            ),
            (12, 5, 17)
        );
    }
}
