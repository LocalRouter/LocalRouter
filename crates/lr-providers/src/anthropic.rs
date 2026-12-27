//! Anthropic (Claude) provider implementation
//!
//! Implements the ModelProvider trait for Anthropic's Claude models.
//! Uses the Messages API format which differs from OpenAI's chat completions.

use async_trait::async_trait;
use chrono::Utc;
use futures::stream::Stream;
use reqwest_middleware::ClientWithMiddleware;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::time::Instant;
use tracing::{debug, info};

use crate::chat_translate::{
    is_system, parse_lines, pieces, system_text, text_only, with_instruction, ImageSource,
    JsonOutput, Piece, StreamParser,
};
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

    /// The thinking budget the `extended_thinking` feature adapter or a client
    /// set in `extensions.anthropic_thinking.thinking_budget`.
    fn requested_budget(request: &CompletionRequest) -> Option<u32> {
        request
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("anthropic_thinking"))
            .and_then(|cfg| cfg.get("thinking_budget"))
            .and_then(|v| v.as_u64())
            .map(|budget| u32::try_from(budget).unwrap_or(u32::MAX))
    }

    /// Thinking for models with a fixed budget: the requested budget, at
    /// Anthropic's minimum of 1024 tokens or more, else one that fits
    /// `reasoning_effort`.
    fn thinking_budget(request: &CompletionRequest) -> Option<u32> {
        if let Some(budget) = Self::requested_budget(request) {
            return Some(budget.max(1024));
        }
        match request.reasoning_effort.as_deref() {
            Some("minimal") => Some(1024),
            Some("low") => Some(2048),
            Some("medium") => Some(8192),
            Some("high") => Some(16384),
            // The largest two leave room for an answer within the 32,000
            // output tokens every one of these models has.
            Some("xhigh") => Some(24_576),
            Some("max") => Some(27_904),
            _ => None,
        }
    }

    /// The `output_config.effort` for models that decide how much to think.
    fn effort(request: &CompletionRequest) -> Option<&'static str> {
        if let Some(budget) = Self::requested_budget(request) {
            return Some(match budget {
                0..=2048 => "low",
                2049..=8192 => "medium",
                8193..=16_384 => "high",
                16_385..=32_768 => "xhigh",
                _ => "max",
            });
        }
        match request.reasoning_effort.as_deref()? {
            "none" | "minimal" | "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            "xhigh" => Some("xhigh"),
            "max" => Some("max"),
            _ => None,
        }
    }

    /// Compute the thinking config, the effort, and the
    /// `max_tokens`/`temperature` adjustments they require.
    ///
    /// With a fixed budget, `max_tokens` must exceed it and `temperature`
    /// must be omitted (Anthropic only accepts 1 with thinking).
    ///
    /// `forced_tool`: the request requires a tool call, which Anthropic
    /// refuses together with an explicit thinking config.
    fn thinking_params(request: &CompletionRequest, forced_tool: bool) -> ThinkingParams {
        let mut params = ThinkingParams {
            thinking: None,
            effort: None,
            max_tokens: request.max_tokens.unwrap_or(4096),
            temperature: request.temperature,
        };
        if Self::decides_thinking(&request.model) {
            params.effort = Self::effort(request);
            let thinks = params.effort.is_some()
                && (Self::requested_budget(request).is_some()
                    || request.reasoning_effort.as_deref() != Some("none"));
            if thinks && !forced_tool {
                params.thinking = Some(AnthropicThinkingConfig {
                    config_type: "adaptive",
                    budget_tokens: None,
                    display: Some("summarized"),
                });
            }
            // Thinking counts towards the limit, and most of these models
            // think without being asked to.
            params.max_tokens = request.max_tokens.unwrap_or(32_000);
            params.temperature = None;
            return params;
        }

        let budget = Self::thinking_budget(request).filter(|_| {
            // These models want the thinking of a turn back with its tool
            // results, and a chat request has no place for it.
            let in_tool_loop = request
                .messages
                .iter()
                .rfind(|message| !is_system(message))
                .is_some_and(|last| last.role == "tool" || last.tool_call_id.is_some());
            Self::has_thinking(&request.model) && !forced_tool && !in_tool_loop
        });
        if let Some(budget) = budget {
            params.thinking = Some(AnthropicThinkingConfig {
                config_type: "enabled",
                budget_tokens: Some(budget),
                display: None,
            });
            if params.max_tokens <= budget {
                params.max_tokens = budget.saturating_add(4096);
            }
            params.temperature = None;
        }
        params
    }

    /// Family and version of a Claude model, e.g. `("opus", (4, 7))`. `None`
    /// for other names, including those of Claude 3.x (`claude-3-5-sonnet`).
    fn family_and_version(model: &str) -> Option<(&str, (u8, u8))> {
        let mut parts = model.strip_prefix("claude-")?.split(['-', '.']);
        let family = parts.next()?;
        if !matches!(family, "fable" | "mythos" | "opus" | "sonnet" | "haiku") {
            return None;
        }
        // A name without a version is that of the newest model.
        let major = parts.next().and_then(|part| part.parse::<u8>().ok());
        let Some(major) = major else {
            return Some((family, (u8::MAX, 0)));
        };
        // A date suffix on a major-only model is not a minor version.
        let minor = parts.next().and_then(|part| part.parse::<u8>().ok());
        Some((family, (major, minor.unwrap_or(0))))
    }

    /// Whether the model decides itself how much to think. Such models take
    /// an effort in place of a thinking budget, and no sampling parameters.
    fn decides_thinking(model: &str) -> bool {
        Self::family_and_version(model).is_some_and(|(family, version)| {
            matches!(family, "fable" | "mythos") || version >= (4, 7)
        })
    }

    /// Whether a model with a fixed budget can think at all.
    fn has_thinking(model: &str) -> bool {
        !model.starts_with("claude-3-") || model.starts_with("claude-3-7")
    }

    /// Whether `tool_choice` may require a tool call.
    fn takes_forced_tool(model: &str) -> bool {
        !Self::family_and_version(model).is_some_and(|(family, version)| match family {
            "fable" | "mythos" => version >= (5, 1),
            "opus" | "sonnet" => version >= (5, 5),
            _ => false,
        })
    }

    /// Whether the model can be held to a JSON Schema.
    fn takes_output_schema(model: &str) -> bool {
        Self::family_and_version(model).is_some_and(|(family, version)| {
            matches!(family, "fable" | "mythos") || version >= (4, 5)
        })
    }

    fn completion_request(request: CompletionRequest, stream: bool) -> AppResult<AnthropicRequest> {
        let (mut system, messages) = Self::convert_messages(&request.messages)?;

        // Convert tools and tool_choice from OpenAI format to Anthropic format.
        // Anthropic has no native "none" mode — strip tools entirely to prevent tool use.
        let (tools, mut tool_choice) = if request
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
                        input_schema: input_schema(&t.function.parameters),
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

        let mut forced_tool = tool_choice
            .as_ref()
            .is_some_and(|choice| choice.choice_type != "auto");
        if forced_tool && !Self::takes_forced_tool(&request.model) {
            // The newest models refuse the setting, so it is said in words.
            let instruction = match tool_choice.and_then(|choice| choice.name) {
                Some(name) => format!("Answer by calling the tool `{name}`."),
                None => "Answer by calling one of the tools.".to_string(),
            };
            system = Some(with_instruction(system, &instruction));
            tool_choice = Some(AnthropicToolChoice {
                choice_type: "auto".to_string(),
                name: None,
            });
            forced_tool = false;
        }

        let mut format = None;
        if let Some(output) = JsonOutput::of(request.response_format.as_ref()) {
            let schema = match output {
                JsonOutput::Schema(schema) if Self::takes_output_schema(&request.model) => {
                    crate::anthropic_schema::output_schema(schema)
                }
                _ => None,
            };
            if schema.as_ref().is_none_or(|schema| schema.relaxed) {
                system = Some(with_instruction(system, &output.instruction()));
            }
            format = schema.map(|schema| AnthropicOutputFormat {
                format_type: "json_schema",
                schema: schema.schema,
            });
        }

        let ThinkingParams {
            thinking,
            effort,
            max_tokens,
            temperature,
        } = Self::thinking_params(&request, forced_tool);
        // Older Claude models accept only one of temperature and top_p.
        // With extended thinking, only top_p in [0.95, 1] is supported.
        let top_p = request.top_p.filter(|p| {
            !Self::decides_thinking(&request.model)
                && temperature.is_none()
                && (thinking.is_none() || (0.95..=1.0).contains(p))
        });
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
            output_config: (effort.is_some() || format.is_some())
                .then_some(AnthropicOutputConfig { effort, format }),
        })
    }

    /// Convert OpenAI format messages to Anthropic format: the system text,
    /// which is a field of its own, and the conversation.
    fn convert_messages(
        messages: &[ChatMessage],
    ) -> AppResult<(Option<String>, Vec<AnthropicMessage>)> {
        let mut anthropic_messages = Vec::new();

        for msg in messages {
            if is_system(msg) {
                continue;
            }
            let (role, content) = match msg.role.as_str() {
                "user" | "tool" => match &msg.tool_call_id {
                    Some(tool_call_id) => (
                        "user",
                        AnthropicMessageContent::Blocks(vec![AnthropicContentBlock::ToolResult {
                            tool_use_id: tool_call_id.clone(),
                            content: AnthropicMessageContent::of(&msg.content)?,
                        }]),
                    ),
                    None if msg.role == "tool" => {
                        return Err(AppError::InvalidParams(
                            "Tool message missing tool_call_id".to_string(),
                        ));
                    }
                    None => ("user", AnthropicMessageContent::of(&msg.content)?),
                },
                "assistant" => {
                    let text = text_only(msg, "Anthropic")?;
                    let tool_calls = msg.tool_calls.as_deref().unwrap_or_default();
                    let content = if tool_calls.is_empty() {
                        AnthropicMessageContent::Text(text)
                    } else {
                        let mut blocks = Vec::new();
                        if !text.is_empty() {
                            blocks.push(AnthropicContentBlock::Text { text });
                        }
                        for tool_call in tool_calls {
                            let input: serde_json::Value =
                                serde_json::from_str(&tool_call.function.arguments)
                                    .ok()
                                    .filter(serde_json::Value::is_object)
                                    .unwrap_or_else(|| serde_json::json!({}));
                            blocks.push(AnthropicContentBlock::ToolUse {
                                id: tool_call.id.clone(),
                                name: tool_call.function.name.clone(),
                                input,
                            });
                        }
                        AnthropicMessageContent::Blocks(blocks)
                    };
                    ("assistant", content)
                }
                role => {
                    return Err(AppError::InvalidParams(format!(
                        "Unsupported message role: {role}"
                    )));
                }
            };
            anthropic_messages.push(AnthropicMessage {
                role: role.to_string(),
                content,
            });
        }

        Ok((system_text(messages, "Anthropic")?, anthropic_messages))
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
            .map_err(|e| {
                crate::http_client::transport_error("Native Messages request failed", e)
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
            .map_err(|e| crate::http_client::transport_error("Anthropic request failed", e))?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("Anthropic", response).await);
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
                AnthropicResponseContent::RedactedThinking { .. }
                | AnthropicResponseContent::Other => {}
            }
        }

        let tool_calls_opt = if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        };

        let finish_reason = Some(
            openai_finish_reason(
                anthropic_response.stop_reason.as_deref(),
                tool_calls_opt.is_some(),
            )?
            .to_string(),
        );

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
            .map_err(|e| crate::http_client::transport_error("Anthropic request failed", e))?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("Anthropic", response).await);
        }

        let parser = AnthropicStreamParser::new(anthropic_request.model);
        let lines = crate::sse_lines::line_batches(response.bytes_stream());
        Ok(stream_usage::usage_once_at_end(parse_lines(lines, parser)))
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
                    f.notes = Some("Claude 3.7 to 4.6 take a thinking budget (1K\u{2013}100K tokens); newer models decide themselves and get the nearest effort level".into());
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
                    f.notes = Some("Claude 4.5 and newer are held to the JSON schema; older models are instructed to follow it".into());
                }
                "Reasoning Effort" => {
                    f.support = super::SupportLevel::Translated;
                    f.notes = Some("Sent as Anthropic's effort to Claude 4.7 and newer, and as a thinking budget to older models that can think".into());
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
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<AnthropicOutputConfig>,
}

/// What [`AnthropicProvider::thinking_params`] derives from a request.
struct ThinkingParams {
    thinking: Option<AnthropicThinkingConfig>,
    effort: Option<&'static str>,
    max_tokens: u32,
    temperature: Option<f32>,
}

/// Extended thinking configuration for the Anthropic Messages API: `enabled`
/// with a budget, or `adaptive`, where the model decides.
#[derive(Debug, Serialize)]
struct AnthropicThinkingConfig {
    #[serde(rename = "type")]
    config_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_tokens: Option<u32>,
    /// Models that decide themselves send empty thinking unless asked for a
    /// summary.
    #[serde(skip_serializing_if = "Option::is_none")]
    display: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct AnthropicOutputConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<AnthropicOutputFormat>,
}

#[derive(Debug, Serialize)]
struct AnthropicOutputFormat {
    #[serde(rename = "type")]
    format_type: &'static str,
    schema: serde_json::Value,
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

impl AnthropicMessageContent {
    /// Text and images in order; text alone stays a string.
    fn of(content: &super::ChatMessageContent) -> AppResult<Self> {
        if !content.has_images() {
            return Ok(Self::Text(content.as_text()));
        }
        Ok(Self::Blocks(
            pieces(content)?
                .into_iter()
                .map(|piece| match piece {
                    Piece::Text(text) => AnthropicContentBlock::Text { text: text.into() },
                    Piece::Image(image) => AnthropicContentBlock::Image {
                        source: match image {
                            ImageSource::Inline { media_type, data } => {
                                AnthropicImageSource::Base64 {
                                    media_type,
                                    data: data.into(),
                                }
                            }
                            ImageSource::Remote(url) => {
                                AnthropicImageSource::Url { url: url.into() }
                            }
                        },
                    },
                })
                .collect(),
        ))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AnthropicImageSource {
    Base64 { media_type: String, data: String },
    Url { url: String },
}

/// Anthropic content block
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
enum AnthropicContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image { source: AnthropicImageSource },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: AnthropicMessageContent,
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
    #[serde(other)]
    Other,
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
    /// Set on `error` events, which end the stream.
    #[serde(default)]
    error: Option<AnthropicStreamError>,
}

#[derive(Debug, Default, Deserialize)]
struct AnthropicStreamError {
    #[serde(rename = "type", default)]
    error_type: String,
    #[serde(default)]
    message: String,
}

impl AnthropicStreamError {
    /// The error Anthropic answers with the matching status when it happens
    /// before the stream starts.
    fn into_app_error(self) -> AppError {
        let message = format!(
            "Anthropic stream error ({}): {}",
            self.error_type, self.message
        );
        let unavailable = |status, message| AppError::ProviderUnavailable {
            status,
            message,
            retry_after_secs: None,
        };
        match self.error_type.as_str() {
            "overloaded_error" => unavailable(529, message),
            "api_error" => unavailable(500, message),
            "timeout_error" => unavailable(504, message),
            "rate_limit_error" => AppError::RateLimitExceeded,
            _ => AppError::ProviderStatus {
                status: 400,
                message,
            },
        }
    }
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

/// A tool's parameters as Anthropic takes them: always the schema of an
/// object, also for a tool without parameters.
fn input_schema(parameters: &serde_json::Value) -> serde_json::Value {
    let mut schema = match parameters {
        serde_json::Value::Object(schema) => schema.clone(),
        _ => serde_json::Map::new(),
    };
    schema
        .entry("type")
        .or_insert_with(|| serde_json::json!("object"));
    serde_json::Value::Object(schema)
}

/// Map a `stop_reason` to OpenAI's `finish_reason`. An answer that did not
/// come to match its schema is an error: Anthropic says to discard it. It is
/// one of the schema with this model, not an outage, so another model is
/// asked and the provider stays in use.
fn openai_finish_reason(stop_reason: Option<&str>, called_tools: bool) -> AppResult<&'static str> {
    let reason = match stop_reason {
        Some("max_tokens" | "model_context_window_exceeded") => "length",
        Some("refusal") => "content_filter",
        Some("schema_enforcement_failed") => {
            return Err(AppError::UnsupportedInput(
                "Anthropic could not produce an answer that matches the JSON schema".to_string(),
            ));
        }
        _ => "stop",
    };
    Ok(crate::chat_translate::finish_reason(reason, called_tools))
}

/// Converts the events of one Messages API stream to OpenAI chunks.
struct AnthropicStreamParser {
    model: String,
    message_id: String,
    /// OpenAI tool call index by Anthropic content block index.
    tool_calls: std::collections::HashMap<u32, u32>,
    usage: AnthropicStreamUsage,
    /// The message has its stop reason, so nothing is missing.
    complete: bool,
}

impl AnthropicStreamParser {
    fn new(model: String) -> Self {
        Self {
            model,
            message_id: String::new(),
            tool_calls: std::collections::HashMap::new(),
            usage: AnthropicStreamUsage::default(),
            complete: false,
        }
    }

    fn chunk(&self, delta: ChunkDelta, finish_reason: Option<&str>) -> CompletionChunk {
        CompletionChunk {
            id: self.message_id.clone(),
            object: "chat.completion.chunk".to_string(),
            created: Utc::now().timestamp(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta,
                finish_reason: finish_reason.map(str::to_string),
            }],
            extensions: None,
            usage: None,
            provider: None,
        }
    }

    fn event(&mut self, event: AnthropicStreamEvent) -> AppResult<Option<CompletionChunk>> {
        let mut delta = ChunkDelta {
            annotations: None,
            role: None,
            content: None,
            tool_calls: None,
            reasoning_content: None,
        };
        match event.event_type.as_str() {
            "message_start" => {
                if let Some(message) = event.message {
                    self.message_id = message.id.unwrap_or_default();
                    if let Some(usage) = &message.usage {
                        self.usage.merge(usage);
                    }
                }
                Ok(None)
            }
            "content_block_start" => {
                let Some(block) = event
                    .content_block
                    .filter(|block| block.block_type == "tool_use")
                else {
                    return Ok(None);
                };
                let index = self.tool_calls.len() as u32;
                self.tool_calls.insert(event.index.unwrap_or(index), index);
                delta.tool_calls = Some(vec![ToolCallDelta {
                    index,
                    id: block.id,
                    tool_type: Some("function".to_string()),
                    function: Some(FunctionCallDelta {
                        name: block.name,
                        arguments: Some(String::new()),
                    }),
                }]);
                Ok(Some(self.chunk(delta, None)))
            }
            "content_block_delta" => {
                let Some(update) = event.delta else {
                    return Ok(None);
                };
                if let Some(text) = update.text {
                    delta.content = Some(text);
                } else if let Some(thinking) = update.thinking {
                    delta.reasoning_content = Some(thinking);
                } else if let Some(arguments) = update.partial_json {
                    // Blocks that are not tool calls of the client, such as
                    // Anthropic's own server tools, stream input too.
                    let Some(&index) = event.index.and_then(|i| self.tool_calls.get(&i)) else {
                        return Ok(None);
                    };
                    delta.tool_calls = Some(vec![ToolCallDelta {
                        index,
                        id: None,
                        tool_type: None,
                        function: Some(FunctionCallDelta {
                            name: None,
                            arguments: Some(arguments),
                        }),
                    }]);
                } else {
                    return Ok(None);
                }
                Ok(Some(self.chunk(delta, None)))
            }
            "message_delta" => {
                let usage = event.usage.as_ref().and_then(|usage| {
                    self.usage.merge(usage);
                    self.usage.to_token_usage()
                });
                let Some(stop_reason) = event.delta.and_then(|delta| delta.stop_reason) else {
                    return Ok(usage.map(|usage| CompletionChunk {
                        choices: Vec::new(),
                        usage: Some(usage),
                        ..self.chunk(delta, None)
                    }));
                };
                self.complete = true;
                let finish = openai_finish_reason(Some(&stop_reason), !self.tool_calls.is_empty())?;
                Ok(Some(CompletionChunk {
                    usage,
                    ..self.chunk(delta, Some(finish))
                }))
            }
            "message_stop" => {
                self.complete = true;
                Ok(None)
            }
            "error" => Err(event.error.unwrap_or_default().into_app_error()),
            _ => Ok(None),
        }
    }
}

impl StreamParser for AnthropicStreamParser {
    fn line(&mut self, line: &str) -> Vec<AppResult<CompletionChunk>> {
        // `event:` lines repeat the type in the data.
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return Vec::new();
        };
        if data == "[DONE]" {
            return Vec::new();
        }
        match serde_json::from_str(data) {
            Ok(event) => self.event(event).transpose().into_iter().collect(),
            Err(e) => {
                tracing::error!("Failed to parse Anthropic stream event: {e} - Line: {data}");
                Vec::new()
            }
        }
    }

    fn end(&mut self) -> Option<AppError> {
        (!self.complete).then(|| AppError::ProviderUnavailable {
            status: 502,
            message: "Anthropic's stream ended before the message was complete".to_string(),
            retry_after_secs: None,
        })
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
                        assert!(matches!(content, AnthropicMessageContent::Text(text)
                            if text == r#"{"temperature":72,"conditions":"sunny"}"#));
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

    /// The wire body for `request`.
    fn body(request: CompletionRequest) -> serde_json::Value {
        serde_json::to_value(AnthropicProvider::completion_request(request, false).unwrap())
            .unwrap()
    }

    fn request_for(model: &str) -> CompletionRequest {
        CompletionRequest {
            model: model.to_string(),
            messages: vec![message("user", "hi".into())],
            ..blank_request()
        }
    }

    fn message(role: &str, content: serde_json::Value) -> ChatMessage {
        serde_json::from_value(serde_json::json!({"role": role, "content": content})).unwrap()
    }

    fn with_budget(mut request: CompletionRequest, budget: u64) -> CompletionRequest {
        request.extensions = Some(std::collections::HashMap::from([(
            "anthropic_thinking".to_string(),
            serde_json::json!({ "thinking_budget": budget }),
        )]));
        request
    }

    fn with_tool(mut request: CompletionRequest, choice: serde_json::Value) -> CompletionRequest {
        request.tools = Some(vec![serde_json::from_value(serde_json::json!({
            "type": "function",
            "function": {"name": "lookup", "parameters": {}},
        }))
        .unwrap()]);
        request.tool_choice = Some(serde_json::from_value(choice).unwrap());
        request
    }

    #[test]
    fn thinking_is_off_without_a_setting() {
        let body = body(request_for("claude-sonnet-4-5"));
        assert!(body.get("thinking").is_none());
        assert!(body.get("output_config").is_none());
        assert_eq!(body["max_tokens"], 4096);
    }

    #[test]
    fn older_models_get_a_thinking_budget() {
        for (effort, budget) in [
            ("none", None),
            ("minimal", Some(1024)),
            ("low", Some(2048)),
            ("medium", Some(8192)),
            ("high", Some(16_384)),
            ("xhigh", Some(24_576)),
            ("max", Some(27_904)),
            ("unknown", None),
        ] {
            for model in [
                "claude-opus-4-5",
                "claude-sonnet-4-20250514",
                "claude-sonnet-4-6",
            ] {
                let mut request = request_for(model);
                request.reasoning_effort = Some(effort.to_string());
                request.temperature = Some(0.5);
                let body = body(request);
                assert!(body.get("output_config").is_none(), "{model} {effort}");
                let Some(budget) = budget else {
                    assert!(body.get("thinking").is_none(), "{model} {effort}");
                    assert_eq!(body["temperature"], 0.5);
                    continue;
                };
                assert_eq!(
                    body["thinking"],
                    serde_json::json!({"type": "enabled", "budget_tokens": budget}),
                );
                // The limit must exceed the budget, and temperature is not
                // allowed with thinking.
                assert!(body["max_tokens"].as_u64().unwrap() > budget);
                assert!(body.get("temperature").is_none());
            }
        }
    }

    #[test]
    fn models_that_decide_their_thinking_get_an_effort() {
        for (effort, sent, thinks) in [
            ("none", Some("low"), false),
            ("minimal", Some("low"), true),
            ("low", Some("low"), true),
            ("medium", Some("medium"), true),
            ("high", Some("high"), true),
            ("xhigh", Some("xhigh"), true),
            ("max", Some("max"), true),
            ("unknown", None, false),
        ] {
            for model in ["claude-opus-4-7", "claude-sonnet-5", "claude-haiku-5-5"] {
                let mut request = request_for(model);
                request.reasoning_effort = Some(effort.to_string());
                let body = body(request);
                assert_eq!(
                    body.pointer("/output_config/effort")
                        .and_then(|v| v.as_str()),
                    sent,
                    "{model} {effort}"
                );
                assert_eq!(
                    body.get("thinking"),
                    thinks
                        .then(|| serde_json::json!({"type": "adaptive", "display": "summarized"}))
                        .as_ref(),
                    "{model} {effort}"
                );
                assert_eq!(body["max_tokens"], 32_000);
            }
        }
    }

    #[test]
    fn a_thinking_budget_from_the_extension() {
        for (budget, older, effort) in [
            (10, 1024, "low"),
            (4000, 4000, "medium"),
            (10_000, 10_000, "high"),
            (30_000, 30_000, "xhigh"),
            (100_000, 100_000, "max"),
        ] {
            let mut request = with_budget(request_for("claude-opus-4-5"), budget);
            request.max_tokens = Some(2000);
            // The extension is the more exact of the two settings.
            request.reasoning_effort = Some("none".to_string());
            let older_body = body(request.clone());
            assert_eq!(older_body["thinking"]["budget_tokens"], older);
            assert!(older_body["max_tokens"].as_u64().unwrap() > older);

            request.model = "claude-opus-4-7".to_string();
            let body = body(request);
            assert_eq!(body["thinking"]["type"], "adaptive");
            assert_eq!(body["output_config"]["effort"], effort);
            assert_eq!(body["max_tokens"], 2000, "the client's own limit is kept");
        }
    }

    #[test]
    fn no_budget_where_anthropic_refuses_one() {
        let mut request = request_for("claude-3-5-haiku-20241022");
        request.reasoning_effort = Some("high".to_string());
        assert!(body(request.clone()).get("thinking").is_none());

        // The results of a tool call have to come with the thinking that led
        // to it, which chat messages do not carry.
        request.model = "claude-sonnet-4-5".to_string();
        assert!(body(request.clone()).get("thinking").is_some());
        let mut result = message("tool", "42".into());
        result.tool_call_id = Some("toolu_1".to_string());
        request.messages.push(result);
        assert!(body(request).get("thinking").is_none());
    }

    #[test]
    fn a_required_tool_call_is_asked_for_in_the_form_the_model_takes() {
        let named = serde_json::json!({"type": "function", "function": {"name": "lookup"}});
        for model in ["claude-opus-4-5", "claude-opus-5", "claude-haiku-5-5"] {
            let mut request = with_tool(request_for(model), named.clone());
            request.reasoning_effort = Some("high".to_string());
            let body = body(request);
            assert_eq!(
                body["tool_choice"],
                serde_json::json!({"type": "tool", "name": "lookup"}),
                "{model}"
            );
            assert!(body.get("thinking").is_none(), "refused with a forced call");
            assert!(body.get("system").is_none());
            assert_eq!(
                body["tools"][0]["input_schema"],
                serde_json::json!({"type": "object"})
            );
        }
        for model in ["claude-fable-5-1", "claude-opus-5-5", "claude-sonnet-5-6"] {
            let named = body(with_tool(request_for(model), named.clone()));
            assert_eq!(named["tool_choice"], serde_json::json!({"type": "auto"}));
            assert!(named["system"].as_str().unwrap().contains("`lookup`"));
            let any = body(with_tool(request_for(model), "required".into()));
            assert_eq!(any["tool_choice"], serde_json::json!({"type": "auto"}));
            assert!(any["system"]
                .as_str()
                .unwrap()
                .contains("calling one of the tools"));
        }
    }

    #[test]
    fn system_and_developer_messages_are_joined_in_order() {
        let messages = [
            message("system", "A".into()),
            message("user", "question".into()),
            message("system", "B".into()),
            message("developer", "C".into()),
            message("user", "more".into()),
        ];
        let (system, conversation) = AnthropicProvider::convert_messages(&messages).unwrap();
        assert_eq!(system.as_deref(), Some("A\n\nB\n\nC"));
        assert_eq!(
            serde_json::to_value(conversation).unwrap(),
            serde_json::json!([
                {"role": "user", "content": "question"},
                {"role": "user", "content": "more"},
            ])
        );
    }

    #[test]
    fn images_are_sent_in_place() {
        let picture = serde_json::json!([
            {"type": "text", "text": "Compare"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
            {"type": "image_url", "image_url": {"url": "https://example.com/b.jpg"}},
            {"type": "text", "text": "please"},
        ]);
        let blocks = serde_json::json!([
            {"type": "text", "text": "Compare"},
            {"type": "image", "source": {
                "type": "base64", "media_type": "image/png", "data": "AAAA"}},
            {"type": "image", "source": {"type": "url", "url": "https://example.com/b.jpg"}},
            {"type": "text", "text": "please"},
        ]);
        let mut result = message("tool", picture.clone());
        result.tool_call_id = Some("toolu_1".to_string());
        let mut request = request_for("claude-sonnet-4-5");
        request.messages = vec![message("user", picture.clone()), result];
        let body = body(request);
        assert_eq!(body["messages"][0]["content"], blocks);
        assert_eq!(body["messages"][1]["content"][0]["content"], blocks);

        for role in ["system", "assistant"] {
            let error =
                AnthropicProvider::convert_messages(&[message(role, picture.clone())]).unwrap_err();
            assert!(matches!(error, AppError::UnsupportedInput(_)), "{error:?}");
        }
    }

    fn json_format(format: serde_json::Value) -> Option<crate::ResponseFormat> {
        let format_type = format["type"].as_str().unwrap().to_string();
        Some(match format.get("schema") {
            Some(schema) => crate::ResponseFormat::JsonSchema {
                format_type,
                schema: schema.clone(),
            },
            None => crate::ResponseFormat::JsonObject { format_type },
        })
    }

    #[test]
    fn json_output_is_enforced_or_asked_for() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"n": {"type": "integer"}},
            "required": ["n"],
        });
        let format = serde_json::json!({"type": "json_schema", "schema": schema});

        let mut request = request_for("claude-opus-5-6");
        request.response_format = json_format(format.clone());
        request.reasoning_effort = Some("high".to_string());
        let held = body(request.clone());
        let mut closed = schema.clone();
        closed["additionalProperties"] = false.into();
        assert_eq!(
            held["output_config"],
            serde_json::json!({
                "effort": "high",
                "format": {"type": "json_schema", "schema": closed},
            })
        );
        assert!(held.get("system").is_none());

        // The schema is in the words where it is not, or not fully, enforced.
        request.model = "claude-sonnet-4-20250514".to_string();
        let asked = body(request.clone());
        assert!(asked.get("output_config").is_none());
        assert!(asked["system"]
            .as_str()
            .unwrap()
            .contains(&schema.to_string()));

        let mut limited = schema.clone();
        limited["properties"]["n"]["minimum"] = 1.into();
        request.model = "claude-opus-4-7".to_string();
        request.response_format =
            json_format(serde_json::json!({"type": "json_schema", "schema": limited}));
        let both = body(request.clone());
        assert_eq!(both["output_config"]["format"]["schema"], closed);
        assert!(both["system"].as_str().unwrap().contains("\"minimum\":1"));

        request
            .messages
            .insert(0, message("system", "Be brief.".into()));
        request.response_format = json_format(serde_json::json!({"type": "json_object"}));
        let object = body(request.clone());
        assert!(object["output_config"].get("format").is_none());
        let system = object["system"].as_str().unwrap();
        assert!(system.starts_with("Be brief.\n\n") && system.contains("JSON object"));

        request.response_format = json_format(serde_json::json!({"type": "text"}));
        assert_eq!(body(request)["system"], "Be brief.");
    }

    #[test]
    fn stop_reasons_become_finish_reasons() {
        for (stop, tools, finish) in [
            (Some("end_turn"), false, "stop"),
            (Some("stop_sequence"), false, "stop"),
            (Some("pause_turn"), false, "stop"),
            (None, false, "stop"),
            (Some("tool_use"), true, "tool_calls"),
            (Some("max_tokens"), true, "length"),
            (Some("model_context_window_exceeded"), false, "length"),
            (Some("refusal"), false, "content_filter"),
        ] {
            assert_eq!(
                openai_finish_reason(stop, tools).unwrap(),
                finish,
                "{stop:?}"
            );
        }
        assert!(matches!(
            openai_finish_reason(Some("schema_enforcement_failed"), true),
            Err(AppError::UnsupportedInput(_))
        ));
    }

    const CUT_OFF_SSE: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\
\n";

    /// Streams `events` and expects "Hel" followed by a single error.
    async fn error_after_text(events: String) -> AppError {
        use crate::openai_compatible::stream_usage::test_support::*;
        use futures::StreamExt;

        let server = sse_server("/messages", events).await;
        let provider = AnthropicProvider::with_base_url("k".to_string(), server.uri()).unwrap();
        let mut items: Vec<_> = provider
            .stream_complete(stream_request("claude-sonnet-4-5"))
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(items.len(), 2, "{items:?}");
        let error = items.pop().unwrap().unwrap_err();
        assert_eq!(content(&[items.pop().unwrap().unwrap()]), "Hel");
        error
    }

    #[tokio::test]
    async fn an_error_event_ends_the_stream_with_that_error() {
        let with = |kind: &str| {
            format!(
                "{CUT_OFF_SSE}event: error\ndata: {}\n\n",
                serde_json::json!({"type": "error", "error": {"type": kind, "message": "busy"}})
            )
        };
        for (kind, status) in [
            ("overloaded_error", 529),
            ("api_error", 500),
            ("timeout_error", 504),
        ] {
            let error = error_after_text(with(kind)).await;
            assert!(
                matches!(&error, AppError::ProviderUnavailable { status: s, message, .. }
                    if *s == status && message.contains("busy")),
                "{error:?}"
            );
        }
        assert!(matches!(
            error_after_text(with("rate_limit_error")).await,
            AppError::RateLimitExceeded
        ));
        assert!(matches!(
            error_after_text(with("invalid_request_error")).await,
            AppError::ProviderStatus { status: 400, .. }
        ));
    }

    #[tokio::test]
    async fn a_stream_that_stops_early_ends_with_an_error() {
        let error = error_after_text(CUT_OFF_SSE.to_string()).await;
        assert!(
            matches!(&error, AppError::ProviderUnavailable { message, .. }
                if message.contains("before the message was complete")),
            "{error:?}"
        );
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
