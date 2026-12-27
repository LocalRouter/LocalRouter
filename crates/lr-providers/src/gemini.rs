//! Google Gemini provider implementation
//!
//! Provides integration with Google Gemini models via the Gemini API.

use async_trait::async_trait;
use chrono::Utc;
use futures::Stream;
use reqwest_middleware::ClientWithMiddleware;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;
use tracing::{debug, error, warn};

use super::{
    Capability, ChatMessage, ChunkChoice, ChunkDelta, CompletionChoice, CompletionChunk,
    CompletionRequest, CompletionResponse, FunctionCall, HealthStatus, ModelInfo, ModelProvider,
    PricingInfo, ProviderHealth, TokenUsage, ToolCall,
};
use crate::chat_translate::{
    is_system, offers_tools, parse_lines, pieces, system_text, with_instruction, JsonOutput, Piece,
    StreamParser,
};
use crate::openai_compatible::stream_usage;
use lr_types::{AppError, AppResult};

/// Header carrying the Gemini API key.
///
/// The key is deliberately sent as a header rather than a `?key=` query
/// parameter: reqwest attaches the full request URL to transport errors
/// (timeouts, connection failures), and those messages are surfaced to API
/// clients as 502 bodies, logs and monitor events. Keeping the key out of the
/// URL means no error path can disclose it.
const API_KEY_HEADER: &str = "x-goog-api-key";

/// Format a transport error without its URL (defense in depth: URLs never
/// carry the key any more, but reqwest's `Display` would otherwise echo the
/// full request URL, query string included).
fn transport_error_message(e: reqwest_middleware::Error) -> String {
    match e {
        reqwest_middleware::Error::Reqwest(e) => e.without_url().to_string(),
        reqwest_middleware::Error::Middleware(e) => e.to_string(),
    }
}

/// Google Gemini provider
pub struct GeminiProvider {
    client: ClientWithMiddleware,
    api_key: String,
    base_url: String,
    calls: Arc<Mutex<RememberedCalls>>,
}

/// What Gemini sent along with its latest function calls. It wants that back
/// with the results, and a chat client returns only the call id.
#[derive(Default)]
struct RememberedCalls {
    by_id: HashMap<String, RememberedCall>,
    oldest_first: VecDeque<String>,
}

#[derive(Clone, Default)]
struct RememberedCall {
    /// Gemini's own id for the call, if it gave one.
    gemini_id: Option<String>,
    thought_signature: Option<String>,
}

impl RememberedCalls {
    const LIMIT: usize = 2000;

    fn add(&mut self, id: String, call: RememberedCall) {
        if self.oldest_first.len() == Self::LIMIT {
            if let Some(oldest) = self.oldest_first.pop_front() {
                self.by_id.remove(&oldest);
            }
        }
        self.oldest_first.push_back(id.clone());
        self.by_id.insert(id, call);
    }

    fn get(&self, id: &str) -> RememberedCall {
        self.by_id.get(id).cloned().unwrap_or_default()
    }
}

/// Stands in for a signature LocalRouter does not have, such as after a
/// restart or when another model made the call
/// (ai.google.dev/gemini-api/docs/thought-signatures).
const NO_SIGNATURE: &str = "skip_thought_signature_validator";

/// Whether the model is Gemini 3 or newer. Those refuse a function call
/// without its thought signature, take JSON output together with tools, and
/// take images in function results. A name without a version, such as
/// `gemini-flash-latest`, is that of the newest model.
fn is_gemini_3_or_newer(model: &str) -> bool {
    gemini_version(model).is_some_and(|rest| {
        let major: String = rest.chars().take_while(char::is_ascii_digit).collect();
        major.parse::<u32>().map_or(true, |major| major >= 3)
    })
}

/// What follows `gemini-` in the name of a Gemini model. `None` for the other
/// models of the API, such as Gemma.
fn gemini_version(model: &str) -> Option<&str> {
    model
        .strip_prefix("models/")
        .unwrap_or(model)
        .strip_prefix("gemini-")
}

/// Most requests `batchEmbedContents` accepts in one call.
const GEMINI_EMBED_BATCH_LIMIT: usize = 100;

fn embedding_values(embedding: &serde_json::Value) -> AppResult<Vec<f32>> {
    Ok(embedding["values"]
        .as_array()
        .ok_or_else(|| AppError::Provider("No embedding values in response".to_string()))?
        .iter()
        .map(|v| v.as_f64().unwrap_or(0.0) as f32)
        .collect())
}

impl GeminiProvider {
    /// POST an embeddings call and return its JSON body.
    async fn post_embedding_call(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> AppResult<serde_json::Value> {
        let response = self
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .header(API_KEY_HEADER, &self.api_key)
            .json(body)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Gemini request failed", e))?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("Gemini", response).await);
        }

        response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse response: {}", e)))
    }

    /// One text through `embedContent`.
    async fn embed_one(&self, model_name: &str, text: &str) -> AppResult<Vec<f32>> {
        let url = format!("{}/models/{}:embedContent", self.base_url, model_name);
        let body = serde_json::json!({ "content": { "parts": [{ "text": text }] } });
        let response = self.post_embedding_call(&url, &body).await?;
        embedding_values(&response["embedding"])
    }

    /// Up to [`GEMINI_EMBED_BATCH_LIMIT`] texts through
    /// `batchEmbedContents`, in input order.
    async fn batch_embed(&self, model_name: &str, texts: &[String]) -> AppResult<Vec<Vec<f32>>> {
        let url = format!("{}/models/{}:batchEmbedContents", self.base_url, model_name);
        let requests: Vec<_> = texts
            .iter()
            .map(|text| {
                serde_json::json!({
                    "model": format!("models/{model_name}"),
                    "content": { "parts": [{ "text": text }] },
                })
            })
            .collect();
        let response = self
            .post_embedding_call(&url, &serde_json::json!({ "requests": requests }))
            .await?;
        let embeddings = response["embeddings"]
            .as_array()
            .ok_or_else(|| AppError::Provider("No embeddings in response".to_string()))?;
        if embeddings.len() != texts.len() {
            return Err(AppError::Provider(format!(
                "Gemini returned {} embeddings for {} inputs",
                embeddings.len(),
                texts.len()
            )));
        }
        embeddings.iter().map(embedding_values).collect()
    }

    /// Creates a new Gemini provider with the given API key
    pub fn new(api_key: String) -> Self {
        Self {
            client: crate::http_client::default_client(),
            api_key,
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            calls: Arc::default(),
        }
    }

    /// Creates a new Gemini provider with custom base URL
    pub fn with_base_url(api_key: String, base_url: String) -> Self {
        Self {
            client: crate::http_client::default_client(),
            api_key,
            base_url,
            calls: Arc::default(),
        }
    }

    /// Create a new Gemini provider from stored API key
    ///
    /// # Arguments
    /// * `provider_name` - The provider name used to store the key (defaults to "gemini")
    ///
    /// # Returns
    /// * `Ok(Self)` if key exists and provider created successfully
    /// * `Err(AppError)` if key doesn't exist or keyring access fails
    pub fn from_stored_key(provider_name: Option<&str>) -> AppResult<Self> {
        let name = provider_name.unwrap_or("gemini");
        let api_key = super::key_storage::get_provider_key(name)?.ok_or_else(|| {
            AppError::Provider(format!("No API key found for provider '{}'", name))
        })?;
        Ok(Self::new(api_key))
    }

    fn remembered(&self, call_id: &str) -> RememberedCall {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(call_id)
    }

    /// Convert OpenAI messages to Gemini's contents, without the system
    /// messages, which have a field of their own.
    fn convert_messages_to_gemini(
        &self,
        model: &str,
        messages: &[ChatMessage],
    ) -> AppResult<Vec<GeminiContent>> {
        let gemini_3 = is_gemini_3_or_newer(model);
        let mut contents = Vec::new();
        // Ids and names of the calls that tool messages answer.
        let mut calls: Vec<(&str, &str)> = Vec::new();
        let mut messages = messages.iter().filter(|msg| !is_system(msg)).peekable();

        while let Some(msg) = messages.next() {
            match msg.role.as_str() {
                "tool" => {
                    // The results of parallel calls are one turn, in the
                    // order of the calls.
                    let mut results = vec![self.function_response(gemini_3, &calls, msg)?];
                    while let Some(msg) = messages.next_if(|msg| msg.role == "tool") {
                        results.push(self.function_response(gemini_3, &calls, msg)?);
                    }
                    results.sort_by_key(|result| result.position);
                    let (responses, images): (Vec<_>, Vec<_>) = results
                        .into_iter()
                        .map(|result| (result.response, result.images))
                        .unzip();
                    contents.push(GeminiContent {
                        role: Some("user".to_string()),
                        parts: responses
                            .into_iter()
                            .chain(images.into_iter().flatten())
                            .collect(),
                    });
                }
                "assistant" => {
                    let tool_calls = msg.tool_calls.as_deref().unwrap_or_default();
                    let mut parts = message_parts(&msg.content)?;
                    if !tool_calls.is_empty() {
                        parts.retain(|part| part.text.as_deref() != Some(""));
                        calls = tool_calls
                            .iter()
                            .map(|call| (call.id.as_str(), call.function.name.as_str()))
                            .collect();
                    }
                    for (index, tool_call) in tool_calls.iter().enumerate() {
                        let remembered = self.remembered(&tool_call.id);
                        parts.push(GeminiPart {
                            function_call: Some(GeminiFunctionCall {
                                id: remembered.gemini_id,
                                name: tool_call.function.name.clone(),
                                args: serde_json::from_str(&tool_call.function.arguments)
                                    .ok()
                                    .filter(serde_json::Value::is_object)
                                    .unwrap_or_else(|| serde_json::json!({})),
                            }),
                            // Of parallel calls only the first has one.
                            thought_signature: remembered.thought_signature.or_else(|| {
                                (gemini_3 && index == 0).then(|| NO_SIGNATURE.to_string())
                            }),
                            ..GeminiPart::default()
                        });
                    }
                    contents.push(GeminiContent {
                        role: Some("model".to_string()),
                        parts,
                    });
                }
                _ => contents.push(GeminiContent {
                    role: Some("user".to_string()),
                    parts: message_parts(&msg.content)?,
                }),
            }
        }

        Ok(contents)
    }

    /// The result of one of `calls`. Gemini matches results by function name,
    /// which a tool message does not have to have.
    fn function_response(
        &self,
        gemini_3: bool,
        calls: &[(&str, &str)],
        msg: &ChatMessage,
    ) -> AppResult<FunctionResult> {
        let call_id = msg.tool_call_id.as_deref().ok_or_else(|| {
            AppError::InvalidParams("Tool message missing tool_call_id".to_string())
        })?;
        let position = calls.iter().position(|(id, _)| *id == call_id);
        let name = position
            .map(|position| calls[position].1)
            .or(msg.name.as_deref())
            .unwrap_or("unknown");
        let text = msg.content.as_text();
        let response = match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(value) if value.is_object() => value,
            Ok(value) => serde_json::json!({ "result": value }),
            Err(_) => serde_json::json!({ "result": text }),
        };
        let mut images: Vec<GeminiPart> = message_parts(&msg.content)?
            .into_iter()
            .filter(|part| part.inline_data.is_some())
            .collect();
        // Gemini 3 takes the images of a result inside it, older models only
        // next to the results.
        let nested = if gemini_3 && !images.is_empty() {
            Some(std::mem::take(&mut images))
        } else {
            None
        };
        Ok(FunctionResult {
            position: position.unwrap_or(usize::MAX),
            response: GeminiPart {
                function_response: Some(GeminiFunctionResponse {
                    id: self.remembered(call_id).gemini_id,
                    name: name.to_string(),
                    response,
                    parts: nested,
                }),
                ..GeminiPart::default()
            },
            images,
        })
    }

    /// The body for `generateContent` and `streamGenerateContent`.
    fn chat_request(&self, request: &CompletionRequest) -> AppResult<GeminiRequest> {
        let mut system = system_text(&request.messages, "Gemini")?;

        // Before Gemini 3, JSON output cannot be set together with tools, not
        // even with ones the model may not call, and the API's other models do
        // not have the setting.
        let gemini_3 = is_gemini_3_or_newer(&request.model);
        let mut output = JsonOutput::of(request.response_format.as_ref());
        if let Some(json) = output {
            let native =
                gemini_3 || (gemini_version(&request.model).is_some() && !offers_tools(request));
            if !native {
                system = Some(with_instruction(system, &json.instruction()));
                output = None;
            }
        }

        let tools = request
            .tools
            .as_ref()
            .filter(|tools| !tools.is_empty() && (gemini_3 || output.is_none()))
            .map(|tools| {
                vec![GeminiTool {
                    function_declarations: tools
                        .iter()
                        .map(|t| GeminiFunctionDeclaration {
                            name: t.function.name.clone(),
                            description: t.function.description.clone().unwrap_or_default(),
                            parameters_json_schema: json_schema(&t.function.parameters),
                        })
                        .collect(),
                }]
            });

        // Refused without tools.
        let tool_choice = request.tool_choice.as_ref().filter(|_| tools.is_some());
        let tool_config = tool_choice.map(|tc| {
            let (mode, names) = match tc {
                super::ToolChoice::Auto(s) => match s.as_str() {
                    "none" => ("NONE".to_string(), None),
                    "required" => ("ANY".to_string(), None),
                    _ => ("AUTO".to_string(), None),
                },
                super::ToolChoice::Specific { function, .. } => {
                    ("ANY".to_string(), Some(vec![function.name.clone()]))
                }
            };
            GeminiToolConfig {
                function_calling_config: GeminiFunctionCallingConfig {
                    mode,
                    allowed_function_names: names,
                },
            }
        });

        Ok(GeminiRequest {
            contents: self.convert_messages_to_gemini(&request.model, &request.messages)?,
            system_instruction: system.map(|text| GeminiContent {
                role: Some("user".to_string()),
                parts: vec![GeminiPart::text(text)],
            }),
            generation_config: Some(GeminiGenerationConfig {
                temperature: request.temperature,
                max_output_tokens: request.max_tokens,
                top_p: request.top_p,
                top_k: request.top_k,
                stop_sequences: request.stop.clone(),
                seed: request.seed,
                response_mime_type: output.map(|_| "application/json"),
                response_json_schema: match output {
                    Some(JsonOutput::Schema(schema)) => json_schema(schema),
                    _ => None,
                },
            }),
            tools,
            tool_config,
        })
    }

    /// Send a chat request to `method` and return the successful response.
    async fn send_chat(
        &self,
        request: &CompletionRequest,
        method: &str,
    ) -> AppResult<reqwest::Response> {
        let model = request
            .model
            .strip_prefix("models/")
            .unwrap_or(&request.model);
        let url = format!("{}/models/{model}:{method}", self.base_url);
        debug!("Sending chat request to Gemini: {url}");

        let response = self
            .client
            .post(&url)
            .header(API_KEY_HEADER, &self.api_key)
            .json(&self.chat_request(request)?)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Gemini request failed", e))?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("Gemini", response).await);
        }
        Ok(response)
    }

    /// Get model pricing information
    fn get_model_pricing(&self, model: &str) -> PricingInfo {
        // Pricing as of 2025 (per 1M tokens, converted to per 1K)
        match model {
            m if m.contains("gemini-1.5-pro") => PricingInfo {
                input_cost_per_1k: 0.00125, // $1.25 per 1M tokens
                output_cost_per_1k: 0.005,  // $5.00 per 1M tokens
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            },
            m if m.contains("gemini-1.5-flash") => PricingInfo {
                input_cost_per_1k: 0.000075, // $0.075 per 1M tokens
                output_cost_per_1k: 0.0003,  // $0.30 per 1M tokens
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            },
            m if m.contains("gemini-2.0-flash") => PricingInfo {
                input_cost_per_1k: 0.0, // Free during preview
                output_cost_per_1k: 0.0,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            },
            _ => PricingInfo {
                // Default pricing for unknown models
                input_cost_per_1k: 0.001,
                output_cost_per_1k: 0.002,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            },
        }
    }
}

#[async_trait]
impl ModelProvider for GeminiProvider {
    fn upstream_api(&self) -> lr_types::LlmApi {
        lr_types::LlmApi::GeminiGenerateContent
    }

    fn name(&self) -> &str {
        "gemini"
    }

    async fn health_check(&self) -> ProviderHealth {
        let start = Instant::now();

        // Query a single model instead of listing all models.
        // Accept both 200 (exists) and 404 (retired but API up, auth valid).
        // A bad API key returns 401/403, correctly treated as unhealthy.
        let url = format!("{}/models/gemini-2.0-flash", self.base_url);

        match self
            .client
            .get(&url)
            .header(API_KEY_HEADER, &self.api_key)
            .send()
            .await
        {
            Ok(response) => {
                let latency_ms = start.elapsed().as_millis() as u64;
                let status = response.status();
                if status.is_success() || status.as_u16() == 404 {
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
                    warn!("Gemini health check failed with status: {}", status);
                    ProviderHealth {
                        status: HealthStatus::Unhealthy,
                        latency_ms: Some(latency_ms),
                        last_checked: Utc::now(),
                        error_message: Some(format!("HTTP {}", status)),
                    }
                }
            }
            Err(e) => {
                error!("Gemini health check failed: {}", e);
                ProviderHealth {
                    status: HealthStatus::Unhealthy,
                    latency_ms: None,
                    last_checked: Utc::now(),
                    error_message: Some(e.to_string()),
                }
            }
        }
    }

    async fn list_models(&self) -> AppResult<Vec<ModelInfo>> {
        let url = format!("{}/models", self.base_url);
        debug!("Fetching Gemini models from: {}", url);

        let response = self
            .client
            .get(&url)
            .header(API_KEY_HEADER, &self.api_key)
            .send()
            .await
            .map_err(|e| {
                AppError::Provider(format!(
                    "Failed to connect to Gemini API: {}",
                    transport_error_message(e)
                ))
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(AppError::Provider(format!(
                "Gemini API error {}: {}",
                status, error_text
            )));
        }

        let models_response: GeminiModelsResponse = response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse Gemini response: {}", e)))?;

        let models: Vec<ModelInfo> = models_response
            .models
            .into_iter()
            .filter(|model| {
                // Include models that support generateContent or embedContent
                model
                    .supported_generation_methods
                    .contains(&"generateContent".to_string())
                    || model
                        .supported_generation_methods
                        .contains(&"embedContent".to_string())
            })
            .map(|model| {
                let is_embedding = model
                    .supported_generation_methods
                    .contains(&"embedContent".to_string());
                let is_generative = model
                    .supported_generation_methods
                    .contains(&"generateContent".to_string());

                // Extract capabilities based on supported generation methods
                let mut capabilities = if is_embedding && !is_generative {
                    vec![Capability::Embedding]
                } else {
                    vec![
                        Capability::Chat,
                        Capability::Completion,
                        Capability::FunctionCalling,
                    ]
                };

                if model.name.contains("vision") {
                    capabilities.push(Capability::Vision);
                }

                // Parse context window from input/output token limits
                let context_window = model.input_token_limit.unwrap_or(32768);

                ModelInfo {
                    id: model.name.clone(),
                    name: model.display_name.unwrap_or_else(|| model.name.clone()),
                    provider: "gemini".to_string(),
                    parameter_count: None, // Gemini doesn't expose parameter counts
                    context_window,
                    supports_streaming: is_generative,
                    capabilities,
                    detailed_capabilities: None,
                }
            })
            .collect();

        debug!("Found {} Gemini models", models.len());
        Ok(models)
    }

    async fn get_pricing(&self, model: &str) -> AppResult<PricingInfo> {
        // Try catalog first (embedded OpenRouter data)
        // Normalize model name: "models/gemini-2.0-flash" -> "gemini-2.0-flash"
        let model_id = model.strip_prefix("models/").unwrap_or(model);

        if let Some(catalog_model) = lr_catalog::find_model("google", model_id) {
            tracing::debug!("Using catalog pricing for Gemini model: {}", model);
            return Ok(PricingInfo {
                input_cost_per_1k: catalog_model.pricing.prompt_cost_per_1k(),
                output_cost_per_1k: catalog_model.pricing.completion_cost_per_1k(),
                reasoning_cost_per_1k: catalog_model.pricing.reasoning_cost_per_1k(),
                cache_read_cost_per_1k: catalog_model.pricing.cache_read_cost_per_1k(),
                cache_write_cost_per_1k: catalog_model.pricing.cache_write_cost_per_1k(),
                currency: catalog_model.pricing.currency.to_string(),
            });
        }

        // Fallback to hardcoded pricing
        tracing::debug!("Using fallback pricing for Gemini model: {}", model);
        Ok(self.get_model_pricing(model))
    }

    fn enforces_json(&self) -> bool {
        true
    }

    async fn complete(&self, request: CompletionRequest) -> AppResult<CompletionResponse> {
        let response: GeminiResponse = self
            .send_chat(&request, "generateContent")
            .await?
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse Gemini response: {}", e)))?;

        let usage = response
            .usage_metadata
            .as_ref()
            .map(GeminiUsageMetadata::to_token_usage)
            .unwrap_or(TokenUsage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                prompt_tokens_details: None,
                completion_tokens_details: None,
            });
        let mut answer = GeminiAnswer::new(self.calls.clone());
        let part = answer
            .read(response)?
            .ok_or_else(|| AppError::Provider("No candidates in Gemini response".to_string()))?;

        debug!("Completion successful, tokens: {}", usage.total_tokens);
        Ok(CompletionResponse {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4()),
            object: "chat.completion".to_string(),
            created: Utc::now().timestamp(),
            model: request.model,
            provider: self.name().to_string(),
            choices: vec![CompletionChoice {
                index: 0,
                finish_reason: Some(
                    part.finish_reason
                        .unwrap_or_else(|| answer.finish_reason("STOP"))
                        .to_string(),
                ),
                message: ChatMessage {
                    annotations: None,
                    role: "assistant".to_string(),
                    content: super::ChatMessageContent::Text(part.text),
                    tool_calls: (!part.tool_calls.is_empty()).then_some(part.tool_calls),
                    tool_call_id: None,
                    name: None,
                    reasoning_content: (!part.reasoning.is_empty()).then_some(part.reasoning),
                },
                logprobs: None, // Gemini does not support logprobs
            }],
            usage,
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
        let response = self
            .send_chat(&request, "streamGenerateContent?alt=sse")
            .await?;
        let parser = GeminiStreamParser {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4()),
            model: request.model,
            answer: GeminiAnswer::new(self.calls.clone()),
            next_tool_index: 0,
        };
        let lines = crate::sse_lines::line_batches(response.bytes_stream());
        // Every chunk repeats `usageMetadata` with running totals;
        // `usage_once_at_end` keeps the last one.
        Ok(stream_usage::usage_once_at_end(parse_lines(lines, parser)))
    }

    fn supports_feature(&self, feature: &str) -> bool {
        matches!(
            feature,
            "thinking_level" | "web_grounding" | "code_execution"
        )
    }

    fn get_feature_adapter(
        &self,
        feature: &str,
    ) -> Option<Box<dyn crate::features::FeatureAdapter>> {
        match feature {
            "thinking_level" => Some(Box::new(
                crate::features::gemini_thinking::GeminiThinkingAdapter,
            )),
            "json_mode" => Some(Box::new(crate::features::json_mode::JsonModeAdapter)),
            _ => None,
        }
    }

    fn supports_embeddings(&self) -> bool {
        true
    }

    fn supports_image_generation(&self) -> bool {
        true
    }

    fn get_feature_support(&self, instance_name: &str) -> super::ProviderFeatureSupport {
        let mut support = super::default_feature_support(self, instance_name);

        for f in &mut support.model_features {
            match f.name.as_str() {
                "Thinking Level" => {
                    f.support = super::SupportLevel::Partial;
                    f.notes = Some("Only Gemini 2.0 Flash Thinking and Gemini 3 models support thinking level (low/medium/high); other Gemini models do not".into());
                }
                "Function Calling" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some("Gemini Pro and Flash models support function calling".into());
                }
                "Vision" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes =
                        Some("Gemini Pro and Flash models can process images and video".into());
                }
                "JSON Mode" => {
                    f.notes = Some("Gemini supports JSON output via response MIME type".into());
                }
                "N Completions" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some(
                        "Gemini supports candidateCount parameter for multiple completions".into(),
                    );
                }
                "Reasoning Effort" => {
                    f.support = super::SupportLevel::Translated;
                    f.notes = Some("Mapped to Gemini's thinking_level config; requires Gemini 2.0+ thinking models".into());
                }
                _ => {}
            }
        }

        // Gemini-specific endpoint notes
        for e in &mut support.endpoints {
            if e.name == "Embeddings" {
                e.notes = Some(
                    "Gemini text-embedding models; several inputs are sent with batchEmbedContents (no pre-tokenized input)".into(),
                );
            }
        }

        support
    }

    async fn embed(&self, request: super::EmbeddingRequest) -> AppResult<super::EmbeddingResponse> {
        let (texts, batched) = match request.input {
            super::EmbeddingInput::Single(text) => (vec![text], false),
            super::EmbeddingInput::Multiple(texts) => (texts, true),
            super::EmbeddingInput::Tokens(_) => {
                return Err(AppError::InvalidParams(
                    "Gemini embeddings do not support pre-tokenized input".to_string(),
                ));
            }
        };
        if texts.is_empty() {
            return Err(AppError::Provider(
                "Embedding input must contain at least one text".to_string(),
            ));
        }
        let model_name = request
            .model
            .strip_prefix("models/")
            .unwrap_or(&request.model);

        let mut vectors = Vec::with_capacity(texts.len());
        if batched {
            for chunk in texts.chunks(GEMINI_EMBED_BATCH_LIMIT) {
                vectors.extend(self.batch_embed(model_name, chunk).await?);
            }
        } else {
            vectors.push(self.embed_one(model_name, &texts[0]).await?);
        }

        // Gemini doesn't return token usage for embeddings, estimate it
        let estimated_tokens = texts
            .iter()
            .map(|text| (text.len() / 4).max(1) as u32)
            .sum::<u32>();

        Ok(super::EmbeddingResponse {
            object: "list".to_string(),
            data: vectors
                .into_iter()
                .enumerate()
                .map(|(index, values)| super::Embedding {
                    object: "embedding".to_string(),
                    embedding: Some(values),
                    index,
                })
                .collect(),
            model: request.model,
            usage: super::EmbeddingUsage {
                prompt_tokens: estimated_tokens,
                total_tokens: estimated_tokens,
            },
        })
    }

    async fn generate_image(
        &self,
        request: super::ImageGenerationRequest,
    ) -> AppResult<super::ImageGenerationResponse> {
        // Gemini uses Imagen models for image generation
        // API endpoint: models/{model}:predict
        let model = if request.model.starts_with("models/") {
            request.model.clone()
        } else {
            format!("models/{}", request.model)
        };

        let url = format!("{}/{}:predict", self.base_url, model);

        // Imagen request format
        let instances = vec![serde_json::json!({
            "prompt": request.prompt
        })];

        // Build parameters
        let mut parameters = serde_json::json!({
            "sampleCount": request.n.unwrap_or(1)
        });

        if let Some(size) = &request.size {
            // Parse size to get aspect ratio
            if let Some((w, h)) = size.split_once('x') {
                if let (Ok(width), Ok(height)) = (w.parse::<u32>(), h.parse::<u32>()) {
                    // Imagen uses aspectRatio instead of exact dimensions
                    let ratio = if width > height {
                        "16:9"
                    } else if height > width {
                        "9:16"
                    } else {
                        "1:1"
                    };
                    parameters["aspectRatio"] = serde_json::json!(ratio);
                }
            }
        }

        // Response format
        if request.response_format.as_deref() == Some("b64_json") {
            parameters["outputOptions"] = serde_json::json!({
                "mimeType": "image/png"
            });
        }

        let gemini_request = serde_json::json!({
            "instances": instances,
            "parameters": parameters
        });

        debug!(
            "Gemini image generation request to {}: {:?}",
            url, gemini_request
        );

        let response = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header(API_KEY_HEADER, &self.api_key)
            .json(&gemini_request)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Gemini request failed", e))?;

        if !response.status().is_success() {
            return Err(crate::http_client::provider_error("Gemini", response).await);
        }

        let api_response: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse response: {}", e)))?;

        debug!("Gemini image response: {:?}", api_response);

        // Parse Imagen response format
        let empty_vec = vec![];
        let predictions = api_response["predictions"].as_array().unwrap_or(&empty_vec);

        let data: Vec<super::GeneratedImage> = predictions
            .iter()
            .map(|pred| {
                // Imagen returns base64 encoded images in "bytesBase64Encoded" field
                let b64 = pred["bytesBase64Encoded"]
                    .as_str()
                    .or_else(|| pred["image"]["bytesBase64Encoded"].as_str())
                    .map(|s| s.to_string());

                super::GeneratedImage {
                    url: None,
                    b64_json: b64,
                    revised_prompt: None,
                }
            })
            .collect();

        Ok(super::ImageGenerationResponse {
            created: chrono::Utc::now().timestamp(),
            data,
        })
    }
}

// Gemini API types

#[derive(Debug, Serialize, Deserialize)]
struct GeminiModelsResponse {
    models: Vec<GeminiModel>,
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiModel {
    name: String,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    #[serde(rename = "supportedGenerationMethods")]
    supported_generation_methods: Vec<String>,
    #[serde(rename = "inputTokenLimit")]
    input_token_limit: Option<u32>,
    #[serde(rename = "outputTokenLimit")]
    output_token_limit: Option<u32>,
}

#[derive(Debug, Serialize)]
struct GeminiRequest {
    contents: Vec<GeminiContent>,
    #[serde(rename = "systemInstruction", skip_serializing_if = "Option::is_none")]
    system_instruction: Option<GeminiContent>,
    #[serde(rename = "generationConfig", skip_serializing_if = "Option::is_none")]
    generation_config: Option<GeminiGenerationConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<GeminiTool>>,
    #[serde(rename = "toolConfig", skip_serializing_if = "Option::is_none")]
    tool_config: Option<GeminiToolConfig>,
}

/// Gemini tool configuration for controlling function calling behavior
#[derive(Debug, Serialize, Deserialize)]
struct GeminiToolConfig {
    #[serde(rename = "functionCallingConfig")]
    function_calling_config: GeminiFunctionCallingConfig,
}

/// Gemini function calling mode configuration
#[derive(Debug, Serialize, Deserialize)]
struct GeminiFunctionCallingConfig {
    mode: String,
    #[serde(
        rename = "allowedFunctionNames",
        skip_serializing_if = "Option::is_none"
    )]
    allowed_function_names: Option<Vec<String>>,
}

/// Gemini tool definition
#[derive(Debug, Serialize, Deserialize)]
struct GeminiTool {
    function_declarations: Vec<GeminiFunctionDeclaration>,
}

/// Gemini function declaration
#[derive(Debug, Serialize, Deserialize)]
struct GeminiFunctionDeclaration {
    name: String,
    description: String,
    /// Takes JSON Schema as clients and MCP servers write it; `parameters`
    /// takes only OpenAPI's part of it and refuses the rest.
    #[serde(
        rename = "parametersJsonSchema",
        skip_serializing_if = "Option::is_none"
    )]
    parameters_json_schema: Option<serde_json::Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GeminiContent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    /// Absent when an answer ended without any.
    #[serde(default)]
    parts: Vec<GeminiPart>,
}

/// One of its fields has the content; parts of other kinds have none of them.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GeminiPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inline_data: Option<GeminiBlob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    function_call: Option<GeminiFunctionCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    function_response: Option<GeminiFunctionResponse>,
    /// The text is a summary of the model's thinking.
    #[serde(skip_serializing_if = "Option::is_none")]
    thought: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thought_signature: Option<String>,
}

impl GeminiPart {
    fn text(text: String) -> Self {
        Self {
            text: Some(text),
            ..Self::default()
        }
    }
}

/// The parts of a message in order: at least one, as Gemini requires.
fn message_parts(content: &super::ChatMessageContent) -> AppResult<Vec<GeminiPart>> {
    if !content.has_images() {
        return Ok(vec![GeminiPart::text(content.as_text())]);
    }
    pieces(content)?
        .into_iter()
        .map(|piece| {
            Ok(match piece {
                Piece::Text(text) => GeminiPart::text(text.to_string()),
                Piece::Image(image) => {
                    let (mime_type, data) = image.inline("Gemini")?;
                    GeminiPart {
                        inline_data: Some(GeminiBlob {
                            mime_type,
                            data: data.to_string(),
                        }),
                        ..GeminiPart::default()
                    }
                }
            })
        })
        .collect()
}

/// A result ready to be put among those of the same turn.
struct FunctionResult {
    /// Of its call among the calls of the turn before.
    position: usize,
    response: GeminiPart,
    images: Vec<GeminiPart>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiBlob {
    mime_type: String,
    data: String,
}

/// Gemini function call (from model)
#[derive(Debug, Serialize, Deserialize)]
struct GeminiFunctionCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    /// Absent when the function takes no arguments.
    #[serde(default)]
    args: serde_json::Value,
}

/// Gemini function response (from user)
#[derive(Debug, Serialize, Deserialize)]
struct GeminiFunctionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    /// Always an object.
    response: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parts: Option<Vec<GeminiPart>>,
}

/// A schema for one of Gemini's JSON Schema fields. An empty one says
/// nothing, and is left out.
fn json_schema(schema: &serde_json::Value) -> Option<serde_json::Value> {
    let mut schema = schema.as_object()?.clone();
    schema.remove("$schema");
    (!schema.is_empty()).then_some(serde_json::Value::Object(schema))
}

#[derive(Debug, Serialize)]
struct GeminiGenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(rename = "maxOutputTokens", skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(rename = "topP", skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(rename = "topK", skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(rename = "stopSequences", skip_serializing_if = "Option::is_none")]
    stop_sequences: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<i64>,
    #[serde(rename = "responseMimeType", skip_serializing_if = "Option::is_none")]
    response_mime_type: Option<&'static str>,
    #[serde(rename = "responseJsonSchema", skip_serializing_if = "Option::is_none")]
    response_json_schema: Option<serde_json::Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiResponse {
    /// Absent on a trailing usage-only stream chunk.
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(rename = "usageMetadata")]
    usage_metadata: Option<GeminiUsageMetadata>,
    #[serde(rename = "promptFeedback", default)]
    prompt_feedback: Option<GeminiPromptFeedback>,
    /// Set when a stream that has started fails.
    #[serde(default)]
    error: Option<GeminiError>,
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiPromptFeedback {
    /// Why Gemini refused the prompt. There is no candidate then.
    #[serde(rename = "blockReason", default)]
    block_reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiError {
    #[serde(default)]
    code: u16,
    #[serde(default)]
    message: String,
}

impl GeminiError {
    fn into_app_error(self) -> AppError {
        let message = format!("Gemini stream error ({}): {}", self.code, self.message);
        match self.code {
            429 => AppError::RateLimitExceeded,
            status @ 400..=499 => AppError::ProviderStatus { status, message },
            status => AppError::ProviderUnavailable {
                status: if status == 0 { 500 } else { status },
                message,
                retry_after_secs: None,
            },
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiCandidate {
    /// Absent when an answer was stopped before it had any.
    #[serde(default)]
    content: GeminiContent,
    #[serde(rename = "finishReason")]
    finish_reason: Option<String>,
}

/// Reads an answer, whole or in the pieces a stream sends.
struct GeminiAnswer {
    calls: Arc<Mutex<RememberedCalls>>,
    called_tools: bool,
}

/// What one piece of an answer adds to it.
struct AnswerPart {
    text: String,
    reasoning: String,
    tool_calls: Vec<ToolCall>,
    /// OpenAI's, once the answer has ended.
    finish_reason: Option<&'static str>,
}

impl GeminiAnswer {
    fn new(calls: Arc<Mutex<RememberedCalls>>) -> Self {
        Self {
            calls,
            called_tools: false,
        }
    }

    fn finish_reason(&self, reason: &str) -> &'static str {
        let reason = match reason {
            "MAX_TOKENS" => "length",
            "SAFETY"
            | "RECITATION"
            | "PROHIBITED_CONTENT"
            | "BLOCKLIST"
            | "SPII"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "IMAGE_RECITATION" => "content_filter",
            _ => "stop",
        };
        crate::chat_translate::finish_reason(reason, self.called_tools)
    }

    /// `None` when the response has no candidate, as the last one of a stream
    /// that only reports usage.
    fn read(&mut self, response: GeminiResponse) -> AppResult<Option<AnswerPart>> {
        if let Some(error) = response.error {
            return Err(error.into_app_error());
        }
        let Some(candidate) = response.candidates.into_iter().next() else {
            let blocked = response
                .prompt_feedback
                .and_then(|feedback| feedback.block_reason);
            return match blocked {
                Some(reason) => Err(AppError::ProviderStatus {
                    status: 400,
                    message: format!(
                        "Gemini blocked the prompt under its content policy: {reason}"
                    ),
                }),
                None => Ok(None),
            };
        };

        let mut answer = AnswerPart {
            text: String::new(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish_reason: None,
        };
        for part in candidate.content.parts {
            if let Some(call) = part.function_call {
                let id = format!("call_{}", uuid::Uuid::new_v4().simple());
                if call.id.is_some() || part.thought_signature.is_some() {
                    self.calls
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .add(
                            id.clone(),
                            RememberedCall {
                                gemini_id: call.id,
                                thought_signature: part.thought_signature,
                            },
                        );
                }
                answer.tool_calls.push(ToolCall {
                    id,
                    tool_type: "function".to_string(),
                    function: FunctionCall {
                        name: call.name,
                        arguments: if call.args.is_null() {
                            "{}".to_string()
                        } else {
                            call.args.to_string()
                        },
                    },
                });
            } else if let Some(text) = part.text {
                if part.thought == Some(true) {
                    answer.reasoning.push_str(&text);
                } else {
                    answer.text.push_str(&text);
                }
            }
        }
        self.called_tools |= !answer.tool_calls.is_empty();
        answer.finish_reason = candidate
            .finish_reason
            .as_deref()
            .map(|reason| self.finish_reason(reason));
        Ok(Some(answer))
    }
}

/// Converts the events of one stream to OpenAI chunks.
struct GeminiStreamParser {
    id: String,
    model: String,
    answer: GeminiAnswer,
    next_tool_index: u32,
}

impl GeminiStreamParser {
    fn chunk(&mut self, response: GeminiResponse) -> AppResult<Option<CompletionChunk>> {
        let usage = response
            .usage_metadata
            .as_ref()
            .map(GeminiUsageMetadata::to_token_usage);
        let part = self.answer.read(response)?;
        if part.is_none() && usage.is_none() {
            return Ok(None);
        }
        let choices = part.map(|part| {
            let tool_calls: Vec<super::ToolCallDelta> = part
                .tool_calls
                .into_iter()
                .map(|call| {
                    // Gemini sends each call whole.
                    let index = self.next_tool_index;
                    self.next_tool_index += 1;
                    super::ToolCallDelta {
                        index,
                        id: Some(call.id),
                        tool_type: Some(call.tool_type),
                        function: Some(super::FunctionCallDelta {
                            name: Some(call.function.name),
                            arguments: Some(call.function.arguments),
                        }),
                    }
                })
                .collect();
            ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    annotations: None,
                    role: Some("assistant".to_string()),
                    content: (!part.text.is_empty()).then_some(part.text),
                    tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
                    reasoning_content: (!part.reasoning.is_empty()).then_some(part.reasoning),
                },
                finish_reason: part.finish_reason.map(str::to_string),
            }
        });
        Ok(Some(CompletionChunk {
            id: self.id.clone(),
            object: "chat.completion.chunk".to_string(),
            created: Utc::now().timestamp(),
            model: self.model.clone(),
            choices: choices.into_iter().collect(),
            extensions: None,
            usage,
            provider: None,
        }))
    }
}

impl StreamParser for GeminiStreamParser {
    fn line(&mut self, line: &str) -> Vec<AppResult<CompletionChunk>> {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return Vec::new();
        };
        if data == "[DONE]" {
            return Vec::new();
        }
        match serde_json::from_str(data) {
            Ok(response) => self.chunk(response).transpose().into_iter().collect(),
            Err(e) => {
                error!("Failed to parse Gemini stream chunk: {}", e);
                Vec::new()
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiUsageMetadata {
    /// Includes `cachedContentTokenCount`.
    #[serde(rename = "promptTokenCount", default)]
    prompt_token_count: u32,
    /// Visible output only; thinking is counted in `thoughtsTokenCount`.
    #[serde(rename = "candidatesTokenCount", default)]
    candidates_token_count: u32,
    #[serde(rename = "totalTokenCount", default)]
    total_token_count: u32,
    #[serde(
        rename = "thoughtsTokenCount",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    thoughts_token_count: Option<u32>,
    #[serde(
        rename = "cachedContentTokenCount",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    cached_content_token_count: Option<u32>,
}

impl GeminiUsageMetadata {
    /// Thinking tokens are billed as output, so `completion_tokens` is
    /// candidates + thoughts, with thoughts broken out as
    /// `reasoning_tokens`. Cached prompt tokens are part of
    /// `prompt_tokens`, broken out as `cached_tokens`.
    fn to_token_usage(&self) -> TokenUsage {
        let completion_tokens = self
            .candidates_token_count
            .saturating_add(self.thoughts_token_count.unwrap_or(0));
        TokenUsage {
            prompt_tokens: self.prompt_token_count,
            completion_tokens,
            total_tokens: if self.total_token_count > 0 {
                self.total_token_count
            } else {
                self.prompt_token_count.saturating_add(completion_tokens)
            },
            prompt_tokens_details: self.cached_content_token_count.map(|cached| {
                super::PromptTokensDetails {
                    anthropic_cache_creation_1h_tokens: None,
                    cached_tokens: Some(cached),
                    cache_creation_tokens: None,
                    cache_read_tokens: None,
                }
            }),
            completion_tokens_details: self.thoughts_token_count.map(|thoughts| {
                super::CompletionTokensDetails {
                    reasoning_tokens: Some(thoughts),
                    thinking_tokens: None,
                    audio_tokens: None,
                }
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Security regression: the API key must travel in a header, never in the
    /// URL, and transport errors must not echo the URL. Previously the key was
    /// a `?key=` query parameter and reqwest's error text (which includes the
    /// full URL) was returned to API clients in 502 bodies.
    #[tokio::test]
    async fn api_key_never_appears_in_url_or_transport_errors() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const KEY: &str = "AIzaSyTESTKEY-secret-0123456789";

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            // First connection: read the request head, answer 500, report what we saw.
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = sock
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 4\r\nconnection: close\r\n\r\nboom")
                .await;
            let _ = seen_tx.send(String::from_utf8_lossy(&buf).to_string());
            // Second connection: drop immediately so reqwest reports a transport error.
            let (sock, _) = listener.accept().await.unwrap();
            drop(sock);
        });

        let provider =
            GeminiProvider::with_base_url(KEY.to_string(), format!("http://{}/v1beta", addr));

        // 1. The request carries the key in a header and not in the URL.
        let err = provider.list_models().await.unwrap_err().to_string();
        let seen = seen_rx.await.unwrap();
        let request_line = seen.lines().next().unwrap_or_default().to_string();
        assert!(
            request_line.starts_with("GET /v1beta/models "),
            "unexpected request line: {request_line}"
        );
        assert!(
            !request_line.contains(KEY),
            "key leaked into URL: {request_line}"
        );
        assert!(
            seen.to_ascii_lowercase()
                .contains(&format!("{}: {}", API_KEY_HEADER, KEY).to_ascii_lowercase()),
            "key header missing from request:\n{seen}"
        );
        assert!(!err.contains(KEY), "key leaked into HTTP error: {err}");

        // 2. A transport-level failure is reported without the URL (and so
        //    without anything that was ever in the URL).
        let err = provider.list_models().await.unwrap_err().to_string();
        assert!(!err.contains(KEY), "key leaked into transport error: {err}");
        assert!(
            !err.contains("for url"),
            "transport error still echoes the URL: {err}"
        );
    }
    #[test]
    fn test_provider_name() {
        let provider = GeminiProvider::new("test-key".to_string());
        assert_eq!(provider.name(), "gemini");
    }

    #[test]
    fn test_pricing_gemini_pro() {
        let provider = GeminiProvider::new("test-key".to_string());
        let pricing = provider.get_model_pricing("gemini-1.5-pro");
        assert_eq!(pricing.input_cost_per_1k, 0.00125);
        assert_eq!(pricing.output_cost_per_1k, 0.005);
        assert_eq!(pricing.currency, "USD");
    }

    #[test]
    fn test_pricing_gemini_flash() {
        let provider = GeminiProvider::new("test-key".to_string());
        let pricing = provider.get_model_pricing("gemini-1.5-flash");
        assert_eq!(pricing.input_cost_per_1k, 0.000075);
        assert_eq!(pricing.output_cost_per_1k, 0.0003);
    }

    #[test]
    fn test_pricing_gemini_2_flash() {
        let provider = GeminiProvider::new("test-key".to_string());
        let pricing = provider.get_model_pricing("gemini-2.0-flash");
        assert_eq!(pricing.input_cost_per_1k, 0.0);
        assert_eq!(pricing.output_cost_per_1k, 0.0);
    }

    use crate::openai_compatible::stream_usage::test_support::*;
    use serde_json::json;

    fn message(value: serde_json::Value) -> ChatMessage {
        serde_json::from_value(value).unwrap()
    }

    fn user(content: impl Into<serde_json::Value>) -> ChatMessage {
        message(json!({"role": "user", "content": content.into()}))
    }

    /// An assistant turn that makes `calls`, given as `(id, name)`.
    fn calling(calls: &[(&str, &str)]) -> ChatMessage {
        let calls: Vec<_> = calls
            .iter()
            .map(|(id, name)| {
                json!({"id": id, "type": "function",
                       "function": {"name": name, "arguments": "{\"q\":1}"}})
            })
            .collect();
        message(json!({"role": "assistant", "content": null, "tool_calls": calls}))
    }

    fn result(id: &str, content: impl Into<serde_json::Value>) -> ChatMessage {
        message(json!({"role": "tool", "tool_call_id": id, "content": content.into()}))
    }

    fn request(model: &str, messages: Vec<ChatMessage>) -> CompletionRequest {
        CompletionRequest::new(model, messages)
    }

    fn body_of(provider: &GeminiProvider, request: &CompletionRequest) -> serde_json::Value {
        serde_json::to_value(provider.chat_request(request).unwrap()).unwrap()
    }

    fn body(request: &CompletionRequest) -> serde_json::Value {
        body_of(&GeminiProvider::new("k".into()), request)
    }

    fn with_tool(
        mut request: CompletionRequest,
        parameters: serde_json::Value,
    ) -> CompletionRequest {
        request.tools = Some(vec![serde_json::from_value(json!({
            "type": "function",
            "function": {"name": "lookup", "parameters": parameters},
        }))
        .unwrap()]);
        request
    }

    const PIXEL: &str = "data:image/png;base64,AAAA";

    #[test]
    fn messages_become_contents() {
        let body = body(&request(
            "gemini-2.5-flash",
            vec![
                message(json!({"role": "system", "content": "A"})),
                user("hi"),
                message(json!({"role": "assistant", "content": "hello"})),
                message(json!({"role": "system", "content": "B"})),
                message(json!({"role": "developer", "content": "C"})),
                user("bye"),
            ],
        ));
        assert_eq!(
            body["systemInstruction"]["parts"],
            json!([{"text": "A\n\nB\n\nC"}])
        );
        assert_eq!(
            body["contents"],
            json!([
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "hello"}]},
                {"role": "user", "parts": [{"text": "bye"}]},
            ])
        );
    }

    #[test]
    fn images_are_sent_in_place() {
        let provider = GeminiProvider::new("k".into());
        let picture = |url: &str| {
            user(json!([
                {"type": "text", "text": "What is"},
                {"type": "image_url", "image_url": {"url": url}},
                {"type": "text", "text": "this?"},
            ]))
        };
        assert_eq!(
            body(&request("gemini-2.5-flash", vec![picture(PIXEL)]))["contents"][0]["parts"],
            json!([
                {"text": "What is"},
                {"inlineData": {"mimeType": "image/png", "data": "AAAA"}},
                {"text": "this?"},
            ])
        );
        let remote = request(
            "gemini-2.5-flash",
            vec![picture("https://example.com/a.png")],
        );
        assert!(matches!(
            provider.chat_request(&remote),
            Err(AppError::UnsupportedInput(message)) if message.contains("URL")
        ));
    }

    #[test]
    fn results_of_parallel_calls_are_one_turn_in_call_order() {
        let body = body(&request(
            "gemini-2.5-flash",
            vec![
                user("hi"),
                calling(&[("c1", "weather"), ("c2", "count"), ("c3", "note")]),
                result("c3", "plain"),
                result("c1", "{\"t\":20}"),
                result("c2", "[1,2]"),
            ],
        ));
        let contents = body["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(
            contents[2],
            json!({"role": "user", "parts": [
                {"functionResponse": {"name": "weather", "response": {"t": 20}}},
                {"functionResponse": {"name": "count", "response": {"result": [1, 2]}}},
                {"functionResponse": {"name": "note", "response": {"result": "plain"}}},
            ]})
        );
        // Signatures are not required before Gemini 3.
        assert!(contents[1]["parts"][0].get("thoughtSignature").is_none());
    }

    #[test]
    fn an_image_in_a_result_goes_where_the_model_takes_it() {
        let messages = vec![
            user("hi"),
            calling(&[("c1", "screenshot")]),
            result(
                "c1",
                json!([
                    {"type": "text", "text": "done"},
                    {"type": "image_url", "image_url": {"url": PIXEL}},
                ]),
            ),
        ];
        let image = json!({"inlineData": {"mimeType": "image/png", "data": "AAAA"}});
        let old = body(&request("gemini-2.5-pro", messages.clone()));
        assert_eq!(
            old["contents"][2]["parts"],
            json!([
                {"functionResponse": {"name": "screenshot", "response": {"result": "done"}}},
                image,
            ])
        );
        let new = body(&request("gemini-3-pro-preview", messages));
        assert_eq!(
            new["contents"][2]["parts"],
            json!([{"functionResponse": {
                "name": "screenshot", "response": {"result": "done"}, "parts": [image],
            }}])
        );
    }

    #[test]
    fn a_result_without_its_call_id_is_refused() {
        let provider = GeminiProvider::new("k".into());
        let orphan = message(json!({"role": "tool", "content": "x"}));
        assert!(matches!(
            provider.chat_request(&request("gemini-2.5-pro", vec![orphan])),
            Err(AppError::InvalidParams(_))
        ));
    }

    #[test]
    fn gemini_3_gets_a_signature_on_the_first_call_of_each_turn() {
        for model in [
            "gemini-3-pro-preview",
            "models/gemini-4-flash",
            "gemini-flash-latest",
        ] {
            let body = body(&request(
                model,
                vec![
                    user("hi"),
                    calling(&[("c1", "a"), ("c2", "b")]),
                    result("c1", "1"),
                    result("c2", "2"),
                    calling(&[("c3", "a")]),
                    result("c3", "3"),
                ],
            ));
            let signature = |turn: usize, part: usize| {
                body["contents"][turn]["parts"][part].get("thoughtSignature")
            };
            assert_eq!(signature(1, 0), Some(&json!(NO_SIGNATURE)), "{model}");
            assert_eq!(signature(1, 1), None);
            assert_eq!(signature(3, 0), Some(&json!(NO_SIGNATURE)));
        }
        assert!(!is_gemini_3_or_newer("gemma-3-27b-it"));
        assert!(!is_gemini_3_or_newer("gemini-2.5-flash"));
    }

    #[test]
    fn tool_schemas_are_sent_as_json_schema() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"q": {"type": ["string", "null"], "const": "x"}},
            "additionalProperties": false,
        });
        let declaration = |parameters| {
            body(&with_tool(
                request("gemini-2.5-pro", vec![user("hi")]),
                parameters,
            ))["tools"][0]["function_declarations"][0]
                .clone()
        };
        let sent = declaration(schema.clone());
        let mut expected = schema;
        expected.as_object_mut().unwrap().remove("$schema");
        assert_eq!(sent["parametersJsonSchema"], expected);
        assert!(sent.get("parameters").is_none());
        for empty in [json!({}), json!(null)] {
            assert!(declaration(empty).get("parametersJsonSchema").is_none());
        }
    }

    #[test]
    fn json_output_is_set_or_asked_for() {
        let schema = json!({"type": "object", "properties": {"n": {"type": "integer"}}});
        let formats = [
            crate::ResponseFormat::JsonObject,
            crate::ResponseFormat::JsonSchema {
                json_schema: crate::JsonSchemaFormat::of(schema.clone()),
            },
        ];
        for (format, sent_schema) in formats.into_iter().zip([None, Some(&schema)]) {
            let mut plain = request("gemini-2.5-pro", vec![user("hi")]);
            plain.response_format = Some(format);
            let mut tools_3 = with_tool(plain.clone(), json!({"type": "object"}));
            let tools_2 = tools_3.clone();
            tools_3.model = "gemini-3-pro-preview".into();
            for request in [&plain, &tools_3] {
                let body = body(request);
                assert_eq!(
                    body["generationConfig"]["responseMimeType"],
                    "application/json"
                );
                assert_eq!(
                    body["generationConfig"].get("responseJsonSchema"),
                    sent_schema
                );
                assert!(body.get("systemInstruction").is_none());
            }
            // Tools the model may not call do not stand in the way.
            let mut none = tools_2.clone();
            none.tool_choice = Some(crate::ToolChoice::Auto("none".into()));
            let none = body(&none);
            assert_eq!(
                none["generationConfig"]["responseMimeType"],
                "application/json"
            );
            assert!(none.get("tools").is_none() && none.get("toolConfig").is_none());

            let mut gemma = plain.clone();
            gemma.model = "gemma-3-27b-it".into();
            for request in [&tools_2, &gemma] {
                let body = body(request);
                assert!(body["generationConfig"].get("responseMimeType").is_none());
                let system = body["systemInstruction"]["parts"][0]["text"]
                    .as_str()
                    .unwrap();
                assert!(system.contains("JSON"));
                assert_eq!(system.contains(&schema.to_string()), sent_schema.is_some());
            }
        }
    }

    fn call_part(name: &str, signature: Option<&str>) -> serde_json::Value {
        let mut part = json!({"functionCall": {"name": name, "id": format!("g-{name}")}});
        if let Some(signature) = signature {
            part["thoughtSignature"] = signature.into();
        }
        part
    }

    async fn streamed(events: &[serde_json::Value]) -> (GeminiProvider, Vec<CompletionChunk>) {
        let events: Vec<String> = events.iter().map(ToString::to_string).collect();
        let events: Vec<&str> = events.iter().map(String::as_str).collect();
        let server = sse_server("/models/gemini-3-pro:streamGenerateContent", sse(&events)).await;
        let provider = GeminiProvider::with_base_url("k".into(), server.uri());
        let stream = provider
            .stream_complete(stream_request("gemini-3-pro"))
            .await
            .unwrap();
        let chunks = collect(stream).await;
        (provider, chunks)
    }

    #[tokio::test]
    async fn streamed_calls_get_ids_and_indexes_of_their_own() {
        let (provider, chunks) = streamed(&[
            json!({"candidates": [{"content": {"role": "model", "parts": [
                {"text": "thinking", "thought": true},
                call_part("a", Some("sig-a")),
                call_part("b", None),
            ]}}]}),
            json!({"candidates": [{"content": {"parts": [call_part("c", None)]}}]}),
            // The last event has no parts at all.
            json!({"candidates": [{"content": {"role": "model"}, "finishReason": "STOP"}]}),
        ])
        .await;
        let calls: Vec<_> = chunks
            .iter()
            .flat_map(|chunk| &chunk.choices)
            .flat_map(|choice| choice.delta.tool_calls.iter().flatten())
            .collect();
        assert_eq!(
            calls.iter().map(|call| call.index).collect::<Vec<_>>(),
            [0, 1, 2]
        );
        let ids: std::collections::HashSet<_> =
            calls.iter().map(|call| call.id.clone().unwrap()).collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(
            calls[0].function.as_ref().unwrap().arguments.as_deref(),
            Some("{}")
        );
        assert_eq!(finish_reasons(&chunks), ["tool_calls"]);
        assert_eq!(content(&chunks), "");
        assert_eq!(
            chunks[0].choices[0].delta.reasoning_content.as_deref(),
            Some("thinking")
        );
        assert!(chunks.iter().all(|chunk| chunk.id == chunks[0].id));

        // The next request returns what Gemini sent with the calls.
        let id = |index: usize| calls[index].id.as_deref().unwrap();
        let next = body_of(
            &provider,
            &request(
                "gemini-3-pro",
                vec![
                    user("hi"),
                    calling(&[(id(0), "a"), (id(1), "b")]),
                    result(id(0), "1"),
                    result(id(1), "2"),
                ],
            ),
        );
        assert_eq!(next["contents"][1]["parts"][0]["thoughtSignature"], "sig-a");
        assert_eq!(next["contents"][1]["parts"][1]["functionCall"]["id"], "g-b");
        assert!(next["contents"][1]["parts"][1]
            .get("thoughtSignature")
            .is_none());
        assert_eq!(
            next["contents"][2]["parts"][1]["functionResponse"]["id"],
            "g-b"
        );
    }

    #[test]
    fn only_the_latest_calls_are_remembered() {
        let mut calls = RememberedCalls::default();
        for index in 0..=RememberedCalls::LIMIT {
            calls.add(
                index.to_string(),
                RememberedCall {
                    gemini_id: Some(index.to_string()),
                    thought_signature: None,
                },
            );
        }
        assert_eq!(calls.by_id.len(), RememberedCalls::LIMIT);
        assert!(calls.get("0").gemini_id.is_none());
        assert_eq!(calls.get("1").gemini_id.as_deref(), Some("1"));
    }

    async fn completed(response: serde_json::Value) -> AppResult<CompletionResponse> {
        let server = stream_server(
            "/models/gemini-2.5-pro:generateContent",
            response.to_string(),
            "application/json",
        )
        .await;
        GeminiProvider::with_base_url("k".into(), server.uri())
            .complete(request("gemini-2.5-pro", vec![user("hi")]))
            .await
    }

    #[tokio::test]
    async fn an_answer_is_read_whole() {
        let answer = completed(json!({"candidates": [{
            "content": {"role": "model", "parts": [
                {"text": "Let me "}, {"executableCode": {"code": "1"}}, {"text": "look."},
                {"functionCall": {"name": "a", "args": {"q": 1}}},
                {"functionCall": {"name": "a", "args": {"q": 2}}},
            ]},
            "finishReason": "STOP",
        }]}))
        .await
        .unwrap();
        let choice = &answer.choices[0];
        assert_eq!(choice.message.content.as_text(), "Let me look.");
        assert_eq!(choice.finish_reason.as_deref(), Some("tool_calls"));
        let calls = choice.message.tool_calls.as_ref().unwrap();
        assert_eq!(calls[1].function.arguments, "{\"q\":2}");
        assert_ne!(calls[0].id, calls[1].id);
    }

    #[tokio::test]
    async fn finish_reasons_are_translated() {
        let calling = json!({"parts": [{"functionCall": {"name": "a"}}]});
        for (reason, content, finish) in [
            (json!("STOP"), json!({}), "stop"),
            (json!("MAX_TOKENS"), json!({}), "length"),
            (json!("MAX_TOKENS"), calling.clone(), "length"),
            (json!("SAFETY"), json!({}), "content_filter"),
            (json!("PROHIBITED_CONTENT"), json!({}), "content_filter"),
            (json!("RECITATION"), json!({}), "content_filter"),
            (json!("OTHER"), json!({}), "stop"),
            (json!(null), json!({}), "stop"),
            (json!(null), calling, "tool_calls"),
        ] {
            let answer = completed(json!({"candidates": [{
                "content": content, "finishReason": reason,
            }]}))
            .await
            .unwrap();
            assert_eq!(
                answer.choices[0].finish_reason.as_deref(),
                Some(finish),
                "{reason}"
            );
        }
        // Stopped before there was any content.
        let answer = completed(json!({"candidates": [{"finishReason": "SAFETY"}]}))
            .await
            .unwrap();
        assert_eq!(
            answer.choices[0].finish_reason.as_deref(),
            Some("content_filter")
        );
    }

    #[tokio::test]
    async fn a_blocked_prompt_says_why() {
        let error = completed(json!({"promptFeedback": {"blockReason": "SAFETY"}}))
            .await
            .unwrap_err();
        assert!(
            matches!(&error, AppError::ProviderStatus { status: 400, message }
                if message.contains("SAFETY")),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn an_error_in_a_stream_ends_it() {
        use futures::StreamExt;

        let text = json!({"candidates": [{"content": {"parts": [{"text": "Hel"}]}}]}).to_string();
        let failed = json!({"error": {"code": 503, "message": "overloaded"}}).to_string();
        let server = sse_server(
            "/models/gemini-2.5-pro:streamGenerateContent",
            sse(&[&text, &failed]),
        )
        .await;
        let items: Vec<_> = GeminiProvider::with_base_url("k".into(), server.uri())
            .stream_complete(stream_request("gemini-2.5-pro"))
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(items.len(), 2);
        assert!(items[0].is_ok());
        assert!(matches!(
            &items[1],
            Err(AppError::ProviderUnavailable { status: 503, .. })
        ));
    }

    // Integration tests (require valid API key)
    #[tokio::test]
    #[ignore] // Only run with --ignored flag and valid API key
    async fn test_health_check_integration() {
        let api_key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY not set");
        let provider = GeminiProvider::new(api_key);
        let health = provider.health_check().await;
        assert_eq!(health.status, HealthStatus::Healthy);
        assert!(health.latency_ms.is_some());
    }

    #[tokio::test]
    #[ignore] // Only run with --ignored flag and valid API key
    async fn test_list_models_integration() {
        let api_key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY not set");
        let provider = GeminiProvider::new(api_key);
        let models = provider.list_models().await.unwrap();
        assert!(!models.is_empty(), "Expected at least one model");

        for model in models {
            assert_eq!(model.provider, "gemini");
            assert!(model.supports_streaming);
        }
    }

    #[tokio::test]
    #[ignore] // Only run with --ignored flag and valid API key
    async fn test_completion_integration() {
        let api_key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY not set");
        let provider = GeminiProvider::new(api_key);

        let request = CompletionRequest {
            model: "gemini-1.5-flash".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: crate::ChatMessageContent::Text("Say hello in one word".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            }],
            temperature: Some(0.7),
            max_tokens: Some(10),
            stream: false,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            top_k: None,
            seed: None,
            repetition_penalty: None,
            extensions: None,
            logprobs: None,
            top_logprobs: None,
            response_format: None,
            tool_choice: None,
            tools: None,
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
        };

        let response = provider.complete(request).await.unwrap();
        assert_eq!(response.choices.len(), 1);
        assert!(!response.choices[0].message.content.as_text().is_empty());
    }

    /// `streamGenerateContent?alt=sse` repeats `usageMetadata` on every
    /// chunk with running totals; only the final numbers are reported, and
    /// thinking tokens count as output.
    #[tokio::test]
    async fn stream_reports_last_usage_metadata() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let frames = [
            r#"{"candidates":[{"content":{"parts":[{"text":"Hello"}],"role":"model"},"index":0}],"usageMetadata":{"promptTokenCount":20,"totalTokenCount":20,"cachedContentTokenCount":8},"modelVersion":"gemini-2.5-flash"}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":" world"}],"role":"model"},"index":0}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":2,"totalTokenCount":52,"thoughtsTokenCount":30,"cachedContentTokenCount":8},"modelVersion":"gemini-2.5-flash"}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":"!"}],"role":"model"},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":3,"totalTokenCount":53,"thoughtsTokenCount":30,"cachedContentTokenCount":8,"promptTokensDetails":[{"modality":"TEXT","tokenCount":20}]},"modelVersion":"gemini-2.5-flash"}"#,
        ];
        let body = frames
            .iter()
            .map(|f| format!("data: {f}\r\n\r\n"))
            .collect::<String>();
        let server = sse_server("/models/gemini-2.5-flash:streamGenerateContent", body).await;
        let provider = GeminiProvider::with_base_url("k".to_string(), server.uri());
        let stream = provider
            .stream_complete(stream_request("gemini-2.5-flash"))
            .await
            .unwrap();
        let chunks = collect(stream).await;

        assert_eq!(chunks.len(), 4, "3 content chunks + usage");
        assert_eq!(content(&chunks), "Hello world!");
        assert_eq!(finish_reasons(&chunks), vec!["stop"]);
        let usage = single_trailing_usage(&chunks);
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens
            ),
            (20, 33, 53)
        );
        assert_eq!(usage.prompt_tokens_details.unwrap().cached_tokens, Some(8));
        assert_eq!(
            usage.completion_tokens_details.unwrap().reasoning_tokens,
            Some(30)
        );
    }

    /// A trailing chunk with `usageMetadata` but no candidates still
    /// reports usage instead of being dropped.
    #[tokio::test]
    async fn stream_reports_usage_only_chunk() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let body = [
            r#"{"candidates":[{"content":{"parts":[{"text":"Hi"}],"role":"model"},"finishReason":"STOP","index":0}]}"#,
            r#"{"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":1,"totalTokenCount":8}}"#,
        ]
        .iter()
        .map(|f| format!("data: {f}\n\n"))
        .collect::<String>();
        let server = sse_server("/models/gemini-2.0-flash:streamGenerateContent", body).await;
        let provider = GeminiProvider::with_base_url("k".to_string(), server.uri());
        let stream = provider
            .stream_complete(stream_request("gemini-2.0-flash"))
            .await
            .unwrap();
        let chunks = collect(stream).await;

        assert_eq!(chunks.len(), 2);
        assert_eq!(content(&chunks), "Hi");
        let usage = single_trailing_usage(&chunks);
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens
            ),
            (7, 1, 8)
        );
        assert!(usage.prompt_tokens_details.is_none());
        assert!(usage.completion_tokens_details.is_none());
    }

    mod embeddings {
        use super::super::GeminiProvider;
        use crate::{EmbeddingInput, EmbeddingRequest, ModelProvider};
        use lr_types::AppError;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, ResponseTemplate};

        fn request(input: EmbeddingInput) -> EmbeddingRequest {
            EmbeddingRequest {
                model: "text-embedding-004".into(),
                input,
                encoding_format: None,
                dimensions: None,
                user: None,
            }
        }

        /// Answers each batch request with one vector per text, `[n]` where
        /// `n` is the number in the text, so order can be checked.
        fn echo_batch(req: &Request) -> ResponseTemplate {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            let embeddings: Vec<_> = body["requests"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    assert_eq!(r["model"], "models/text-embedding-004");
                    let text = r["content"]["parts"][0]["text"].as_str().unwrap();
                    let n: f64 = text.trim_start_matches("text ").parse().unwrap();
                    serde_json::json!({ "values": [n] })
                })
                .collect();
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "embeddings": embeddings }))
        }

        #[tokio::test]
        async fn several_inputs_use_batch_embed_contents_in_chunks_of_100() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/models/text-embedding-004:batchEmbedContents"))
                .respond_with(echo_batch)
                .expect(2)
                .mount(&server)
                .await;
            let provider = GeminiProvider::with_base_url("k".into(), server.uri());

            let texts: Vec<String> = (0..150).map(|i| format!("text {i}")).collect();
            let response = provider
                .embed(request(EmbeddingInput::Multiple(texts)))
                .await
                .unwrap();

            assert_eq!(response.data.len(), 150);
            for (i, embedding) in response.data.iter().enumerate() {
                assert_eq!(embedding.index, i);
                assert_eq!(embedding.embedding.as_deref(), Some(&[i as f32][..]));
            }
            let batches = server.received_requests().await.unwrap();
            let sizes: Vec<usize> = batches
                .iter()
                .map(|r| {
                    let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
                    body["requests"].as_array().unwrap().len()
                })
                .collect();
            assert_eq!(sizes, vec![100, 50]);
            assert!(response.usage.prompt_tokens >= 150);
        }

        #[tokio::test]
        async fn a_single_input_uses_embed_content() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/models/text-embedding-004:embedContent"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({ "embedding": { "values": [0.5, 1.0] } }),
                    ),
                )
                .expect(1)
                .mount(&server)
                .await;
            let provider = GeminiProvider::with_base_url("k".into(), server.uri());

            let response = provider
                .embed(request(EmbeddingInput::Single("hello".into())))
                .await
                .unwrap();

            assert_eq!(response.data.len(), 1);
            assert_eq!(response.data[0].embedding.as_deref(), Some(&[0.5, 1.0][..]));
        }

        #[tokio::test]
        async fn a_short_batch_answer_is_an_error() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/models/text-embedding-004:batchEmbedContents"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "embeddings": [{ "values": [1.0] }] })),
                )
                .mount(&server)
                .await;
            let provider = GeminiProvider::with_base_url("k".into(), server.uri());

            let err = provider
                .embed(request(EmbeddingInput::Multiple(vec![
                    "text 1".into(),
                    "text 2".into(),
                ])))
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("1 embeddings for 2 inputs"),
                "{err}"
            );
        }

        #[tokio::test]
        async fn empty_and_pre_tokenized_inputs_are_refused() {
            let provider = GeminiProvider::with_base_url("k".into(), "http://127.0.0.1:9".into());
            assert!(provider
                .embed(request(EmbeddingInput::Multiple(vec![])))
                .await
                .is_err());
            // The client's to change, not a failure of the provider.
            assert!(matches!(
                provider
                    .embed(request(EmbeddingInput::Tokens(vec![vec![1, 2]])))
                    .await,
                Err(AppError::InvalidParams(_))
            ));
        }
    }
}
