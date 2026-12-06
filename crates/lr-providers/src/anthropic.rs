//! Anthropic (Claude) provider implementation
//!
//! Implements the ModelProvider trait for Anthropic's Claude models.
//! Uses the Messages API format which differs from OpenAI's chat completions.

use async_trait::async_trait;
use chrono::Utc;
use futures::stream::{Stream, StreamExt};
use reqwest_middleware::ClientWithMiddleware;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::time::Instant;
use tracing::{debug, info};

use crate::openai_compatible::stream_usage;
use lr_api_keys::{keychain_trait::KeychainStorage, CachedKeychain};
use lr_types::{AppError, AppResult};

use super::{
    Capability, ChatMessage, ChunkChoice, ChunkDelta, CompletionChoice, CompletionChunk,
    CompletionRequest, CompletionResponse, FunctionCall, FunctionCallDelta, HealthStatus,
    ModelInfo, ModelProvider, PricingInfo, ProviderHealth, TokenUsage, ToolCall, ToolCallDelta,
};

const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com/v1";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const OAUTH_KEYCHAIN_SERVICE: &str = "LocalRouter-ProviderTokens";
const OAUTH_PROVIDER_ID: &str = "anthropic-claude";

/// Anthropic provider for Claude models
/// Prompt-cache read price as a multiple of the input price
/// (docs.anthropic.com/en/docs/build-with-claude/prompt-caching#pricing)
const CACHE_READ_MULTIPLIER: f64 = 0.1;
/// Prompt-cache write price (5-minute cache) as a multiple of the input price
const CACHE_WRITE_MULTIPLIER: f64 = 1.25;

pub struct AnthropicProvider {
    client: ClientWithMiddleware,
    native_client: ClientWithMiddleware,
    api_key: String,
    base_url: String,
}

impl AnthropicProvider {
    /// Create a new Anthropic provider with an API key
    pub fn new(api_key: String) -> AppResult<Self> {
        Self::with_base_url(api_key, ANTHROPIC_API_BASE.to_string())
    }

    /// Create a new Anthropic provider with a custom base URL (for testing)
    pub fn with_base_url(api_key: String, base_url: String) -> AppResult<Self> {
        let client = crate::http_client::extended_client()?;

        Ok(Self {
            client,
            native_client: crate::http_client::native_client()?,
            api_key,
            base_url: base_url.trim_end_matches('/').to_string(),
        })
    }

    /// Create a new Anthropic provider from stored API key
    ///
    /// # Arguments
    /// * `provider_name` - The provider name used to store the key (defaults to "anthropic")
    ///
    /// # Returns
    /// * `Ok(Self)` if key exists and provider created successfully
    /// * `Err(AppError)` if key doesn't exist or keyring access fails
    pub fn from_stored_key(provider_name: Option<&str>) -> AppResult<Self> {
        let name = provider_name.unwrap_or("anthropic");
        let api_key = super::key_storage::get_provider_key(name)?.ok_or_else(|| {
            AppError::Provider(format!("No API key found for provider '{}'", name))
        })?;
        Self::new(api_key)
    }

    /// Create a new Anthropic provider from OAuth tokens or API key (OAuth-first)
    ///
    /// This method checks for OAuth tokens first, and falls back to API key if:
    /// - No OAuth tokens are stored
    /// - OAuth tokens are expired and cannot be refreshed
    ///
    /// # Arguments
    /// * `provider_name` - The provider name used to store the API key (defaults to "anthropic")
    ///
    /// # Returns
    /// * `Ok(Self)` if either OAuth tokens or API key are available
    /// * `Err(AppError)` if neither OAuth nor API key authentication is available
    pub fn from_oauth_or_key(provider_name: Option<&str>) -> AppResult<Self> {
        let keychain = CachedKeychain::auto().unwrap_or_else(|_| CachedKeychain::system());

        // Try OAuth first
        if let Ok(Some(access_token)) = keychain.get(
            OAUTH_KEYCHAIN_SERVICE,
            &format!("{}_access_token", OAUTH_PROVIDER_ID),
        ) {
            info!("Using OAuth credentials for Anthropic provider");
            debug!("Loaded OAuth access token from keychain for anthropic-claude");
            return Self::new(access_token);
        }

        // Fall back to API key
        debug!("No OAuth credentials found, falling back to API key for Anthropic");
        Self::from_stored_key(provider_name)
    }

    /// Check if OAuth credentials are available for this provider
    ///
    /// # Returns
    /// * `true` if OAuth access token exists in keychain
    /// * `false` otherwise
    pub fn has_oauth_credentials() -> bool {
        let keychain = CachedKeychain::auto().unwrap_or_else(|_| CachedKeychain::system());
        keychain
            .get(
                OAUTH_KEYCHAIN_SERVICE,
                &format!("{}_access_token", OAUTH_PROVIDER_ID),
            )
            .ok()
            .flatten()
            .is_some()
    }

    /// Convert OpenAI format messages to Anthropic format
    /// Resolve the extended-thinking budget for a request, if any.
    ///
    /// Sources, in priority order:
    /// 1. `extensions.anthropic_thinking.thinking_budget` — set by the
    ///    `extended_thinking` feature adapter or passed directly by clients
    /// 2. `reasoning_effort` (OpenAI-style), translated to a token budget
    ///
    /// Budgets are clamped to Anthropic's minimum of 1024 tokens.
    fn thinking_budget(request: &CompletionRequest) -> Option<u32> {
        if let Some(budget) = request
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("anthropic_thinking"))
            .and_then(|cfg| cfg.get("thinking_budget"))
            .and_then(|v| v.as_u64())
        {
            return Some((budget as u32).max(1024));
        }

        match request.reasoning_effort.as_deref() {
            Some("minimal") => Some(1024),
            Some("low") => Some(2048),
            Some("medium") => Some(8192),
            Some("high") => Some(16384),
            _ => None,
        }
    }

    /// Compute the thinking config plus the `max_tokens`/`temperature`
    /// adjustments the Messages API requires when thinking is enabled:
    /// `max_tokens` must exceed `budget_tokens`, and `temperature` must be
    /// omitted (Anthropic only accepts 1 with thinking).
    fn thinking_params(
        request: &CompletionRequest,
    ) -> (Option<AnthropicThinkingConfig>, u32, Option<f32>) {
        let thinking =
            Self::thinking_budget(request).map(|budget_tokens| AnthropicThinkingConfig {
                config_type: "enabled".to_string(),
                budget_tokens,
            });

        let mut max_tokens = request.max_tokens.unwrap_or(4096);
        let mut temperature = request.temperature;
        if let Some(t) = &thinking {
            if max_tokens <= t.budget_tokens {
                max_tokens = t.budget_tokens.saturating_add(4096);
            }
            temperature = None;
        }

        (thinking, max_tokens, temperature)
    }

    /// Anthropic's newer Claude models use provider-controlled sampling.
    fn supports_sampling(model: &str) -> bool {
        let Some(model) = model.strip_prefix("claude-") else {
            return true;
        };
        let mut parts = model.split(['-', '.']);
        match parts.next() {
            Some("fable" | "mythos") => false,
            Some("opus" | "sonnet" | "haiku") => {
                let major = parts.next().and_then(|part| part.parse::<u8>().ok());
                // A date suffix on a major-only model is not a minor version.
                let minor = parts.next().and_then(|part| part.parse::<u8>().ok());
                major.is_none_or(|major| (major, minor.unwrap_or(0)) < (4, 7))
            }
            _ => true,
        }
    }

    fn completion_request(request: CompletionRequest, stream: bool) -> AppResult<AnthropicRequest> {
        let (system, messages) = Self::convert_messages(&request.messages)?;

        // Convert tools and tool_choice from OpenAI format to Anthropic format.
        // Anthropic has no native "none" mode — strip tools entirely to prevent tool use.
        let (tools, tool_choice) = if request
            .tool_choice
            .as_ref()
            .is_some_and(|tc| tc.is_none_mode())
        {
            (None, None)
        } else {
            let tools = request.tools.as_ref().map(|openai_tools| {
                openai_tools
                    .iter()
                    .map(|t| AnthropicTool {
                        name: t.function.name.clone(),
                        description: t.function.description.clone(),
                        input_schema: t.function.parameters.clone(),
                    })
                    .collect()
            });
            let tool_choice = request.tool_choice.as_ref().and_then(|tc| match tc {
                super::ToolChoice::Auto(s) => match s.as_str() {
                    "auto" => Some(AnthropicToolChoice {
                        choice_type: "auto".to_string(),
                        name: None,
                    }),
                    "required" => Some(AnthropicToolChoice {
                        choice_type: "any".to_string(),
                        name: None,
                    }),
                    _ => None,
                },
                super::ToolChoice::Specific { function, .. } => Some(AnthropicToolChoice {
                    choice_type: "tool".to_string(),
                    name: Some(function.name.clone()),
                }),
            });
            (tools, tool_choice)
        };

        let (thinking, max_tokens, temperature) = Self::thinking_params(&request);
        let (temperature, top_p) = if Self::supports_sampling(&request.model) {
            // Older Claude models accept only one of temperature and top_p.
            // With extended thinking, only top_p in [0.95, 1] is supported.
            let top_p = request.top_p.filter(|p| {
                temperature.is_none() && (thinking.is_none() || (0.95..=1.0).contains(p))
            });
            (temperature, top_p)
        } else {
            (None, None)
        };
        Ok(AnthropicRequest {
            model: request.model,
            messages,
            system,
            max_tokens,
            temperature,
            top_p,
            stop_sequences: request.stop,
            stream: Some(stream),
            tools,
            tool_choice,
            thinking,
        })
    }

    fn convert_messages(
        messages: &[ChatMessage],
    ) -> AppResult<(Option<String>, Vec<AnthropicMessage>)> {
        let mut system_prompt = None;
        let mut anthropic_messages = Vec::new();

        for msg in messages {
            match msg.role.as_str() {
                "system" => {
                    // Anthropic uses a separate system parameter
                    if system_prompt.is_some() {
                        return Err(AppError::Provider(
                            "Multiple system messages not supported".to_string(),
                        ));
                    }
                    system_prompt = Some(msg.content.as_text());
                }
                "user" => {
                    // User messages can include tool results
                    if let Some(tool_call_id) = &msg.tool_call_id {
                        // This is a tool result message
                        let content = AnthropicMessageContent::Blocks(vec![
                            AnthropicContentBlock::ToolResult {
                                tool_use_id: tool_call_id.clone(),
                                content: msg.content.as_text(),
                            },
                        ]);
                        anthropic_messages.push(AnthropicMessage {
                            role: "user".to_string(),
                            content,
                        });
                    } else {
                        // Regular user message
                        anthropic_messages.push(AnthropicMessage {
                            role: msg.role.clone(),
                            content: AnthropicMessageContent::Text(msg.content.as_text()),
                        });
                    }
                }
                "assistant" => {
                    // Assistant messages can include tool calls
                    if let Some(tool_calls) = &msg.tool_calls {
                        // Convert tool calls to Anthropic tool_use blocks
                        let mut blocks = Vec::new();

                        // Add text content if present and non-empty
                        let text_content = msg.content.as_text();
                        if !text_content.is_empty() {
                            blocks.push(AnthropicContentBlock::Text { text: text_content });
                        }

                        // Add tool use blocks
                        for tool_call in tool_calls {
                            let input: serde_json::Value =
                                serde_json::from_str(&tool_call.function.arguments)
                                    .unwrap_or(serde_json::json!({}));
                            blocks.push(AnthropicContentBlock::ToolUse {
                                id: tool_call.id.clone(),
                                name: tool_call.function.name.clone(),
                                input,
                            });
                        }

                        anthropic_messages.push(AnthropicMessage {
                            role: msg.role.clone(),
                            content: AnthropicMessageContent::Blocks(blocks),
                        });
                    } else {
                        // Regular assistant message
                        anthropic_messages.push(AnthropicMessage {
                            role: msg.role.clone(),
                            content: AnthropicMessageContent::Text(msg.content.as_text()),
                        });
                    }
                }
                "tool" => {
                    // Tool role messages are converted to user messages with tool_result blocks
                    if let Some(tool_call_id) = &msg.tool_call_id {
                        let content = AnthropicMessageContent::Blocks(vec![
                            AnthropicContentBlock::ToolResult {
                                tool_use_id: tool_call_id.clone(),
                                content: msg.content.as_text(),
                            },
                        ]);
                        anthropic_messages.push(AnthropicMessage {
                            role: "user".to_string(),
                            content,
                        });
                    } else {
                        return Err(AppError::Provider(
                            "Tool message missing tool_call_id".to_string(),
                        ));
                    }
                }
                _ => {
                    return Err(AppError::Provider(format!(
                        "Unsupported message role: {}",
                        msg.role
                    )));
                }
            }
        }

        Ok((system_prompt, anthropic_messages))
    }

    /// Get model information by ID
    fn get_model_info(model_id: &str) -> Option<ModelInfo> {
        match model_id {
            "claude-opus-4-20250514" => Some(ModelInfo {
                id: model_id.to_string(),
                name: "Claude Opus 4".to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                context_window: 200_000,
                supports_streaming: true,
                capabilities: vec![
                    Capability::Chat,
                    Capability::Vision,
                    Capability::FunctionCalling,
                ],
                detailed_capabilities: None,
            }),
            "claude-sonnet-4-20250514" => Some(ModelInfo {
                id: model_id.to_string(),
                name: "Claude Sonnet 4".to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                context_window: 200_000,
                supports_streaming: true,
                capabilities: vec![
                    Capability::Chat,
                    Capability::Vision,
                    Capability::FunctionCalling,
                ],
                detailed_capabilities: None,
            }),
            "claude-3-5-sonnet-20241022" => Some(ModelInfo {
                id: model_id.to_string(),
                name: "Claude 3.5 Sonnet".to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                context_window: 200_000,
                supports_streaming: true,
                capabilities: vec![
                    Capability::Chat,
                    Capability::Vision,
                    Capability::FunctionCalling,
                ],
                detailed_capabilities: None,
            }),
            "claude-3-5-haiku-20241022" => Some(ModelInfo {
                id: model_id.to_string(),
                name: "Claude 3.5 Haiku".to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                context_window: 200_000,
                supports_streaming: true,
                capabilities: vec![Capability::Chat, Capability::Vision],
                detailed_capabilities: None,
            }),
            "claude-3-opus-20240229" => Some(ModelInfo {
                id: model_id.to_string(),
                name: "Claude 3 Opus".to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                context_window: 200_000,
                supports_streaming: true,
                capabilities: vec![
                    Capability::Chat,
                    Capability::Vision,
                    Capability::FunctionCalling,
                ],
                detailed_capabilities: None,
            }),
            "claude-3-sonnet-20240229" => Some(ModelInfo {
                id: model_id.to_string(),
                name: "Claude 3 Sonnet".to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                context_window: 200_000,
                supports_streaming: true,
                capabilities: vec![Capability::Chat, Capability::Vision],
                detailed_capabilities: None,
            }),
            "claude-3-haiku-20240307" => Some(ModelInfo {
                id: model_id.to_string(),
                name: "Claude 3 Haiku".to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                context_window: 200_000,
                supports_streaming: true,
                capabilities: vec![Capability::Chat, Capability::Vision],
                detailed_capabilities: None,
            }),
            _ => None,
        }
    }

    /// Map a model entry from the live `/models` API to `ModelInfo`.
    ///
    /// Known ids keep their curated metadata (see [`Self::get_model_info`]);
    /// any unknown id (a new Claude release the hardcoded table hasn't caught
    /// up to) falls through to catalog-backed defaults — the models.dev
    /// context window / name when present, otherwise the API `display_name`
    /// and a conservative 200k window — rather than being dropped from the
    /// list entirely.
    fn model_info_from_api(id: &str, display_name: Option<&str>) -> ModelInfo {
        Self::get_model_info(id).unwrap_or_else(|| {
            let catalog = lr_catalog::find_model("anthropic", id);
            let mut capabilities = vec![Capability::Chat, Capability::FunctionCalling];
            if catalog.map(|c| c.capabilities.vision).unwrap_or(true) {
                capabilities.push(Capability::Vision);
            }
            ModelInfo {
                name: catalog
                    .map(|c| c.name.to_string())
                    .or_else(|| display_name.map(|s| s.to_string()))
                    .unwrap_or_else(|| id.to_string()),
                context_window: catalog.map(|c| c.context_length).unwrap_or(200_000),
                id: id.to_string(),
                provider: "anthropic".to_string(),
                parameter_count: None,
                supports_streaming: true,
                capabilities,
                detailed_capabilities: None,
            }
        })
    }

    /// Get pricing for a model
    fn get_model_pricing(model_id: &str) -> PricingInfo {
        let (input, output) = match model_id {
            "claude-opus-4-20250514" => (0.015, 0.075),
            "claude-sonnet-4-20250514" => (0.003, 0.015),
            "claude-3-5-sonnet-20241022" => (0.003, 0.015),
            "claude-3-5-haiku-20241022" => (0.001, 0.005),
            "claude-3-opus-20240229" => (0.015, 0.075),
            "claude-3-sonnet-20240229" => (0.003, 0.015),
            "claude-3-haiku-20240307" => (0.00025, 0.00125),
            _ => (0.0, 0.0),
        };
        PricingInfo {
            input_cost_per_1k: input,
            output_cost_per_1k: output,
            reasoning_cost_per_1k: None,
            cache_read_cost_per_1k: (input > 0.0).then_some(input * CACHE_READ_MULTIPLIER),
            cache_write_cost_per_1k: (input > 0.0).then_some(input * CACHE_WRITE_MULTIPLIER),
            currency: "USD".to_string(),
        }
    }
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    fn upstream_api(&self) -> lr_types::LlmApi {
        lr_types::LlmApi::AnthropicMessages
    }

    fn name(&self) -> &str {
        "anthropic"
    }

    async fn health_check(&self) -> ProviderHealth {
        let start = Instant::now();

        // Try to list models as a health check
        let result = self
            .client
            .get(format!("{}/models", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .send()
            .await;

        let latency_ms = start.elapsed().as_millis() as u64;

        match result {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    ProviderHealth {
                        status: HealthStatus::Healthy,
                        latency_ms: Some(latency_ms),
                        last_checked: Utc::now(),
                        error_message: None,
                    }
                } else if status.as_u16() == 429 {
                    ProviderHealth {
                        status: HealthStatus::Degraded,
                        latency_ms: Some(latency_ms),
                        last_checked: Utc::now(),
                        error_message: Some("Rate limited (HTTP 429)".to_string()),
                    }
                } else if status.is_server_error() {
                    ProviderHealth {
                        status: HealthStatus::Degraded,
                        latency_ms: Some(latency_ms),
                        last_checked: Utc::now(),
                        error_message: Some(format!("Server error (HTTP {})", status)),
                    }
                } else {
                    ProviderHealth {
                        status: HealthStatus::Unhealthy,
                        latency_ms: Some(latency_ms),
                        last_checked: Utc::now(),
                        error_message: Some(format!("API returned status: {}", status)),
                    }
                }
            }
            Err(e) => ProviderHealth {
                status: HealthStatus::Unhealthy,
                latency_ms: None,
                last_checked: Utc::now(),
                error_message: Some(format!("Request failed: {}", e)),
            },
        }
    }

    async fn list_models(&self) -> AppResult<Vec<ModelInfo>> {
        let url = format!("{}/models", self.base_url);

        let response = self
            .client
            .get(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to fetch Anthropic models: {}", e)))?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(AppError::Provider(format!(
                "Anthropic models API error {}: {}",
                status, error_text
            )));
        }

        let models_response: AnthropicModelsResponse = response.json().await.map_err(|e| {
            AppError::Provider(format!("Failed to parse Anthropic models response: {}", e))
        })?;

        // Known models get curated metadata; anything else the live
        // `/models` API returns (new Claude releases) falls through to a
        // catalog-backed generic mapping instead of being silently
        // dropped, so fresh models surface without a code change. See
        // AGENTS.md "Updating the Model Catalog".
        let models = models_response
            .data
            .into_iter()
            .map(|m| Self::model_info_from_api(&m.id, m.display_name.as_deref()))
            .collect();

        Ok(models)
    }

    async fn get_pricing(&self, model: &str) -> AppResult<PricingInfo> {
        // Try catalog first (embedded OpenRouter data)
        if let Some(catalog_model) = lr_catalog::find_model("anthropic", model) {
            tracing::debug!("Using catalog pricing for Anthropic model: {}", model);
            return Ok(PricingInfo {
                input_cost_per_1k: catalog_model.pricing.prompt_cost_per_1k(),
                output_cost_per_1k: catalog_model.pricing.completion_cost_per_1k(),
                reasoning_cost_per_1k: catalog_model.pricing.reasoning_cost_per_1k(),
                // Current models have different cache-read multipliers. A
                // missing catalog cache rate is unknown, not a universal 0.1x.
                cache_read_cost_per_1k: catalog_model.pricing.cache_read_cost_per_1k(),
                cache_write_cost_per_1k: catalog_model.pricing.cache_write_cost_per_1k(),
                currency: catalog_model.pricing.currency.to_string(),
            });
        }

        // Fallback to hardcoded pricing
        tracing::debug!("Using fallback pricing for Anthropic model: {}", model);
        Ok(Self::get_model_pricing(model))
    }

    fn supports_native_messages(&self) -> bool {
        true
    }

    fn supports_native_message_count(&self) -> bool {
        true
    }

    async fn native_messages(
        &self,
        request: &crate::messages::MessagesRequest,
        headers: &crate::messages::MessagesHeaders,
        operation: crate::messages::MessagesOperation,
    ) -> AppResult<reqwest::Response> {
        let body = operation.body(request)?;
        // The configured provider supplies authentication. The header type
        // cannot contain the caller's key, workspace or SDK diagnostics.
        let response = headers
            .apply(
                self.native_client
                    .post(format!("{}/{}", self.base_url, operation.path())),
            )
            .header("x-api-key", &self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                AppError::Provider(format!("Native Messages request failed: {error}"))
            })?;
        Ok(response)
    }

    async fn complete(&self, request: CompletionRequest) -> AppResult<CompletionResponse> {
        let anthropic_request = Self::completion_request(request, false)?;

        let response = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("content-type", "application/json")
            .json(&anthropic_request)
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("Request failed: {}", e)))?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(AppError::Provider(format!(
                "API error ({}): {}",
                status, error_text
            )));
        }

        let anthropic_response: AnthropicResponse = response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse response: {}", e)))?;

        // Convert Anthropic response to OpenAI format
        // Parse content blocks - extract text, tool_use and thinking blocks
        let mut text_content = String::new();
        let mut reasoning_content = String::new();
        let mut tool_calls = Vec::new();

        for content_block in &anthropic_response.content {
            match content_block {
                AnthropicResponseContent::Text { text } => {
                    if !text_content.is_empty() {
                        text_content.push('\n');
                    }
                    text_content.push_str(text);
                }
                AnthropicResponseContent::ToolUse { id, name, input } => {
                    tool_calls.push(ToolCall {
                        id: id.clone(),
                        tool_type: "function".to_string(),
                        function: FunctionCall {
                            name: name.clone(),
                            arguments: serde_json::to_string(input).unwrap_or_default(),
                        },
                    });
                }
                AnthropicResponseContent::Thinking { thinking, .. } => {
                    if !reasoning_content.is_empty() {
                        reasoning_content.push('\n');
                    }
                    reasoning_content.push_str(thinking);
                }
                // Encrypted; nothing user-visible to surface.
                AnthropicResponseContent::RedactedThinking { .. } => {}
            }
        }

        let tool_calls_opt = if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        };

        // Determine finish reason - map Anthropic stop_reason to OpenAI format
        let finish_reason = if tool_calls_opt.is_some() {
            Some("tool_calls".to_string())
        } else {
            Some(match anthropic_response.stop_reason.as_deref() {
                Some("end_turn") => "stop".to_string(),
                Some("max_tokens") => "length".to_string(),
                Some("stop_sequence") => "stop".to_string(),
                Some(other) => other.to_string(),
                None => "stop".to_string(),
            })
        };

        Ok(CompletionResponse {
            id: anthropic_response.id,
            object: "chat.completion".to_string(),
            created: Utc::now().timestamp(),
            model: anthropic_response.model,
            provider: self.name().to_string(),
            choices: vec![CompletionChoice {
                index: 0,
                message: ChatMessage {
                    annotations: None,
                    role: "assistant".to_string(),
                    content: super::ChatMessageContent::Text(text_content),
                    tool_calls: tool_calls_opt,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: (!reasoning_content.is_empty()).then_some(reasoning_content),
                },
                finish_reason,
                logprobs: None, // Anthropic does not support logprobs
            }],
            usage: token_usage(
                anthropic_response.usage.input_tokens,
                anthropic_response.usage.output_tokens,
                anthropic_response.usage.cache_creation_input_tokens,
                anthropic_response.usage.cache_read_input_tokens,
            ),
            system_fingerprint: None,
            service_tier: None,
            extensions: None,
            routellm_win_rate: None,
            request_usage_entries: None,
        })
    }

    async fn stream_complete(
        &self,
        request: CompletionRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<CompletionChunk>> + Send>>> {
        let anthropic_request = Self::completion_request(request, true)?;

        let response = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("content-type", "application/json")
            .json(&anthropic_request)
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("Request failed: {}", e)))?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(AppError::Provider(format!(
                "API error ({}): {}",
                status, error_text
            )));
        }

        let model = anthropic_request.model;
        let stream = crate::sse_lines::line_batches(response.bytes_stream());

        // Shared state for streaming
        use std::sync::{Arc, Mutex};
        let msg_id = Arc::new(Mutex::new(String::new()));
        let tool_call_idx = Arc::new(Mutex::new(0u32));
        // Map from Anthropic content block index to OpenAI tool call index
        let block_to_tc: Arc<Mutex<std::collections::HashMap<u32, u32>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let usage_totals = Arc::new(Mutex::new(AnthropicStreamUsage::default()));

        let converted_stream = stream.flat_map(move |result| {
            let model = model.clone();
            let msg_id = msg_id.clone();
            let tool_call_idx = tool_call_idx.clone();
            let block_to_tc = block_to_tc.clone();
            let usage_totals = usage_totals.clone();

            let chunks: Vec<AppResult<CompletionChunk>> = match result {
                Ok(lines) => {
                    let mut chunks = Vec::new();

                    for line in lines {
                        if line.trim().is_empty() {
                            continue;
                        }

                        // Skip SSE event: lines
                        if line.starts_with("event:") {
                            continue;
                        }

                        if let Some(data) = line.strip_prefix("data: ") {
                            if data == "[DONE]" {
                                continue;
                            }

                            match serde_json::from_str::<AnthropicStreamEvent>(data) {
                                Ok(event) => match event.event_type.as_str() {
                                    "message_start" => {
                                        if let Some(msg) = &event.message {
                                            if let Some(id) = &msg.id {
                                                *msg_id.lock().unwrap() = id.clone();
                                            }
                                            if let Some(usage) = &msg.usage {
                                                usage_totals.lock().unwrap().merge(usage);
                                            }
                                        }
                                    }
                                    "content_block_start" => {
                                        if let Some(block) = &event.content_block {
                                            if block.block_type == "tool_use" {
                                                let tc_idx = {
                                                    let mut idx = tool_call_idx.lock().unwrap();
                                                    let current = *idx;
                                                    *idx += 1;
                                                    current
                                                };
                                                if let Some(block_idx) = event.index {
                                                    block_to_tc
                                                        .lock()
                                                        .unwrap()
                                                        .insert(block_idx, tc_idx);
                                                }
                                                chunks.push(Ok(CompletionChunk {
                                                    id: msg_id.lock().unwrap().clone(),
                                                    object: "chat.completion.chunk".to_string(),
                                                    created: Utc::now().timestamp(),
                                                    model: model.clone(),
                                                    choices: vec![ChunkChoice {
                                                        index: 0,
                                                        delta: ChunkDelta {
                                                            annotations: None,
                                                            role: None,
                                                            content: None,
                                                            tool_calls: Some(vec![ToolCallDelta {
                                                                index: tc_idx,
                                                                id: block.id.clone(),
                                                                tool_type: Some(
                                                                    "function".to_string(),
                                                                ),
                                                                function: Some(FunctionCallDelta {
                                                                    name: block.name.clone(),
                                                                    arguments: Some(String::new()),
                                                                }),
                                                            }]),
                                                            reasoning_content: None,
                                                        },
                                                        finish_reason: None,
                                                    }],
                                                    extensions: None,
                                                    usage: None,
                                                    provider: None,
                                                }));
                                            }
                                        }
                                    }
                                    "content_block_delta" => {
                                        if let Some(delta) = &event.delta {
                                            if let Some(text) = &delta.text {
                                                chunks.push(Ok(CompletionChunk {
                                                    id: msg_id.lock().unwrap().clone(),
                                                    object: "chat.completion.chunk".to_string(),
                                                    created: Utc::now().timestamp(),
                                                    model: model.clone(),
                                                    choices: vec![ChunkChoice {
                                                        index: 0,
                                                        delta: ChunkDelta {
                                                            annotations: None,
                                                            role: None,
                                                            content: Some(text.clone()),
                                                            tool_calls: None,
                                                            reasoning_content: None,
                                                        },
                                                        finish_reason: None,
                                                    }],
                                                    extensions: None,
                                                    usage: None,
                                                    provider: None,
                                                }));
                                            } else if let Some(thinking) = &delta.thinking {
                                                chunks.push(Ok(CompletionChunk {
                                                    id: msg_id.lock().unwrap().clone(),
                                                    object: "chat.completion.chunk".to_string(),
                                                    created: Utc::now().timestamp(),
                                                    model: model.clone(),
                                                    choices: vec![ChunkChoice {
                                                        index: 0,
                                                        delta: ChunkDelta {
                                                            annotations: None,
                                                            role: None,
                                                            content: None,
                                                            tool_calls: None,
                                                            reasoning_content: Some(
                                                                thinking.clone(),
                                                            ),
                                                        },
                                                        finish_reason: None,
                                                    }],
                                                    extensions: None,
                                                    usage: None,
                                                    provider: None,
                                                }));
                                            } else if let Some(partial_json) = &delta.partial_json {
                                                let tc_idx = event
                                                    .index
                                                    .and_then(|bi| {
                                                        block_to_tc
                                                            .lock()
                                                            .unwrap()
                                                            .get(&bi)
                                                            .copied()
                                                    })
                                                    .unwrap_or(0);
                                                chunks.push(Ok(CompletionChunk {
                                                    id: msg_id.lock().unwrap().clone(),
                                                    object: "chat.completion.chunk".to_string(),
                                                    created: Utc::now().timestamp(),
                                                    model: model.clone(),
                                                    choices: vec![ChunkChoice {
                                                        index: 0,
                                                        delta: ChunkDelta {
                                                            annotations: None,
                                                            role: None,
                                                            content: None,
                                                            tool_calls: Some(vec![ToolCallDelta {
                                                                index: tc_idx,
                                                                id: None,
                                                                tool_type: None,
                                                                function: Some(FunctionCallDelta {
                                                                    name: None,
                                                                    arguments: Some(
                                                                        partial_json.clone(),
                                                                    ),
                                                                }),
                                                            }]),
                                                            reasoning_content: None,
                                                        },
                                                        finish_reason: None,
                                                    }],
                                                    extensions: None,
                                                    usage: None,
                                                    provider: None,
                                                }));
                                            }
                                        }
                                    }
                                    "message_delta" => {
                                        let usage = event.usage.as_ref().and_then(|u| {
                                            let mut total = usage_totals.lock().unwrap();
                                            total.merge(u);
                                            total.to_token_usage()
                                        });
                                        let stop_reason = event
                                            .delta
                                            .as_ref()
                                            .and_then(|d| d.stop_reason.as_ref());
                                        if stop_reason.is_none() {
                                            if let Some(usage) = usage.clone() {
                                                chunks.push(Ok(CompletionChunk {
                                                    id: msg_id.lock().unwrap().clone(),
                                                    object: "chat.completion.chunk".to_string(),
                                                    created: Utc::now().timestamp(),
                                                    model: model.clone(),
                                                    choices: vec![],
                                                    extensions: None,
                                                    usage: Some(usage),
                                                    provider: None,
                                                }));
                                            }
                                        }
                                        if let Some(delta) = &event.delta {
                                            if let Some(stop_reason) = &delta.stop_reason {
                                                let finish_reason = match stop_reason.as_str() {
                                                    "tool_use" => "tool_calls".to_string(),
                                                    "end_turn" => "stop".to_string(),
                                                    "max_tokens" => "length".to_string(),
                                                    other => other.to_string(),
                                                };
                                                chunks.push(Ok(CompletionChunk {
                                                    id: msg_id.lock().unwrap().clone(),
                                                    object: "chat.completion.chunk".to_string(),
                                                    created: Utc::now().timestamp(),
                                                    model: model.clone(),
                                                    choices: vec![ChunkChoice {
                                                        index: 0,
                                                        delta: ChunkDelta {
                                                            annotations: None,
                                                            role: None,
                                                            content: None,
                                                            tool_calls: None,
                                                            reasoning_content: None,
                                                        },
                                                        finish_reason: Some(finish_reason),
                                                    }],
                                                    extensions: None,
                                                    usage: usage.clone(),
                                                    provider: None,
                                                }));
                                            }
                                        }
                                    }
                                    _ => {}
                                },
                                Err(e) => {
                                    tracing::error!(
                                        "Failed to parse Anthropic stream event: {} - Line: {}",
                                        e,
                                        data
                                    );
                                }
                            }
                        }
                    }

                    chunks
                }
                Err(e) => vec![Err(AppError::Provider(
                    crate::http_client::format_stream_error(&e),
                ))],
            };

            futures::stream::iter(chunks)
        });

        Ok(stream_usage::usage_once_at_end(converted_stream))
    }

    fn supports_feature(&self, feature: &str) -> bool {
        matches!(
            feature,
            "extended_thinking" | "prompt_caching" | "structured_outputs"
        )
    }

    fn get_feature_adapter(
        &self,
        feature: &str,
    ) -> Option<Box<dyn crate::features::FeatureAdapter>> {
        match feature {
            "extended_thinking" => Some(Box::new(
                crate::features::anthropic_thinking::AnthropicThinkingAdapter,
            )),
            "structured_outputs" => Some(Box::new(
                crate::features::structured_outputs::StructuredOutputsAdapter,
            )),
            "prompt_caching" => Some(Box::new(
                crate::features::prompt_caching::PromptCachingAdapter,
            )),
            "json_mode" => Some(Box::new(crate::features::json_mode::JsonModeAdapter)),
            _ => None,
        }
    }

    fn get_feature_support(&self, instance_name: &str) -> super::ProviderFeatureSupport {
        let mut support = super::default_feature_support(self, instance_name);

        for f in &mut support.model_features {
            match f.name.as_str() {
                "Extended Thinking" => {
                    f.support = super::SupportLevel::Partial;
                    f.notes = Some("Only Claude 4.5 Sonnet/Opus support extended thinking with configurable budget (1K\u{2013}100K tokens); other Claude models do not".into());
                }
                "Function Calling" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some("All Claude 4.x and 3.5 models support tool use".into());
                }
                "Vision" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some("All Claude 4.x and 3.5 models can process images".into());
                }
                "Prompt Caching" => {
                    f.notes = Some(
                        "Anthropic cache_control blocks reduce cost for repeated prefixes".into(),
                    );
                }
                "Structured Outputs" => {
                    f.notes = Some("Claude supports JSON schema enforcement via tool use".into());
                }
                "Reasoning Effort" => {
                    f.support = super::SupportLevel::Translated;
                    f.notes = Some("Mapped to Anthropic's extended thinking budget_tokens; requires Claude 4.5 models".into());
                }
                _ => {}
            }
        }

        support
    }
}

// Anthropic API request/response structures

/// Anthropic tool definition
#[derive(Debug, Serialize, Deserialize)]
struct AnthropicTool {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    input_schema: serde_json::Value,
}

/// Anthropic tool choice specification
#[derive(Debug, Serialize)]
struct AnthropicToolChoice {
    #[serde(rename = "type")]
    choice_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Debug, Serialize)]
struct AnthropicRequest {
    model: String,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_sequences: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    /// Tool definitions for function calling
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicTool>>,
    /// Tool choice mode
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<AnthropicToolChoice>,
    /// Extended thinking configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<AnthropicThinkingConfig>,
}

/// Extended thinking configuration for the Anthropic Messages API
#[derive(Debug, Serialize)]
struct AnthropicThinkingConfig {
    #[serde(rename = "type")]
    config_type: String,
    budget_tokens: u32,
}

/// Anthropic message with content blocks
#[derive(Debug, Serialize, Deserialize)]
struct AnthropicMessage {
    role: String,
    content: AnthropicMessageContent,
}

/// Anthropic message content (can be string or array of content blocks)
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum AnthropicMessageContent {
    Text(String),
    Blocks(Vec<AnthropicContentBlock>),
}

/// Anthropic content block
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
enum AnthropicContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: String,
    },
}

#[derive(Debug, Deserialize)]
struct AnthropicResponse {
    id: String,
    model: String,
    content: Vec<AnthropicResponseContent>,
    stop_reason: Option<String>,
    usage: AnthropicUsage,
}

/// Anthropic response content block
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum AnthropicResponseContent {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// Extended thinking block (when thinking is enabled)
    #[serde(rename = "thinking")]
    Thinking { thinking: String },
    /// Thinking block redacted by Anthropic's safety systems; the payload
    /// is encrypted and only meaningful when passed back to the API.
    #[serde(rename = "redacted_thinking")]
    RedactedThinking {},
}

#[derive(Debug, Deserialize)]
struct AnthropicUsage {
    input_tokens: u32,
    output_tokens: u32,
    #[serde(default)]
    cache_creation_input_tokens: Option<u32>,
    #[serde(default)]
    cache_read_input_tokens: Option<u32>,
}

// Anthropic Models API response types
#[derive(Debug, Deserialize)]
struct AnthropicModelsResponse {
    data: Vec<AnthropicModel>,
}

#[derive(Debug, Deserialize)]
struct AnthropicModel {
    id: String,
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicStreamEvent {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    content_block: Option<AnthropicStreamContentBlock>,
    #[serde(default)]
    delta: Option<AnthropicDelta>,
    #[serde(default)]
    message: Option<AnthropicStreamMessage>,
    /// `message_delta` usage: cumulative counts for the message so far.
    #[serde(default)]
    usage: Option<AnthropicStreamUsage>,
}

#[derive(Debug, Deserialize)]
struct AnthropicStreamContentBlock {
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicStreamMessage {
    #[serde(default)]
    id: Option<String>,
    /// `message_start` usage: the input side (output is a placeholder).
    #[serde(default)]
    usage: Option<AnthropicStreamUsage>,
}

/// Token counts from a streaming event. Every field is optional because
/// `message_start` and `message_delta` each carry a subset (older API
/// versions send only `output_tokens` on `message_delta`).
#[derive(Debug, Default, Clone, Copy, Deserialize)]
struct AnthropicStreamUsage {
    #[serde(default)]
    input_tokens: Option<u32>,
    #[serde(default)]
    output_tokens: Option<u32>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u32>,
    #[serde(default)]
    cache_read_input_tokens: Option<u32>,
}

impl AnthropicStreamUsage {
    /// Overlay the fields `newer` reports; counts are cumulative, so a
    /// later value replaces an earlier one.
    fn merge(&mut self, newer: &AnthropicStreamUsage) {
        self.input_tokens = newer.input_tokens.or(self.input_tokens);
        self.output_tokens = newer.output_tokens.or(self.output_tokens);
        self.cache_creation_input_tokens = newer
            .cache_creation_input_tokens
            .or(self.cache_creation_input_tokens);
        self.cache_read_input_tokens = newer
            .cache_read_input_tokens
            .or(self.cache_read_input_tokens);
    }

    fn to_token_usage(self) -> Option<TokenUsage> {
        if self.input_tokens.is_none() && self.output_tokens.is_none() {
            return None;
        }
        Some(token_usage(
            self.input_tokens.unwrap_or(0),
            self.output_tokens.unwrap_or(0),
            self.cache_creation_input_tokens,
            self.cache_read_input_tokens,
        ))
    }
}

/// Anthropic reports `input_tokens` without the cached part; cache reads
/// and writes come separately. `prompt_tokens` here is the whole prompt,
/// with reads and writes broken out as parts of it (`cached_tokens` /
/// `cache_read_tokens`, `cache_creation_tokens`), the same shape as every
/// other provider, so cost charges each part at its own rate.
pub(crate) fn token_usage(
    input_tokens: u32,
    output_tokens: u32,
    cache_creation: Option<u32>,
    cache_read: Option<u32>,
) -> TokenUsage {
    let prompt_tokens = input_tokens
        .saturating_add(cache_creation.unwrap_or(0))
        .saturating_add(cache_read.unwrap_or(0));
    let has_cache = cache_creation.is_some_and(|t| t > 0) || cache_read.is_some_and(|t| t > 0);
    TokenUsage {
        prompt_tokens,
        completion_tokens: output_tokens,
        total_tokens: prompt_tokens.saturating_add(output_tokens),
        prompt_tokens_details: has_cache.then_some(super::PromptTokensDetails {
            anthropic_cache_creation_1h_tokens: None,
            cached_tokens: cache_read,
            cache_creation_tokens: cache_creation,
            cache_read_tokens: cache_read,
        }),
        completion_tokens_details: None,
    }
}

#[derive(Debug, Deserialize)]
struct AnthropicDelta {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
    /// Extended thinking text (`thinking_delta` events)
    #[serde(default)]
    thinking: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatMessageContent, FunctionCall, ToolCall};

    #[test]
    fn test_convert_messages_with_system() {
        let messages = vec![
            ChatMessage {
                annotations: None,
                role: "system".to_string(),
                content: ChatMessageContent::Text("You are a helpful assistant.".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: ChatMessageContent::Text("Hello!".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
        ];

        let (system, anthropic_messages) = AnthropicProvider::convert_messages(&messages).unwrap();

        assert_eq!(system, Some("You are a helpful assistant.".to_string()));
        assert_eq!(anthropic_messages.len(), 1);
        assert_eq!(anthropic_messages[0].role, "user");
        match &anthropic_messages[0].content {
            AnthropicMessageContent::Text(text) => assert_eq!(text, "Hello!"),
            _ => panic!("Expected Text content"),
        }
    }

    #[test]
    fn test_convert_messages_without_system() {
        let messages = vec![
            ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: ChatMessageContent::Text("Hello!".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            ChatMessage {
                annotations: None,
                role: "assistant".to_string(),
                content: ChatMessageContent::Text("Hi there!".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
        ];

        let (system, anthropic_messages) = AnthropicProvider::convert_messages(&messages).unwrap();

        assert_eq!(system, None);
        assert_eq!(anthropic_messages.len(), 2);
    }

    #[test]
    fn test_model_info_lookup() {
        let info = AnthropicProvider::get_model_info("claude-3-5-sonnet-20241022").unwrap();
        assert_eq!(info.name, "Claude 3.5 Sonnet");
        assert_eq!(info.provider, "anthropic");
        assert_eq!(info.context_window, 200_000);
        assert!(info.supports_streaming);
    }

    #[test]
    fn test_pricing_lookup() {
        let pricing = AnthropicProvider::get_model_pricing("claude-3-5-sonnet-20241022");
        assert_eq!(pricing.input_cost_per_1k, 0.003);
        assert_eq!(pricing.output_cost_per_1k, 0.015);
        assert_eq!(pricing.currency, "USD");
    }

    #[test]
    fn test_model_info_unknown() {
        let info = AnthropicProvider::get_model_info("unknown-model");
        assert!(info.is_none());
    }

    #[test]
    fn list_models_surfaces_unknown_models_instead_of_dropping() {
        // Known ids keep their curated display name.
        let known = AnthropicProvider::model_info_from_api("claude-3-5-sonnet-20241022", None);
        assert_eq!(known.name, "Claude 3.5 Sonnet");

        // Regression: a model the hardcoded table doesn't know (a future
        // Claude release the live `/models` API returns) must NOT be dropped —
        // it surfaces with the API display name and sane defaults. Previously
        // `list_models` filtered these out via `filter_map(get_model_info)`.
        let fresh = AnthropicProvider::model_info_from_api(
            "claude-fictional-99",
            Some("Claude Fictional 99"),
        );
        assert_eq!(fresh.id, "claude-fictional-99");
        assert_eq!(fresh.name, "Claude Fictional 99");
        assert_eq!(fresh.provider, "anthropic");
        assert!(fresh.capabilities.contains(&Capability::Chat));
        assert!(fresh.context_window >= 200_000);
    }

    #[test]
    fn test_convert_messages_with_tool_calls() {
        let messages = vec![
            ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: ChatMessageContent::Text("What's the weather?".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            ChatMessage {
                annotations: None,
                role: "assistant".to_string(),
                content: ChatMessageContent::Text("".to_string()),
                tool_calls: Some(vec![ToolCall {
                    id: "toolu_123".to_string(),
                    tool_type: "function".to_string(),
                    function: FunctionCall {
                        name: "get_weather".to_string(),
                        arguments: r#"{"location":"San Francisco","unit":"fahrenheit"}"#
                            .to_string(),
                    },
                }]),
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
        ];

        let (system, anthropic_messages) = AnthropicProvider::convert_messages(&messages).unwrap();

        assert_eq!(system, None);
        assert_eq!(anthropic_messages.len(), 2);

        // Check that the assistant message has ToolUse content block
        match &anthropic_messages[1].content {
            AnthropicMessageContent::Blocks(blocks) => {
                assert_eq!(blocks.len(), 1);
                match &blocks[0] {
                    AnthropicContentBlock::ToolUse { id, name, input } => {
                        assert_eq!(id, "toolu_123");
                        assert_eq!(name, "get_weather");
                        assert_eq!(
                            input,
                            &serde_json::json!({"location": "San Francisco", "unit": "fahrenheit"})
                        );
                    }
                    _ => panic!("Expected ToolUse block"),
                }
            }
            _ => panic!("Expected Blocks content"),
        }
    }

    #[test]
    fn test_convert_messages_with_tool_response() {
        let messages = vec![
            ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: ChatMessageContent::Text("What's the weather?".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            ChatMessage {
                annotations: None,
                role: "assistant".to_string(),
                content: ChatMessageContent::Text("".to_string()),
                tool_calls: Some(vec![ToolCall {
                    id: "toolu_123".to_string(),
                    tool_type: "function".to_string(),
                    function: FunctionCall {
                        name: "get_weather".to_string(),
                        arguments: r#"{"location":"San Francisco"}"#.to_string(),
                    },
                }]),
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            ChatMessage {
                annotations: None,
                role: "tool".to_string(),
                content: ChatMessageContent::Text(
                    r#"{"temperature":72,"conditions":"sunny"}"#.to_string(),
                ),
                tool_calls: None,
                tool_call_id: Some("toolu_123".to_string()),
                name: Some("get_weather".to_string()),
                reasoning_content: None,
            },
        ];

        let (system, anthropic_messages) = AnthropicProvider::convert_messages(&messages).unwrap();

        assert_eq!(system, None);
        assert_eq!(anthropic_messages.len(), 3);

        // Check that the tool message was converted to user role with ToolResult block
        assert_eq!(anthropic_messages[2].role, "user");
        match &anthropic_messages[2].content {
            AnthropicMessageContent::Blocks(blocks) => {
                assert_eq!(blocks.len(), 1);
                match &blocks[0] {
                    AnthropicContentBlock::ToolResult {
                        tool_use_id,
                        content,
                    } => {
                        assert_eq!(tool_use_id, "toolu_123");
                        assert_eq!(content, r#"{"temperature":72,"conditions":"sunny"}"#);
                    }
                    _ => panic!("Expected ToolResult block"),
                }
            }
            _ => panic!("Expected Blocks content"),
        }
    }

    #[test]
    fn test_parse_response_with_tool_use() {
        use serde_json::json;

        // Create a mock Anthropic response with tool use
        let anthropic_response = AnthropicResponse {
            id: "msg_123".to_string(),
            model: "claude-3-5-sonnet-20241022".to_string(),
            content: vec![AnthropicResponseContent::ToolUse {
                id: "toolu_456".to_string(),
                name: "get_weather".to_string(),
                input: json!({"location": "San Francisco", "unit": "celsius"}),
            }],
            stop_reason: Some("tool_use".to_string()),
            usage: AnthropicUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
            },
        };

        // Simulate parsing logic from complete() method
        let mut text_content = String::new();
        let mut tool_calls = Vec::new();

        for content_block in &anthropic_response.content {
            match content_block {
                AnthropicResponseContent::Text { text } => {
                    text_content.push_str(text);
                }
                AnthropicResponseContent::ToolUse { id, name, input } => {
                    tool_calls.push(ToolCall {
                        id: id.clone(),
                        tool_type: "function".to_string(),
                        function: FunctionCall {
                            name: name.clone(),
                            arguments: serde_json::to_string(input).unwrap_or_default(),
                        },
                    });
                }
                _ => {}
            }
        }

        // Verify
        assert_eq!(text_content, "");
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0].id, "toolu_456");
        assert_eq!(tool_calls[0].function.name, "get_weather");
        assert_eq!(
            tool_calls[0].function.arguments,
            r#"{"location":"San Francisco","unit":"celsius"}"#
        );
    }

    #[test]
    fn test_parse_response_with_text_and_tool_use() {
        use serde_json::json;

        // Create a mock Anthropic response with both text and tool use
        let anthropic_response = AnthropicResponse {
            id: "msg_123".to_string(),
            model: "claude-3-5-sonnet-20241022".to_string(),
            content: vec![
                AnthropicResponseContent::Text {
                    text: "Let me check the weather for you.".to_string(),
                },
                AnthropicResponseContent::ToolUse {
                    id: "toolu_789".to_string(),
                    name: "get_weather".to_string(),
                    input: json!({"location": "San Francisco"}),
                },
            ],
            stop_reason: Some("tool_use".to_string()),
            usage: AnthropicUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
            },
        };

        let mut text_content = String::new();
        let mut tool_calls = Vec::new();

        for content_block in &anthropic_response.content {
            match content_block {
                AnthropicResponseContent::Text { text } => {
                    text_content.push_str(text);
                }
                AnthropicResponseContent::ToolUse { id, name, input } => {
                    tool_calls.push(ToolCall {
                        id: id.clone(),
                        tool_type: "function".to_string(),
                        function: FunctionCall {
                            name: name.clone(),
                            arguments: serde_json::to_string(input).unwrap_or_default(),
                        },
                    });
                }
                _ => {}
            }
        }

        // Verify both text and tool calls are extracted
        assert_eq!(text_content, "Let me check the weather for you.");
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0].function.name, "get_weather");
    }

    #[tokio::test]
    #[ignore] // Requires valid ANTHROPIC_API_KEY
    async fn test_list_models() {
        let provider = AnthropicProvider::new("test-key".to_string()).unwrap();
        let models = provider.list_models().await.unwrap();

        assert!(!models.is_empty());
        assert!(models.iter().any(|m| m.id.contains("claude")));
    }

    fn blank_request() -> CompletionRequest {
        CompletionRequest {
            model: "claude-sonnet-4-5".to_string(),
            messages: vec![],
            temperature: None,
            max_tokens: None,
            stream: false,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            extensions: None,
            tools: None,
            tool_choice: None,
            response_format: None,
            logprobs: None,
            top_logprobs: None,
            n: None,
            logit_bias: None,
            parallel_tool_calls: None,
            service_tier: None,
            store: None,
            metadata: None,
            modalities: None,
            audio: None,
            prediction: None,
            reasoning_effort: None,
            pre_computed_routing: None,
            native_messages: None,
            server_tools: None,
            documents: None,
        }
    }

    #[test]
    fn test_thinking_params_disabled_by_default() {
        let request = blank_request();
        let (thinking, max_tokens, temperature) = AnthropicProvider::thinking_params(&request);
        assert!(thinking.is_none());
        assert_eq!(max_tokens, 4096);
        assert_eq!(temperature, None);
    }

    #[test]
    fn test_thinking_params_from_extensions() {
        let mut request = blank_request();
        request.temperature = Some(0.7);
        request.max_tokens = Some(2000);
        let mut ext = std::collections::HashMap::new();
        ext.insert(
            "anthropic_thinking".to_string(),
            serde_json::json!({ "thinking_budget": 10000 }),
        );
        request.extensions = Some(ext);

        let (thinking, max_tokens, temperature) = AnthropicProvider::thinking_params(&request);

        let thinking = thinking.expect("thinking enabled");
        assert_eq!(thinking.config_type, "enabled");
        assert_eq!(thinking.budget_tokens, 10000);
        // max_tokens must exceed the budget
        assert!(max_tokens > 10000);
        // temperature must be dropped when thinking is enabled
        assert_eq!(temperature, None);
    }

    #[test]
    fn test_thinking_params_from_reasoning_effort() {
        for (effort, expected_budget) in [
            ("minimal", 1024),
            ("low", 2048),
            ("medium", 8192),
            ("high", 16384),
        ] {
            let mut request = blank_request();
            request.reasoning_effort = Some(effort.to_string());

            let (thinking, max_tokens, _) = AnthropicProvider::thinking_params(&request);
            let thinking = thinking.unwrap_or_else(|| panic!("{effort} enables thinking"));
            assert_eq!(thinking.budget_tokens, expected_budget);
            assert!(max_tokens > expected_budget);
        }
    }

    #[test]
    fn test_thinking_params_clamps_minimum_budget() {
        let mut request = blank_request();
        let mut ext = std::collections::HashMap::new();
        ext.insert(
            "anthropic_thinking".to_string(),
            serde_json::json!({ "thinking_budget": 10 }),
        );
        request.extensions = Some(ext);

        let (thinking, _, _) = AnthropicProvider::thinking_params(&request);
        assert_eq!(thinking.unwrap().budget_tokens, 1024);
    }

    #[test]
    fn test_parse_thinking_content_blocks() {
        let json = r#"{
            "id": "msg_123",
            "model": "claude-sonnet-4-5",
            "content": [
                { "type": "thinking", "thinking": "Let me reason about this.", "signature": "sig" },
                { "type": "redacted_thinking", "data": "opaque" },
                { "type": "text", "text": "The answer is 4." }
            ],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 10, "output_tokens": 20 }
        }"#;

        let response: AnthropicResponse = serde_json::from_str(json).unwrap();
        assert_eq!(response.content.len(), 3);
        assert!(matches!(
            &response.content[0],
            AnthropicResponseContent::Thinking { thinking, .. } if thinking == "Let me reason about this."
        ));
        assert!(matches!(
            &response.content[1],
            AnthropicResponseContent::RedactedThinking { .. }
        ));
    }

    #[test]
    fn test_parse_thinking_stream_delta() {
        let delta: AnthropicDelta =
            serde_json::from_str(r#"{ "type": "thinking_delta", "thinking": "hmm" }"#).unwrap();
        assert_eq!(delta.thinking.as_deref(), Some("hmm"));
        assert!(delta.text.is_none());
    }

    #[test]
    fn test_thinking_request_serialization() {
        let config = AnthropicThinkingConfig {
            config_type: "enabled".to_string(),
            budget_tokens: 2048,
        };
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "type": "enabled", "budget_tokens": 2048 })
        );
    }

    /// Recorded-style Messages API stream: `message_start` carries the
    /// input side (with cache reads/writes), `message_delta` the output.
    const TEXT_TURN_SSE: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":25,\"cache_creation_input_tokens\":100,\"cache_read_input_tokens\":2000,\"output_tokens\":1}}}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
\n\
event: ping\n\
data: {\"type\": \"ping\"}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":15}}\n\
\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\
\n";

    async fn stream_chunks(body: &str) -> Vec<CompletionChunk> {
        use crate::openai_compatible::stream_usage::test_support::*;

        let server = stream_server("/messages", body.to_string(), "text/event-stream").await;
        let provider = AnthropicProvider::with_base_url("k".to_string(), server.uri()).unwrap();
        let stream = provider
            .stream_complete(stream_request("claude-sonnet-4-5"))
            .await
            .unwrap();
        collect(stream).await
    }

    #[tokio::test]
    async fn translated_messages_send_only_supported_sampling_parameters() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let response = serde_json::json!({
            "id": "msg_01",
            "model": "claude-sonnet-4-5",
            "role": "assistant",
            "content": [{"type": "text", "text": "Hello"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 25, "output_tokens": 15}
        });
        // Values are exactly representable as f32 so JSON equality is exact.
        let cases = [
            (
                "claude-sonnet-4-5-20250929",
                Some(0.0),
                Some(0.5),
                None,
                Some(0.0),
                None,
            ),
            (
                "claude-opus-4-20250514",
                None,
                Some(0.5),
                None,
                None,
                Some(0.5),
            ),
            ("claude-sonnet-4-6", None, Some(0.5), None, None, Some(0.5)),
            ("claude-opus-4-7", Some(0.5), Some(0.5), None, None, None),
            ("claude-sonnet-5", Some(0.5), Some(0.5), None, None, None),
            ("claude-fable-5", Some(1.0), Some(1.0), None, None, None),
            ("claude-mythos-preview", Some(0.5), None, None, None, None),
            (
                "claude-sonnet-4-6",
                Some(0.5),
                Some(0.5),
                Some("low"),
                None,
                None,
            ),
            (
                "claude-sonnet-4-6",
                Some(0.5),
                Some(1.0),
                Some("low"),
                None,
                Some(1.0),
            ),
            ("claude-haiku-4-5", None, None, None, None, None),
        ];

        for stream in [false, true] {
            for (model, temperature, top_p, effort, want_temperature, want_top_p) in cases {
                let server = if stream {
                    sse_server("/messages", TEXT_TURN_SSE.to_string()).await
                } else {
                    stream_server("/messages", response.to_string(), "application/json").await
                };
                let provider =
                    AnthropicProvider::with_base_url("test-key".into(), server.uri()).unwrap();
                let mut request = stream_request(model);
                request.stream = stream;
                request.temperature = temperature;
                request.top_p = top_p;
                request.reasoning_effort = effort.map(str::to_owned);
                if stream {
                    assert!(!collect(provider.stream_complete(request).await.unwrap())
                        .await
                        .is_empty());
                } else {
                    provider.complete(request).await.unwrap();
                }

                let body = received_body(&server).await;
                assert_eq!(body["model"], model);
                assert_eq!(body["stream"], stream);
                assert_eq!(
                    body.get("temperature"),
                    want_temperature.map(serde_json::Value::from).as_ref(),
                    "{model}, stream={stream}, {body}",
                );
                assert_eq!(
                    body.get("top_p"),
                    want_top_p.map(serde_json::Value::from).as_ref(),
                    "{model}, stream={stream}, {body}",
                );
            }
        }
    }

    #[tokio::test]
    async fn stream_combines_message_start_and_message_delta_usage() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let chunks = stream_chunks(TEXT_TURN_SSE).await;
        assert_eq!(chunks.len(), 4, "2 text deltas, finish, usage");
        assert_eq!(content(&chunks), "Hello world");
        assert_eq!(finish_reasons(&chunks), vec!["stop"]);
        assert!(chunks[..3].iter().all(|c| c.id == "msg_01"));
        assert!(chunks[3].choices.is_empty());

        let usage = single_trailing_usage(&chunks);
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens
            ),
            // The whole prompt: 25 uncached + 100 written + 2000 read
            (2125, 15, 2140)
        );
        let details = usage.prompt_tokens_details.unwrap();
        assert_eq!(details.cache_read_tokens, Some(2000));
        assert_eq!(details.cached_tokens, Some(2000));
        assert_eq!(details.cache_creation_tokens, Some(100));
    }

    /// Newer API versions repeat the full usage on `message_delta`; those
    /// values replace `message_start`'s. A tool-call turn still reports.
    #[tokio::test]
    async fn stream_message_delta_usage_overrides_message_start() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let sse = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_02\",\"usage\":{\"input_tokens\":30,\"output_tokens\":1}}}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_weather\",\"input\":{}}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\\\"sf\\\"}\"}}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"input_tokens\":34,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0,\"output_tokens\":42}}\n\
\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\
\n";
        let chunks = stream_chunks(sse).await;
        assert_eq!(chunks.len(), 4, "tool start, args delta, finish, usage");
        let start = chunks[0].choices[0].delta.tool_calls.as_ref().unwrap();
        assert_eq!(start[0].id.as_deref(), Some("toolu_1"));
        let args = chunks[1].choices[0].delta.tool_calls.as_ref().unwrap();
        assert_eq!(
            args[0].function.as_ref().unwrap().arguments.as_deref(),
            Some("{\"city\":\"sf\"}")
        );
        assert_eq!(finish_reasons(&chunks), vec!["tool_calls"]);

        let usage = single_trailing_usage(&chunks);
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens
            ),
            (34, 42, 76)
        );
    }

    #[test]
    fn usage_counts_cached_prompt_parts() {
        let usage = token_usage(25, 15, Some(100), Some(2000));
        assert_eq!(usage.prompt_tokens, 2125);
        assert_eq!(usage.total_tokens, 2140);
        // At claude-sonnet-4 rates: 25 at $3/M, 100 at $3.75/M, 2000 at
        // $0.30/M, 15 at $15/M
        let pricing = AnthropicProvider::get_model_pricing("claude-sonnet-4-20250514");
        let cost = pricing.cost(&usage);
        let expected = 25.0 * 3e-6 + 100.0 * 3.75e-6 + 2000.0 * 0.3e-6 + 15.0 * 15e-6;
        assert!((cost - expected).abs() < 1e-12, "{cost} vs {expected}");

        let plain = token_usage(40, 2, Some(0), Some(0));
        assert_eq!(plain.prompt_tokens, 40);
        assert!(plain.prompt_tokens_details.is_none());
    }

    #[test]
    fn non_streaming_usage_includes_cache_fields() {
        let usage: AnthropicUsage = serde_json::from_str(
            r#"{"input_tokens":10,"output_tokens":3,"cache_creation_input_tokens":20,"cache_read_input_tokens":300}"#,
        )
        .unwrap();
        let usage = token_usage(
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_creation_input_tokens,
            usage.cache_read_input_tokens,
        );
        assert_eq!((usage.prompt_tokens, usage.total_tokens), (330, 333));
    }

    #[tokio::test]
    async fn stream_without_usage_emits_no_usage_chunk() {
        let sse = "event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\
\n";
        let chunks = stream_chunks(sse).await;
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|c| c.usage.is_none()));
    }
}
