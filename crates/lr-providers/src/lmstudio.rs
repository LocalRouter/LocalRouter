//! LM Studio provider implementation
//!
//! LM Studio is a desktop application for running LLMs locally with an OpenAI-compatible API.
//! Default endpoint: http://localhost:1234/v1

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
    ProviderHealth, PullProgress, TokenUsage, Tool, ToolCallDelta, ToolChoice,
};
use crate::chat_translate::JsonOutput;
use crate::openai_compatible::stream_usage;
use lr_types::{AppError, AppResult};

/// LM Studio provider for local model inference
pub struct LMStudioProvider {
    base_url: String,
    api_key: Option<String>,
    client: ClientWithMiddleware,
}

impl LMStudioProvider {
    /// Creates a new LM Studio provider with default settings
    pub fn new() -> Self {
        Self {
            base_url: "http://localhost:1234/v1".to_string(),
            api_key: None,
            client: crate::http_client::default_client(),
        }
    }

    /// Creates a new LM Studio provider with custom base URL
    pub fn with_base_url(base_url: String) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: None,
            client: crate::http_client::default_client(),
        }
    }

    /// Creates a new LM Studio provider with optional API key
    pub fn with_api_key(mut self, api_key: Option<String>) -> Self {
        self.api_key = api_key;
        self
    }

    /// Create from configuration
    pub fn from_config(config: Option<&serde_json::Value>) -> AppResult<Self> {
        let base_url = if let Some(cfg) = config {
            cfg.get("base_url")
                .and_then(|v| v.as_str())
                .unwrap_or("http://localhost:1234/v1")
                .to_string()
        } else {
            "http://localhost:1234/v1".to_string()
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

    /// Derive the management API base URL (strip /v1 suffix)
    fn management_base_url(&self) -> String {
        self.base_url
            .trim_end_matches('/')
            .trim_end_matches("/v1")
            .to_string()
    }
}

impl Default for LMStudioProvider {
    fn default() -> Self {
        Self::new()
    }
}

// LM Studio API response types (OpenAI-compatible)

#[derive(Debug, Deserialize)]
struct LMStudioModel {
    id: String,
}

#[derive(Debug, Deserialize)]
struct LMStudioModelsResponse {
    #[serde(default)]
    data: Vec<LMStudioModel>,
}

/// LM Studio takes only JSON Schemas as `response_format`.
fn response_format(output: JsonOutput<'_>) -> serde_json::Value {
    match output {
        JsonOutput::Object => JsonOutput::Schema(&serde_json::json!({ "type": "object" })).openai(),
        schema => schema.openai(),
    }
}

#[derive(Debug, Serialize)]
struct LMStudioChatRequest {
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
    #[serde(default)]
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct LMStudioChatResponse {
    id: String,
    object: String,
    created: i64,
    model: String,
    choices: Vec<LMStudioChoice>,
    usage: LMStudioUsage,
}

#[derive(Debug, Deserialize)]
struct LMStudioChoice {
    index: u32,
    message: ChatMessage,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LMStudioUsage {
    prompt_tokens: u32,
    completion_tokens: u32,
    total_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct LMStudioStreamChunk {
    id: String,
    object: String,
    created: i64,
    model: String,
    choices: Vec<LMStudioStreamChoice>,
    /// Upstream usage, when the server reports it (on the final chunk or
    /// a usage-only chunk with empty `choices`).
    #[serde(default)]
    usage: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct LMStudioStreamChoice {
    index: u32,
    delta: LMStudioDelta,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LMStudioDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCallDelta>>,
}

// LM Studio model download API types

#[derive(Debug, Deserialize)]
struct LMStudioDownloadResponse {
    #[serde(default)]
    job_id: Option<String>,
    status: String,
}

#[derive(Debug, Deserialize)]
struct LMStudioDownloadStatus {
    #[allow(dead_code)]
    // Deserialized from the API response; required, so it stays part of the shape.
    job_id: String,
    status: String,
    #[serde(default)]
    total_size_bytes: Option<u64>,
    #[serde(default)]
    downloaded_bytes: Option<u64>,
}

#[async_trait]
impl ModelProvider for LMStudioProvider {
    fn name(&self) -> &str {
        "lmstudio"
    }

    async fn health_check(&self) -> ProviderHealth {
        let start = Instant::now();

        let mut request = self.client.get(format!("{}/models", self.base_url));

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
                            "LM Studio API returned status: {}",
                            response.status()
                        )),
                    }
                }
            }
            Err(e) => ProviderHealth {
                status: HealthStatus::Unhealthy,
                latency_ms: None,
                last_checked: Utc::now(),
                error_message: Some(format!("Failed to connect to LM Studio: {}", e)),
            },
        }
    }

    async fn list_models(&self) -> AppResult<Vec<ModelInfo>> {
        debug!("Fetching LM Studio models from {}", self.base_url);

        let mut request = self.client.get(format!("{}/models", self.base_url));

        if let Some(auth) = self.auth_header() {
            request = request.header("Authorization", auth);
        }

        let response = request
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to fetch LM Studio models: {}", e)))?;

        if !response.status().is_success() {
            return Err(AppError::Provider(format!(
                "LM Studio API returned status: {}",
                response.status()
            )));
        }

        let body = response.text().await.map_err(|e| {
            AppError::Provider(format!("Failed to read LM Studio models response: {}", e))
        })?;

        let models_response: LMStudioModelsResponse = serde_json::from_str(&body).map_err(|e| {
            debug!("LM Studio raw response: {}", body);
            AppError::Provider(format!("Failed to parse LM Studio models response: {}", e))
        })?;

        let models: Vec<ModelInfo> = models_response
            .data
            .into_iter()
            .map(|model| {
                ModelInfo {
                    id: model.id.clone(),
                    name: model.id,
                    provider: "lmstudio".to_string(),
                    parameter_count: None, // LM Studio doesn't expose parameter count
                    context_window: 4096,  // Default, actual value depends on loaded model
                    supports_streaming: true,
                    capabilities: vec![Capability::Chat, Capability::Completion],
                    detailed_capabilities: None,
                }
                .enrich_with_catalog_by_name()
            }) // Use model-only search for multi-provider system
            .collect();

        debug!("Found {} LM Studio models", models.len());
        Ok(models)
    }

    async fn get_pricing(&self, _model: &str) -> AppResult<PricingInfo> {
        // LM Studio is free (local execution)
        Ok(PricingInfo::free())
    }

    fn enforces_json(&self) -> bool {
        true
    }

    async fn complete(&self, mut request: CompletionRequest) -> AppResult<CompletionResponse> {
        debug!("Sending completion request to LM Studio: {}", self.base_url);

        let response_format = crate::chat_translate::json_setting(&mut request, response_format);
        let lmstudio_request = LMStudioChatRequest {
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
            stream: false,
        };

        let mut req = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("Content-Type", "application/json")
            .json(&lmstudio_request);

        if let Some(auth) = self.auth_header() {
            req = req.header("Authorization", auth);
        }

        let response = req
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("LM Studio request failed", e))?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("LM Studio", response).await);
        }

        let lmstudio_response: LMStudioChatResponse = response.json().await.map_err(|e| {
            AppError::Provider(format!("Failed to parse LM Studio response: {}", e))
        })?;

        Ok(CompletionResponse {
            id: lmstudio_response.id,
            object: lmstudio_response.object,
            created: lmstudio_response.created,
            model: lmstudio_response.model,
            provider: self.name().to_string(),
            choices: lmstudio_response
                .choices
                .into_iter()
                .map(|choice| CompletionChoice {
                    index: choice.index,
                    message: choice.message,
                    finish_reason: choice.finish_reason,
                    logprobs: None, // LMStudio does not support logprobs
                })
                .collect(),
            usage: TokenUsage {
                prompt_tokens: lmstudio_response.usage.prompt_tokens,
                completion_tokens: lmstudio_response.usage.completion_tokens,
                total_tokens: lmstudio_response.usage.total_tokens,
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

    fn supports_pull(&self) -> bool {
        true
    }

    async fn pull_model(
        &self,
        model_name: &str,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<PullProgress>> + Send>>> {
        let mgmt_url = self.management_base_url();
        let download_url = format!("{}/api/v1/models/download", mgmt_url);

        let body = serde_json::json!({
            "model": model_name,
        });

        let mut req = self.client.post(&download_url).json(&body);
        if let Some(auth) = self.auth_header() {
            req = req.header("Authorization", auth);
        }

        let response = req
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("LM Studio download request failed: {}", e)))?;

        if !response.status().is_success() {
            let status = response.status();
            let body_text = response.text().await.unwrap_or_default();
            return Err(AppError::Provider(format!(
                "LM Studio download failed ({}): {}",
                status, body_text
            )));
        }

        let download_response: LMStudioDownloadResponse = response.json().await.map_err(|e| {
            AppError::Provider(format!(
                "Failed to parse LM Studio download response: {}",
                e
            ))
        })?;

        // Handle already-downloaded case
        if download_response.status == "already_downloaded" {
            let stream = async_stream::stream! {
                yield Ok(PullProgress {
                    status: "success".to_string(),
                    total: None,
                    completed: None,
                });
            };
            return Ok(Box::pin(stream));
        }

        let job_id = download_response.job_id.ok_or_else(|| {
            AppError::Provider("LM Studio download response missing job_id".to_string())
        })?;

        let status_url = format!("{}/api/v1/models/download/status/{}", mgmt_url, job_id);
        let client = self.client.clone();
        let auth = self.auth_header();

        let stream = async_stream::stream! {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;

                let mut req = client.get(&status_url);
                if let Some(ref auth_header) = auth {
                    req = req.header("Authorization", auth_header.clone());
                }

                match req.send().await {
                    Ok(resp) => {
                        if !resp.status().is_success() {
                            yield Err(AppError::Provider(format!(
                                "LM Studio download status check failed: {}",
                                resp.status()
                            )));
                            break;
                        }

                        match resp.json::<LMStudioDownloadStatus>().await {
                            Ok(status) => {
                                match status.status.as_str() {
                                    "completed" => {
                                        yield Ok(PullProgress {
                                            status: "success".to_string(),
                                            total: status.total_size_bytes,
                                            completed: status.total_size_bytes,
                                        });
                                        break;
                                    }
                                    "failed" => {
                                        yield Err(AppError::Provider(
                                            "LM Studio model download failed".to_string(),
                                        ));
                                        break;
                                    }
                                    _ => {
                                        yield Ok(PullProgress {
                                            status: format!("downloading ({})", status.status),
                                            total: status.total_size_bytes,
                                            completed: status.downloaded_bytes,
                                        });
                                    }
                                }
                            }
                            Err(e) => {
                                yield Err(AppError::Provider(format!(
                                    "Failed to parse LM Studio download status: {}",
                                    e
                                )));
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        yield Err(AppError::Provider(format!(
                            "LM Studio download status request failed: {}",
                            e
                        )));
                        break;
                    }
                }
            }
        };

        Ok(Box::pin(stream))
    }

    async fn stream_complete(
        &self,
        mut request: CompletionRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<CompletionChunk>> + Send>>> {
        debug!(
            "Sending streaming completion request to LM Studio: {}",
            self.base_url
        );

        let response_format = crate::chat_translate::json_setting(&mut request, response_format);
        let lmstudio_request = LMStudioChatRequest {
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
            stream: true,
        };

        let mut req = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("Content-Type", "application/json")
            .json(&lmstudio_request);

        if let Some(auth) = self.auth_header() {
            req = req.header("Authorization", auth);
        }

        let response = req.send().await.map_err(|e| {
            crate::http_client::transport_error("LM Studio streaming request failed", e)
        })?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("LM Studio", response).await);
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
        match serde_json::from_str::<LMStudioStreamChunk>(json_str) {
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
                "Failed to parse LM Studio chunk: {}",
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
        let provider = LMStudioProvider::new();
        assert_eq!(provider.name(), "lmstudio");
    }

    #[test]
    fn test_default_base_url() {
        let provider = LMStudioProvider::new();
        assert_eq!(provider.base_url, "http://localhost:1234/v1");
    }

    #[test]
    fn test_custom_base_url() {
        let provider = LMStudioProvider::with_base_url("http://localhost:5678/v1".to_string());
        assert_eq!(provider.base_url, "http://localhost:5678/v1");
    }

    #[test]
    fn test_base_url_trailing_slash() {
        let provider = LMStudioProvider::with_base_url("http://localhost:1234/v1/".to_string());
        assert_eq!(provider.base_url, "http://localhost:1234/v1");
    }

    #[test]
    fn test_auth_header_with_key() {
        let provider = LMStudioProvider::new().with_api_key(Some("test-key".to_string()));
        assert_eq!(provider.auth_header(), Some("Bearer test-key".to_string()));
    }

    #[test]
    fn test_auth_header_without_key() {
        let provider = LMStudioProvider::new();
        assert_eq!(provider.auth_header(), None);
    }

    #[tokio::test]
    async fn test_pricing_is_free() {
        let provider = LMStudioProvider::new();
        let pricing = provider.get_pricing("any-model").await.unwrap();
        assert_eq!(pricing.input_cost_per_1k, 0.0);
        assert_eq!(pricing.output_cost_per_1k, 0.0);
    }

    /// Usage LM Studio sends is reported; it is not asked for.
    #[tokio::test]
    async fn stream_reports_upstream_usage() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let server = sse_server("/chat/completions", openai_stream(UsageAt::FinishChunk)).await;
        let provider = LMStudioProvider::with_base_url(server.uri());
        let stream = provider
            .stream_complete(stream_request("test-model"))
            .await
            .unwrap();
        assert_openai_stream(&collect(stream).await);
        assert!(!asked_for_usage(&received_body(&server).await));
    }

    #[tokio::test]
    async fn stream_survives_frames_split_across_reads() {
        use crate::openai_compatible::stream_usage::test_support::*;
        use crate::sse_lines::test_support::{reads_split_at, split_variants};

        let body = openai_stream(UsageAt::FinishChunk);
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

        let body = openai_stream(UsageAt::FinishChunk).replace("Hello", "H\u{e9}llo");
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
