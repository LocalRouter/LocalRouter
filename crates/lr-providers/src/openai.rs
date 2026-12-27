//! OpenAI provider implementation

use super::{
    Capability, ChatMessage, ChunkChoice, ChunkDelta, CompletionChoice, CompletionChunk,
    CompletionRequest, CompletionResponse, HealthStatus, ModelInfo, ModelProvider, PricingInfo,
    ProviderHealth, SupportLevel, TokenUsage,
};
use crate::oauth::OAuthTokenSource;
use crate::openai_compatible::stream_usage;
use async_trait::async_trait;
use chrono::Utc;
use futures::stream::{Stream, StreamExt};
use lr_api_keys::{keychain_trait::KeychainStorage, CachedKeychain};
use lr_types::{AppError, AppResult};
use reqwest_middleware::ClientWithMiddleware;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, info};

const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
/// ChatGPT Plus/Pro OAuth tokens (from the codex_cli flow) are scoped to
/// `chatgpt.com/backend-api/codex/*`, not `api.openai.com/v1/*`. Calling
/// `api.openai.com/v1/models` with those tokens returns 403. Verified
/// against openai/codex: `backend-client/src/client.rs` uses
/// `https://chatgpt.com/backend-api` as its base.
const CHATGPT_BACKEND_API_BASE: &str = "https://chatgpt.com/backend-api/codex";
const OAUTH_KEYCHAIN_SERVICE: &str = crate::oauth::openai_codex::KEYCHAIN_SERVICE;
const OAUTH_PROVIDER_ID: &str = crate::oauth::openai_codex::PROVIDER_ID;

/// How this provider instance authenticates.
///
/// OAuth credentials are resolved per request rather than snapshotted at
/// construction: the provider instance lives in the registry for the whole
/// process, while a ChatGPT Plus/Pro access token expires within the hour and
/// changes again whenever the user reconnects.
enum ProviderAuth {
    ApiKey(String),
    OAuth(Arc<OAuthTokenSource>),
}

impl ProviderAuth {
    async fn token(&self) -> AppResult<String> {
        match self {
            Self::ApiKey(key) => Ok(key.clone()),
            Self::OAuth(source) => source.access_token().await,
        }
    }

    /// A token to retry with after the upstream rejected `rejected` with a
    /// 401, or `None` when this instance has nothing better to offer.
    async fn token_after_unauthorized(&self, rejected: &str) -> Option<String> {
        match self {
            Self::ApiKey(_) => None,
            Self::OAuth(source) => source.refresh_after_unauthorized(rejected).await.ok(),
        }
    }
}

/// OpenAI provider implementation
pub struct OpenAIProvider {
    auth: ProviderAuth,
    client: ClientWithMiddleware,
    base_url: String,
}

impl OpenAIProvider {
    /// Create a new OpenAI provider with the given API key
    pub fn new(api_key: String) -> Self {
        Self {
            auth: ProviderAuth::ApiKey(api_key),
            client: crate::http_client::default_client(),
            base_url: OPENAI_API_BASE.to_string(),
        }
    }

    /// Create a new OpenAI provider with a custom base URL (for testing)
    pub fn with_base_url(api_key: String, base_url: String) -> AppResult<Self> {
        Ok(Self {
            auth: ProviderAuth::ApiKey(api_key),
            client: crate::http_client::default_client(),
            base_url,
        })
    }

    /// Create a new OpenAI provider from stored API key
    ///
    /// # Arguments
    /// * `provider_name` - The provider name used to store the key (defaults to "openai")
    ///
    /// # Returns
    /// * `Ok(Self)` if key exists and provider created successfully
    /// * `Err(AppError)` if key doesn't exist or keyring access fails
    pub fn from_stored_key(provider_name: Option<&str>) -> AppResult<Self> {
        let name = provider_name.unwrap_or("openai");
        let api_key = super::key_storage::get_provider_key(name)?.ok_or_else(|| {
            AppError::Provider(format!("No API key found for provider '{}'", name))
        })?;
        Ok(Self::new(api_key))
    }

    /// Create a new OpenAI provider from OAuth tokens or API key (OAuth-first)
    ///
    /// This method checks for OAuth tokens first, and falls back to API key if:
    /// - No OAuth tokens are stored
    /// - OAuth tokens are expired and cannot be refreshed
    ///
    /// # Arguments
    /// * `provider_name` - The provider name used to store the API key (defaults to "openai")
    ///
    /// # Returns
    /// * `Ok(Self)` if either OAuth tokens or API key are available
    /// * `Err(AppError)` if neither OAuth nor API key authentication is available
    pub fn from_oauth_or_key(provider_name: Option<&str>) -> AppResult<Self> {
        // Try OAuth first.
        //
        // ChatGPT Plus/Pro OAuth tokens can't call `api.openai.com/v1/*`
        // (returns 403) — they're only valid against the `chatgpt.com`
        // backend. Route OAuth-based instances there so health checks,
        // model listings, and eventually completions authenticate
        // successfully.
        //
        // Only the *presence* of credentials is decided here; the token
        // itself is read per request from the shared token source, which
        // refreshes it and picks up reconnects.
        if Self::has_oauth_credentials() {
            if let Some(source) = crate::oauth::token_source(OAUTH_PROVIDER_ID) {
                info!("Using OAuth credentials for OpenAI provider");
                debug!("Resolving OAuth access tokens for openai-codex per request");
                return Ok(Self {
                    auth: ProviderAuth::OAuth(source),
                    client: crate::http_client::default_client(),
                    base_url: CHATGPT_BACKEND_API_BASE.to_string(),
                });
            }
        }

        // Fall back to API key
        debug!("No OAuth credentials found, falling back to API key for OpenAI");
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

    /// True when this instance talks to the ChatGPT Plus/Pro backend
    /// (via the codex_cli OAuth) rather than the public platform API.
    ///
    /// Subscription credentials imply that backend — they are rejected by
    /// `api.openai.com` — so an OAuth-backed instance counts regardless of the
    /// base URL it was pointed at.
    fn is_chatgpt_backend(&self) -> bool {
        matches!(self.auth, ProviderAuth::OAuth(_))
            || self.base_url.starts_with(CHATGPT_BACKEND_API_BASE)
    }

    /// Fallback model list for ChatGPT Plus/Pro subscriptions when the
    /// remote `/models` catalog can't be reached. The ids match the
    /// visible set codex-rs bundles as its offline catalog
    /// (`models-manager/models.json`, `visibility: "list"`). The older
    /// entries that were here — `gpt-5-codex`, `gpt-4o`, `gpt-4o-mini`,
    /// `o1`, `o1-mini` — are *not* dispatchable via the ChatGPT-account
    /// Codex backend; calling them returns 400 "not supported when
    /// using Codex with a ChatGPT account".
    ///
    /// Model metadata (context window, capabilities) is resolved via
    /// `lr-catalog` so this fallback stays in sync with the embedded
    /// models.dev snapshot rather than carrying its own copy.
    fn chatgpt_plus_fallback_models() -> Vec<ModelInfo> {
        // Mirrors codex-rs `models-manager/models.json` — the entries it
        // marks `visibility: "list"` — newest-first so the picker defaults
        // to the latest frontier model. Keep in sync with that upstream
        // file; see AGENTS.md "Updating the Model Catalog". Each tuple is
        // (id, display name, context window) copied verbatim from that
        // source; the 5.6 models ship a larger 372k window than the 272k
        // older ones.
        //
        // These are the ChatGPT-Codex-*backend* variants, so codex's context
        // windows are authoritative — deliberately NOT resolved via
        // lr-catalog/models.dev, whose identically-named public-API models
        // advertise a much larger window (e.g. 1.05M) that the Codex backend
        // does not honor. Every list-visible codex model accepts image input.
        let models = [
            ("gpt-5.6-sol", "GPT-5.6-Sol", 372_000),
            ("gpt-5.6-terra", "GPT-5.6-Terra", 372_000),
            ("gpt-5.6-luna", "GPT-5.6-Luna", 372_000),
            ("gpt-5.5", "GPT-5.5", 272_000),
            ("gpt-5.4", "GPT-5.4", 272_000),
            ("gpt-5.4-mini", "GPT-5.4-Mini", 272_000),
            ("gpt-5.2", "GPT-5.2", 272_000),
        ];
        models
            .iter()
            .map(|(id, name, ctx)| ModelInfo {
                id: (*id).to_string(),
                name: (*name).to_string(),
                provider: "openai".to_string(),
                parameter_count: None,
                context_window: *ctx,
                supports_streaming: true,
                capabilities: vec![
                    Capability::Chat,
                    Capability::FunctionCalling,
                    Capability::Vision,
                ],
                detailed_capabilities: None,
            })
            .collect()
    }

    /// Hit the Codex backend `/models` catalog (the same one the
    /// official `codex-rs` CLI fetches) and map visible entries to our
    /// `ModelInfo`. Returns `None` on any failure so the caller can
    /// fall back to the bundled list.
    async fn fetch_chatgpt_plus_models(&self) -> Option<Vec<ModelInfo>> {
        let token = self.auth.token().await.ok()?;
        let response = match self.get_chatgpt_models(&token).await? {
            // The catalog is often the first call made after a token goes
            // stale — refresh and try once more before falling back.
            response if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
                let token = self.auth.token_after_unauthorized(&token).await?;
                self.get_chatgpt_models(&token).await?
            }
            response => response,
        };

        if !response.status().is_success() {
            debug!(
                "ChatGPT backend /models returned {}; using fallback list",
                response.status()
            );
            return None;
        }

        let body: ChatGptModelsResponse = response.json().await.ok()?;
        let mut models: Vec<ModelInfo> = body
            .models
            .into_iter()
            .filter(|m| m.visibility.as_deref().map(|v| v == "list").unwrap_or(true))
            .map(|m| {
                let has_image = m
                    .input_modalities
                    .as_ref()
                    .map(|mods| mods.iter().any(|s| s == "image"))
                    .unwrap_or(false);
                let mut caps = vec![Capability::Chat, Capability::FunctionCalling];
                if has_image {
                    caps.push(Capability::Vision);
                }
                ModelInfo {
                    id: m.slug.clone(),
                    name: m.display_name.unwrap_or(m.slug),
                    provider: "openai".to_string(),
                    parameter_count: None,
                    context_window: m.context_window.unwrap_or(272_000),
                    supports_streaming: true,
                    capabilities: caps,
                    detailed_capabilities: None,
                }
            })
            .collect();

        if models.is_empty() {
            return None;
        }
        models.sort_by(|a, b| a.id.cmp(&b.id));
        Some(models)
    }

    /// One GET of the Codex backend catalog with the given access token.
    async fn get_chatgpt_models(&self, access_token: &str) -> Option<reqwest::Response> {
        self.client
            .get(format!("{}/models", self.base_url))
            .bearer_auth(access_token)
            .header("OpenAI-Beta", "responses=v1")
            .send()
            .await
            .ok()
    }

    /// Get pricing information for known OpenAI models
    fn get_model_pricing(model: &str) -> Option<PricingInfo> {
        // Pricing information as of January 2025
        // Source: https://openai.com/api/pricing/
        match model {
            // GPT-4 Turbo models
            "gpt-4-turbo" | "gpt-4-turbo-2024-04-09" => Some(PricingInfo {
                input_cost_per_1k: 0.01,
                output_cost_per_1k: 0.03,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            "gpt-4-turbo-preview" | "gpt-4-0125-preview" | "gpt-4-1106-preview" => {
                Some(PricingInfo {
                    input_cost_per_1k: 0.01,
                    output_cost_per_1k: 0.03,
                    reasoning_cost_per_1k: None,
                    cache_read_cost_per_1k: None,
                    cache_write_cost_per_1k: None,
                    currency: "USD".to_string(),
                })
            }
            // GPT-4 models
            "gpt-4" | "gpt-4-0613" => Some(PricingInfo {
                input_cost_per_1k: 0.03,
                output_cost_per_1k: 0.06,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            "gpt-4-32k" | "gpt-4-32k-0613" => Some(PricingInfo {
                input_cost_per_1k: 0.06,
                output_cost_per_1k: 0.12,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            // GPT-3.5 Turbo models
            "gpt-3.5-turbo" | "gpt-3.5-turbo-0125" | "gpt-3.5-turbo-1106" => Some(PricingInfo {
                input_cost_per_1k: 0.0005,
                output_cost_per_1k: 0.0015,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            "gpt-3.5-turbo-instruct" => Some(PricingInfo {
                input_cost_per_1k: 0.0015,
                output_cost_per_1k: 0.002,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            // GPT-4o models (newest)
            "gpt-4o" | "gpt-4o-2024-11-20" | "gpt-4o-2024-08-06" | "gpt-4o-2024-05-13" => {
                Some(PricingInfo {
                    input_cost_per_1k: 0.0025,
                    output_cost_per_1k: 0.01,
                    reasoning_cost_per_1k: None,
                    cache_read_cost_per_1k: None,
                    cache_write_cost_per_1k: None,
                    currency: "USD".to_string(),
                })
            }
            "gpt-4o-mini" | "gpt-4o-mini-2024-07-18" => Some(PricingInfo {
                input_cost_per_1k: 0.00015,
                output_cost_per_1k: 0.0006,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            // o1 models (reasoning models)
            "o1-preview" | "o1-preview-2024-09-12" => Some(PricingInfo {
                input_cost_per_1k: 0.015,
                output_cost_per_1k: 0.06,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            "o1-mini" | "o1-mini-2024-09-12" => Some(PricingInfo {
                input_cost_per_1k: 0.003,
                output_cost_per_1k: 0.012,
                reasoning_cost_per_1k: None,
                cache_read_cost_per_1k: None,
                cache_write_cost_per_1k: None,
                currency: "USD".to_string(),
            }),
            _ => {
                // Try stripping date suffix (-YYYY-MM-DD) and retrying
                let bytes = model.as_bytes();
                if bytes.len() > 11 {
                    let s = bytes.len() - 11;
                    if bytes[s] == b'-'
                        && bytes[s + 1..s + 5].iter().all(u8::is_ascii_digit)
                        && bytes[s + 5] == b'-'
                        && bytes[s + 6..s + 8].iter().all(u8::is_ascii_digit)
                        && bytes[s + 8] == b'-'
                        && bytes[s + 9..s + 11].iter().all(u8::is_ascii_digit)
                    {
                        return Self::get_model_pricing(&model[..s]);
                    }
                }
                None
            }
        }
    }

    /// Build authorization header
    async fn auth_header(&self) -> AppResult<String> {
        Ok(format!("Bearer {}", self.auth.token().await?))
    }
}

// OpenAI API response types

// `object`/`created`/`owned_by` are never read but are required fields of
// the API response, so they stay part of the deserialized shape.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct OpenAIModel {
    id: String,
    object: String,
    created: i64,
    owned_by: String,
}

#[derive(Debug, Deserialize)]
struct OpenAIModelsResponse {
    data: Vec<OpenAIModel>,
}

/// Subset of the codex-rs `ModelsResponse` we care about (slug +
/// surfacing hints). Fields not listed are ignored; the upstream
/// catalog adds metadata frequently so we deliberately avoid a strict
/// schema here.
#[derive(Debug, Deserialize)]
struct ChatGptModelsResponse {
    models: Vec<ChatGptModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ChatGptModelEntry {
    slug: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    context_window: Option<u32>,
    #[serde(default)]
    input_modalities: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
struct OpenAIChatRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_key: Option<String>,
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    /// The older `max_tokens` is refused by OpenAI's reasoning models; this
    /// name is taken for every model.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Vec<String>>,
    #[serde(default)]
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<super::Tool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<super::ToolChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<super::ResponseFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logprobs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_logprobs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    n: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logit_bias: Option<std::collections::HashMap<String, f32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    store: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<std::collections::HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modalities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prediction: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAIChatResponse {
    id: String,
    object: String,
    created: i64,
    model: String,
    choices: Vec<OpenAIChoice>,
    usage: OpenAIUsage,
    #[serde(default)]
    system_fingerprint: Option<String>,
    #[serde(default)]
    service_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAIChoice {
    index: u32,
    message: ChatMessage,
    finish_reason: Option<String>,
    logprobs: Option<super::Logprobs>,
}

type OpenAIUsage = TokenUsage;

#[derive(Debug, Deserialize)]
struct OpenAIStreamChunk {
    id: String,
    object: String,
    created: i64,
    model: String,
    choices: Vec<OpenAIStreamChoice>,
    /// Present (non-null) only on the usage chunk requested through
    /// `stream_options.include_usage`.
    #[serde(default)]
    usage: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct OpenAIStreamChoice {
    index: u32,
    delta: OpenAIDelta,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAIDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<super::ToolCallDelta>>,
    /// Reasoning/thinking content from reasoning models (o1, o3, DeepSeek-R1, etc.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
}

// OpenAI Embeddings API types
#[derive(Debug, Serialize)]
struct OpenAIEmbeddingRequest {
    model: String,
    input: OpenAIEmbeddingInput,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding_format: Option<super::EncodingFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum OpenAIEmbeddingInput {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct OpenAIEmbeddingResponse {
    object: String,
    data: Vec<OpenAIEmbedding>,
    model: String,
    usage: OpenAIEmbeddingUsage,
}

#[derive(Debug, Deserialize)]
struct OpenAIEmbedding {
    object: String,
    embedding: Vec<f32>,
    index: usize,
}

#[derive(Debug, Deserialize)]
struct OpenAIEmbeddingUsage {
    prompt_tokens: u32,
    total_tokens: u32,
}

/// Determine MIME type for an audio file based on its extension.
fn audio_mime_type(file_name: &str) -> String {
    let ext = file_name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "mp3" => "audio/mpeg",
        "mp4" | "m4a" => "audio/mp4",
        "mpeg" => "audio/mpeg",
        "mpga" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "webm" => "audio/webm",
        "flac" => "audio/flac",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// What a listed model does, by its name: OpenAI's list says nothing else.
/// Empty for a family not known here, which the router takes as "try it".
fn model_capabilities(id: &str) -> Vec<Capability> {
    let numbered = |prefix: &str| {
        id.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    if id.contains("embedding") {
        return vec![Capability::Embedding];
    }
    if id.starts_with("whisper-") || id.contains("-transcribe") {
        return vec![Capability::Audio];
    }
    if id.starts_with("tts-") || id.contains("-tts") {
        return vec![Capability::TextToSpeech];
    }
    if ["dall-e-", "gpt-image-", "chatgpt-image-"]
        .iter()
        .any(|family| id.starts_with(family))
    {
        return vec![Capability::ImageGeneration];
    }
    let chats = numbered("o")
        || id.starts_with("gpt-")
        || id.starts_with("chatgpt-")
        || id.starts_with("text-");
    // Realtime models answer only in realtime sessions.
    if !chats || id.contains("realtime") {
        return Vec::new();
    }
    let mut capabilities = vec![Capability::Chat, Capability::Completion];
    if id == "gpt-6-luna" {
        capabilities.extend([Capability::Decision, Capability::Vision]);
    }
    if !id.starts_with("o1-mini") && !id.starts_with("o1-preview") {
        capabilities.push(Capability::FunctionCalling);
    }
    if id.contains("vision") || id.starts_with("gpt-4o") {
        capabilities.push(Capability::Vision);
    }
    capabilities
}

/// The entry for a model in OpenAI's list, or `None` for a moderation model:
/// Safety uses those, and no endpoint here answers with them.
fn listed_model(id: String) -> Option<ModelInfo> {
    if id.contains("moderation") {
        return None;
    }
    let capabilities = model_capabilities(&id);
    let chats = capabilities.contains(&Capability::Chat);
    let context_window = if !chats {
        0
    } else if let Some(model) =
        lr_catalog::find_model("openai", &id).filter(|m| m.id.rsplit('/').next() == Some(&id))
    {
        model.context_length
    } else if id.contains("32k") {
        32768
    } else if id.contains("turbo") {
        16384
    } else if id.starts_with("gpt-4o") || id.starts_with("chatgpt-4o") || id.starts_with("o1-") {
        128000
    } else if id.starts_with('o') {
        200000
    } else if id.starts_with("gpt-4") {
        8192
    } else {
        4096
    };
    // Estimates.
    let parameter_count = if !chats {
        None
    } else if id.starts_with("gpt-4") {
        Some(1_760_000_000_000)
    } else if id.starts_with("gpt-3.5") {
        Some(175_000_000_000)
    } else {
        None
    };
    Some(ModelInfo {
        name: id.clone(),
        id,
        provider: "openai".to_string(),
        parameter_count,
        context_window,
        supports_streaming: chats || capabilities.contains(&Capability::TextToSpeech),
        capabilities,
        detailed_capabilities: None,
    })
}

#[async_trait]
impl ModelProvider for OpenAIProvider {
    fn native_batch_kind(&self) -> Option<crate::batches::NativeBatchKind> {
        (matches!(self.auth, ProviderAuth::ApiKey(_)) && !self.is_chatgpt_backend())
            .then_some(crate::batches::NativeBatchKind::Openai)
    }
    fn realtime_transport(&self) -> AppResult<Option<crate::realtime::RealtimeTransport>> {
        if self.is_chatgpt_backend() {
            return Ok(None);
        }
        match &self.auth {
            ProviderAuth::ApiKey(key) => {
                let mut headers = reqwest::header::HeaderMap::new();
                headers.insert(
                    reqwest::header::AUTHORIZATION,
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")).map_err(
                        |_| AppError::Config("Invalid realtime API credential header".into()),
                    )?,
                );
                crate::realtime::RealtimeTransport::new(&self.base_url, headers).map(Some)
            }
            ProviderAuth::OAuth(_) => Ok(None),
        }
    }
    fn video_transport(&self) -> AppResult<Option<crate::videos::VideoTransport>> {
        if self.is_chatgpt_backend() {
            return Ok(None);
        }
        match &self.auth {
            ProviderAuth::ApiKey(key) => {
                let mut headers = reqwest::header::HeaderMap::new();
                headers.insert(
                    reqwest::header::AUTHORIZATION,
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")).map_err(
                        |_| AppError::Config("Invalid video API credential header".into()),
                    )?,
                );
                crate::videos::VideoTransport::new(
                    &self.base_url,
                    headers,
                    crate::videos::VideoProtocol::Openai,
                )
                .map(Some)
            }
            ProviderAuth::OAuth(_) => Ok(None),
        }
    }
    fn native_batch_transport(&self) -> AppResult<Option<crate::batches::NativeBatchTransport>> {
        if self.is_chatgpt_backend() {
            return Ok(None);
        }
        match &self.auth {
            ProviderAuth::ApiKey(key) => {
                crate::batches::NativeBatchTransport::openai(&self.base_url, key).map(Some)
            }
            ProviderAuth::OAuth(_) => Ok(None),
        }
    }

    fn supports_systemone(&self) -> bool {
        matches!(self.auth, ProviderAuth::ApiKey(_))
    }

    fn supports_decisions(&self) -> bool {
        self.supports_systemone()
    }

    async fn supports_systemone_model(&self, model: &str) -> bool {
        // Decisions currently supports gpt-6-luna on the public API. Codex
        // subscription credentials have no access to this endpoint.
        self.supports_decisions() && model == "gpt-6-luna"
    }

    async fn systemone(
        &self,
        mut request: crate::SystemOneRequest,
    ) -> AppResult<crate::SystemOneResponse> {
        use crate::systemone::decisions::{DecisionRequest, DecisionResponse};
        if !self.supports_decisions() {
            return Err(AppError::InvalidParams(
                "Decisions requires an OpenAI API key".into(),
            ));
        }
        request.model.get_or_insert_with(|| "gpt-6-luna".into());
        let decision =
            DecisionRequest::from_systemone(&request).map_err(AppError::InvalidParams)?;
        decision.validate().map_err(AppError::InvalidParams)?;
        let response = self
            .client
            .post(format!("{}/decisions", self.base_url.trim_end_matches('/')))
            .bearer_auth(self.auth.token().await?)
            .json(&decision)
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("Decisions connection failed: {e}")))?;
        let status = response.status().as_u16();
        let request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = response
            .text()
            .await
            .map_err(|e| AppError::Provider(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(crate::systemone::provider::map_systemone_error(
                status, text,
            ));
        }
        let wire: DecisionResponse = serde_json::from_str(&text)
            .map_err(|e| AppError::Provider(format!("Invalid Decisions response: {e}")))?;
        let mut result = wire.into_systemone(&request).map_err(AppError::Provider)?;
        result.request_id = request_id;
        Ok(result)
    }

    fn upstream_api(&self) -> lr_types::LlmApi {
        // The ChatGPT Plus/Pro backend only speaks the Responses API.
        if self.is_chatgpt_backend() {
            lr_types::LlmApi::Responses
        } else {
            lr_types::LlmApi::ChatCompletions
        }
    }

    /// The ChatGPT backend bills the subscription of the signed-in ChatGPT
    /// account (told apart by the token's account id, so it lines up with
    /// Codex signed in to the same account); anything else (e.g. a ChatGPT
    /// Plus/Pro instance that fell back to an API key) the API.
    fn usage_account(&self) -> Option<lr_usage::AccountRef> {
        if !self.is_chatgpt_backend() {
            return Some(lr_usage::AccountRef::api("openai"));
        }
        let token = match &self.auth {
            ProviderAuth::OAuth(source) => source.cached_access_token(),
            ProviderAuth::ApiKey(token) => Some(token.clone()),
        };
        Some(match token {
            Some(token) => lr_usage::classify::chatgpt_account_for_token(&token),
            None => lr_usage::AccountRef::chatgpt(None),
        })
    }

    fn supports_prompt_cache_key(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "openai"
    }

    async fn health_check(&self) -> ProviderHealth {
        let start = Instant::now();

        // The ChatGPT backend-api doesn't expose a cheap GET endpoint we
        // can probe for health without consuming quota. Resolving the OAuth
        // token is the meaningful check instead: it refreshes the token when
        // it is due and fails when the session needs a reconnect. The rest of
        // the signal comes from actual requests.
        if self.is_chatgpt_backend() {
            return match self.auth.token().await {
                Ok(_) => ProviderHealth {
                    status: HealthStatus::Healthy,
                    latency_ms: Some(start.elapsed().as_millis() as u64),
                    last_checked: Utc::now(),
                    error_message: None,
                },
                Err(e) => ProviderHealth {
                    status: HealthStatus::Unhealthy,
                    latency_ms: None,
                    last_checked: Utc::now(),
                    error_message: Some(e.to_string()),
                },
            };
        }

        let auth_header = match self.auth_header().await {
            Ok(header) => header,
            Err(e) => {
                return ProviderHealth {
                    status: HealthStatus::Unhealthy,
                    latency_ms: None,
                    last_checked: Utc::now(),
                    error_message: Some(e.to_string()),
                }
            }
        };

        // Use /v1/models endpoint for health check
        let result = self
            .client
            .get(format!("{}/models", self.base_url))
            .header("Authorization", auth_header)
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
                error_message: Some(format!("Connection failed: {}", e)),
            },
        }
    }

    async fn list_models(&self) -> AppResult<Vec<ModelInfo>> {
        // ChatGPT Plus/Pro OAuth tokens can't call `/v1/models`. The
        // `chatgpt.com/backend-api/codex/models` catalog is what
        // codex-rs itself fetches, so try that first and fall back to
        // the bundled list on any error.
        if self.is_chatgpt_backend() {
            if let Some(models) = self.fetch_chatgpt_plus_models().await {
                return Ok(models);
            }
            return Ok(Self::chatgpt_plus_fallback_models());
        }

        let response = self
            .client
            .get(format!("{}/models", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .send()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to fetch models: {}", e)))?;

        if !response.status().is_success() {
            return Err(AppError::Provider(format!(
                "API returned status: {}",
                response.status()
            )));
        }

        let models_response: OpenAIModelsResponse = response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse models response: {}", e)))?;

        Ok(models_response
            .data
            .into_iter()
            .filter_map(|model| listed_model(model.id))
            .collect())
    }

    async fn get_pricing(&self, model: &str) -> AppResult<PricingInfo> {
        // Strip any "<provider>/" prefix — the model field on a
        // CompletionResponse can come back as "ChatGPT Plus/gpt-5.4"
        // when the request used a provider-qualified model id, but
        // the catalog and fallback tables only know bare model ids
        // ("gpt-5.4"). Without this, every ChatGPT Plus turn would
        // log a "not found in catalog" warning and zero out cost.
        let model_id = model.rsplit_once('/').map(|(_, m)| m).unwrap_or(model);

        // Try catalog first (embedded OpenRouter data)
        if let Some(catalog_model) = lr_catalog::find_model("openai", model_id) {
            tracing::debug!("Using catalog pricing for OpenAI model: {}", model_id);
            return Ok(PricingInfo {
                input_cost_per_1k: catalog_model.pricing.prompt_cost_per_1k(),
                output_cost_per_1k: catalog_model.pricing.completion_cost_per_1k(),
                reasoning_cost_per_1k: catalog_model.pricing.reasoning_cost_per_1k(),
                cache_read_cost_per_1k: catalog_model.pricing.cache_read_cost_per_1k(),
                cache_write_cost_per_1k: catalog_model.pricing.cache_write_cost_per_1k(),
                currency: catalog_model.pricing.currency.to_string(),
            });
        }

        // Fallback to hardcoded pricing (for models not in catalog)
        if let Some(pricing) = Self::get_model_pricing(model_id) {
            tracing::debug!("Using fallback pricing for OpenAI model: {}", model_id);
            return Ok(pricing);
        }

        // Log unmapped models
        tracing::warn!(
            "Model '{}' not found in catalog or fallback pricing (provider: openai)",
            model_id
        );

        Err(AppError::Provider(format!(
            "Pricing information not available for model: {}",
            model_id
        )))
    }

    async fn complete(&self, request: CompletionRequest) -> AppResult<CompletionResponse> {
        // ChatGPT Plus/Pro OAuth tokens authorize only the `/responses`
        // endpoint on `chatgpt.com/backend-api/codex` — not
        // `/chat/completions`. Translate the request through the
        // Responses API module so subscription users actually get a
        // reply (rather than the 404 they'd get against /chat/completions).
        if self.is_chatgpt_backend() {
            let req = crate::openai_responses::translate_completion_request(&request, false);
            let token = self.auth.token().await?;
            let result = crate::openai_responses::create_response(
                &self.client,
                &self.base_url,
                &token,
                self.name(),
                req.clone(),
            )
            .await;

            let Err(AppError::Unauthorized) = result else {
                return result;
            };

            // The token died between resolving it and using it, or was
            // replaced by a reconnect. Get a live one and try once more.
            let token = self
                .auth
                .token_after_unauthorized(&token)
                .await
                .ok_or(AppError::Unauthorized)?;
            return crate::openai_responses::create_response(
                &self.client,
                &self.base_url,
                &token,
                self.name(),
                req,
            )
            .await;
        }

        let openai_request = OpenAIChatRequest {
            prompt_cache_key: crate::session::cache_key(&request),
            model: request.model.clone(),
            messages: request.messages.clone(),
            temperature: request.temperature,
            max_completion_tokens: request.max_tokens,
            top_p: request.top_p,
            frequency_penalty: request.frequency_penalty,
            presence_penalty: request.presence_penalty,
            stop: request.stop,
            stream: false,
            tools: request.tools,
            tool_choice: request.tool_choice,
            response_format: request.response_format,
            logprobs: request.logprobs,
            top_logprobs: request.top_logprobs,
            n: request.n,
            logit_bias: request.logit_bias,
            parallel_tool_calls: request.parallel_tool_calls,
            service_tier: request.service_tier,
            store: request.store,
            metadata: stored_completion_metadata(request.store, request.metadata),
            modalities: request.modalities,
            audio: request.audio,
            prediction: request.prediction,
            reasoning_effort: request.reasoning_effort,
        };

        let response = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .header("Content-Type", "application/json")
            .json(&openai_request)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Request failed", e))?;

        let status = response.status();
        if !status.is_success() {
            return Err(crate::http_client::response_error(response).await);
        }

        let openai_response: OpenAIChatResponse = response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse response: {}", e)))?;

        Ok(CompletionResponse {
            id: openai_response.id,
            object: openai_response.object,
            created: openai_response.created,
            model: openai_response.model,
            provider: self.name().to_string(),
            choices: openai_response
                .choices
                .into_iter()
                .map(|choice| CompletionChoice {
                    index: choice.index,
                    message: choice.message,
                    finish_reason: choice.finish_reason,
                    logprobs: choice.logprobs,
                })
                .collect(),
            usage: openai_response.usage,
            system_fingerprint: openai_response.system_fingerprint,
            service_tier: openai_response.service_tier,
            extensions: None,
            routellm_win_rate: None,
            request_usage_entries: None,
        })
    }

    async fn stream_complete(
        &self,
        request: CompletionRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<CompletionChunk>> + Send>>> {
        // Same routing as `complete` above — ChatGPT Plus tokens go
        // through `/responses`; everything else uses /chat/completions.
        if self.is_chatgpt_backend() {
            let model = request.model.clone();
            let mut req = crate::openai_responses::translate_completion_request(&request, false);
            req.stream = true;
            let token = self.auth.token().await?;
            let result = crate::openai_responses::stream_response(
                &self.client,
                &self.base_url,
                &token,
                self.name(),
                model.clone(),
                req.clone(),
            )
            .await;

            let Err(AppError::Unauthorized) = result else {
                return result;
            };

            // Nothing has been streamed to the caller yet (the 401 comes from
            // the response head), so retrying with a live token is safe.
            let token = self
                .auth
                .token_after_unauthorized(&token)
                .await
                .ok_or(AppError::Unauthorized)?;
            return crate::openai_responses::stream_response(
                &self.client,
                &self.base_url,
                &token,
                self.name(),
                model,
                req,
            )
            .await;
        }

        let openai_request = OpenAIChatRequest {
            prompt_cache_key: crate::session::cache_key(&request),
            model: request.model.clone(),
            messages: request.messages.clone(),
            temperature: request.temperature,
            max_completion_tokens: request.max_tokens,
            top_p: request.top_p,
            frequency_penalty: request.frequency_penalty,
            presence_penalty: request.presence_penalty,
            stop: request.stop,
            stream: true,
            tools: request.tools,
            tool_choice: request.tool_choice,
            response_format: request.response_format,
            logprobs: request.logprobs,
            top_logprobs: request.top_logprobs,
            n: request.n,
            logit_bias: request.logit_bias,
            parallel_tool_calls: request.parallel_tool_calls,
            service_tier: request.service_tier,
            store: request.store,
            metadata: stored_completion_metadata(request.store, request.metadata),
            modalities: request.modalities,
            audio: request.audio,
            prediction: request.prediction,
            reasoning_effort: request.reasoning_effort,
        };

        let response = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .header("Content-Type", "application/json")
            .json(&stream_usage::streaming_body(&openai_request, "openai")?)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Request failed", e))?;

        let status = response.status();
        if !status.is_success() {
            return Err(crate::http_client::response_error(response).await);
        }

        // Parse SSE (Server-Sent Events) stream with proper line buffering
        let stream = crate::sse_lines::line_batches(response.bytes_stream());

        let converted_stream = stream.flat_map(move |result| {
            let chunks: Vec<AppResult<CompletionChunk>> = match result {
                Ok(lines) => {
                    let mut chunks = Vec::new();

                    for line in lines {
                        if line.trim().is_empty() {
                            continue;
                        }

                        // Parse SSE format: "data: {...}"
                        if let Some(json_str) = line.strip_prefix("data: ") {
                            // Check for [DONE] marker
                            if json_str.trim() == "[DONE]" {
                                continue;
                            }

                            // Parse JSON chunk
                            match crate::http_client::stream_payload::<OpenAIStreamChunk>(json_str)
                            {
                                Ok(openai_chunk) => {
                                    // OpenAI sends delta chunks, not cumulative
                                    let chunk = CompletionChunk {
                                        id: openai_chunk.id,
                                        object: openai_chunk.object,
                                        created: openai_chunk.created,
                                        model: openai_chunk.model,
                                        choices: openai_chunk
                                            .choices
                                            .into_iter()
                                            .map(|choice| ChunkChoice {
                                                index: choice.index,
                                                delta: ChunkDelta {
                                                    annotations: None,
                                                    role: choice.delta.role,
                                                    content: choice.delta.content,
                                                    tool_calls: choice.delta.tool_calls,
                                                    reasoning_content: choice
                                                        .delta
                                                        .reasoning_content,
                                                },
                                                finish_reason: choice.finish_reason,
                                            })
                                            .collect(),
                                        extensions: None,
                                        usage: openai_chunk
                                            .usage
                                            .as_ref()
                                            .and_then(stream_usage::parse_openai_usage),
                                        provider: None,
                                    };
                                    chunks.push(Ok(chunk));
                                }
                                Err(e) => chunks.push(Err(e)),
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

    async fn embed(&self, request: super::EmbeddingRequest) -> AppResult<super::EmbeddingResponse> {
        // Convert our generic EmbeddingRequest to OpenAI-specific format
        let input = match request.input {
            super::EmbeddingInput::Single(text) => OpenAIEmbeddingInput::Single(text),
            super::EmbeddingInput::Multiple(texts) => OpenAIEmbeddingInput::Multiple(texts),
            super::EmbeddingInput::Tokens(_) => {
                return Err(AppError::Provider(
                    "OpenAI embeddings do not support pre-tokenized input".to_string(),
                ));
            }
        };

        let openai_request = OpenAIEmbeddingRequest {
            model: request.model.clone(),
            input,
            encoding_format: request.encoding_format,
            dimensions: request.dimensions,
            user: request.user,
        };

        let response = self
            .client
            .post(format!("{}/embeddings", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .header("Content-Type", "application/json")
            .json(&openai_request)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Request failed", e))?;

        let status = response.status();
        if !status.is_success() {
            return Err(crate::http_client::response_error(response).await);
        }

        let openai_response: OpenAIEmbeddingResponse = response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse response: {}", e)))?;

        // Convert OpenAI response to our generic format
        Ok(super::EmbeddingResponse {
            object: openai_response.object,
            data: openai_response
                .data
                .into_iter()
                .map(|emb| super::Embedding {
                    object: emb.object,
                    embedding: Some(emb.embedding),
                    index: emb.index,
                })
                .collect(),
            model: openai_response.model,
            usage: super::EmbeddingUsage {
                prompt_tokens: openai_response.usage.prompt_tokens,
                total_tokens: openai_response.usage.total_tokens,
            },
        })
    }

    async fn generate_image(
        &self,
        request: super::ImageGenerationRequest,
    ) -> AppResult<super::ImageGenerationResponse> {
        // Build the request body
        let mut body = serde_json::json!({
            "model": request.model,
            "prompt": request.prompt,
            "n": request.n.unwrap_or(1),
        });

        if let Some(size) = &request.size {
            body["size"] = serde_json::json!(size);
        }
        if let Some(quality) = &request.quality {
            body["quality"] = serde_json::json!(quality);
        }
        if let Some(style) = &request.style {
            body["style"] = serde_json::json!(style);
        }
        if let Some(response_format) = &request.response_format {
            body["response_format"] = serde_json::json!(response_format);
        }
        if let Some(user) = &request.user {
            body["user"] = serde_json::json!(user);
        }

        let response = self
            .client
            .post(format!("{}/images/generations", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Request failed", e))?;

        let status = response.status();
        if !status.is_success() {
            return Err(crate::http_client::response_error(response).await);
        }

        let openai_response: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to parse response: {}", e)))?;

        // Convert OpenAI response to our generic format
        let created = openai_response["created"]
            .as_i64()
            .unwrap_or_else(|| chrono::Utc::now().timestamp());

        let data: Vec<super::GeneratedImage> = openai_response["data"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .map(|item| super::GeneratedImage {
                url: item["url"].as_str().map(|s| s.to_string()),
                b64_json: item["b64_json"].as_str().map(|s| s.to_string()),
                revised_prompt: item["revised_prompt"].as_str().map(|s| s.to_string()),
            })
            .collect();

        Ok(super::ImageGenerationResponse { created, data })
    }

    async fn transcribe(
        &self,
        request: super::AudioTranscriptionRequest,
    ) -> AppResult<super::AudioTranscriptionResponse> {
        let mut form = reqwest::multipart::Form::new();

        // Add the audio file
        let mime_type = audio_mime_type(&request.file_name);
        let file_part = reqwest::multipart::Part::bytes(request.file)
            .file_name(request.file_name)
            .mime_str(&mime_type)
            .map_err(|e| AppError::Provider(format!("Failed to set MIME type: {}", e)))?;
        form = form.part("file", file_part);

        // Add required model field
        form = form.text("model", request.model);

        // Add optional fields
        if let Some(language) = request.language {
            form = form.text("language", language);
        }
        if let Some(prompt) = request.prompt {
            form = form.text("prompt", prompt);
        }
        if let Some(response_format) = &request.response_format {
            form = form.text("response_format", response_format.clone());
        }
        if let Some(temperature) = request.temperature {
            form = form.text("temperature", temperature.to_string());
        }
        if let Some(granularities) = request.timestamp_granularities {
            for granularity in granularities {
                form = form.text("timestamp_granularities[]", granularity);
            }
        }

        let response = self
            .client
            .post(format!("{}/audio/transcriptions", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .multipart(form)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Request failed", e))?;

        let status = response.status();
        if !status.is_success() {
            return Err(crate::http_client::response_error(response).await);
        }

        crate::transcripts::read(response, request.response_format.as_deref()).await
    }

    async fn translate_audio(
        &self,
        request: super::AudioTranslationRequest,
    ) -> AppResult<super::AudioTranslationResponse> {
        let mut form = reqwest::multipart::Form::new();

        // Add the audio file
        let mime_type = audio_mime_type(&request.file_name);
        let file_part = reqwest::multipart::Part::bytes(request.file)
            .file_name(request.file_name)
            .mime_str(&mime_type)
            .map_err(|e| AppError::Provider(format!("Failed to set MIME type: {}", e)))?;
        form = form.part("file", file_part);

        // Add required model field
        form = form.text("model", request.model);

        // Add optional fields (no language field — translation always outputs English)
        if let Some(prompt) = request.prompt {
            form = form.text("prompt", prompt);
        }
        if let Some(response_format) = &request.response_format {
            form = form.text("response_format", response_format.clone());
        }
        if let Some(temperature) = request.temperature {
            form = form.text("temperature", temperature.to_string());
        }

        let response = self
            .client
            .post(format!("{}/audio/translations", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .multipart(form)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Request failed", e))?;

        let status = response.status();
        if !status.is_success() {
            return Err(crate::http_client::response_error(response).await);
        }

        crate::transcripts::read(response, request.response_format.as_deref()).await
    }

    async fn speech(&self, request: super::SpeechRequest) -> AppResult<super::SpeechResponse> {
        let response = self
            .client
            .post(format!("{}/audio/speech", self.base_url))
            .header("Authorization", self.auth_header().await?)
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .map_err(|e| crate::http_client::transport_error("Request failed", e))?;

        let status = response.status();
        if !status.is_success() {
            return Err(crate::http_client::response_error(response).await);
        }

        // Determine content type from response headers or requested format
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                // Fallback: derive from requested format
                match request.response_format.as_deref() {
                    Some("opus") => "audio/opus".to_string(),
                    Some("aac") => "audio/aac".to_string(),
                    Some("flac") => "audio/flac".to_string(),
                    Some("wav") => "audio/wav".to_string(),
                    Some("pcm") => "audio/pcm".to_string(),
                    _ => "audio/mpeg".to_string(), // mp3 is the default
                }
            });

        let audio_data = response
            .bytes()
            .await
            .map_err(|e| AppError::Provider(format!("Failed to read audio data: {}", e)))?
            .to_vec();

        Ok(super::SpeechResponse {
            audio_data,
            content_type,
        })
    }

    fn supports_transcription(&self) -> bool {
        true
    }

    fn supports_audio_translation(&self) -> bool {
        true
    }

    fn supports_speech(&self) -> bool {
        true
    }

    fn supports_feature(&self, feature: &str) -> bool {
        matches!(
            feature,
            "reasoning_tokens" | "structured_outputs" | "logprobs"
        )
    }

    fn get_feature_adapter(
        &self,
        feature: &str,
    ) -> Option<Box<dyn crate::features::FeatureAdapter>> {
        match feature {
            "reasoning_tokens" => Some(Box::new(
                crate::features::openai_reasoning::OpenAIReasoningAdapter,
            )),
            "structured_outputs" => Some(Box::new(
                crate::features::structured_outputs::StructuredOutputsAdapter,
            )),
            "logprobs" => Some(Box::new(crate::features::logprobs::LogprobsAdapter)),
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

    /// OpenAI's public platform API speaks chat-completions, legacy
    /// completions, and — as of recently — the Responses API natively.
    /// ChatGPT Plus/Pro OAuth tokens *only* authorize the Responses
    /// endpoint on `chatgpt.com/backend-api/codex`, so chat-completions
    /// and legacy completions get translated to `/responses` by
    /// LocalRouter when that auth mode is active.
    fn api_path_support(&self, path: &str) -> SupportLevel {
        use super::SupportLevel as L;
        if self.is_chatgpt_backend() {
            match path {
                "responses" => L::Supported,
                "chat_completions" | "completions" | "messages" => L::Translated,
                _ => L::NotSupported,
            }
        } else {
            match path {
                "chat_completions" | "completions" => L::Supported,
                // OpenAI does expose /responses natively on its platform
                // API, but LocalRouter currently proxies it through the
                // translation layer, so report it as translated.
                "responses" | "messages" => L::Translated,
                _ => L::NotSupported,
            }
        }
    }

    fn get_feature_support(&self, instance_name: &str) -> super::ProviderFeatureSupport {
        let mut support = super::default_feature_support(self, instance_name);

        // Override model features with OpenAI-specific notes
        for f in &mut support.model_features {
            match f.name.as_str() {
                "Function Calling" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes =
                        Some("GPT-4o, GPT-4 Turbo, and GPT-3.5 Turbo support tool calling".into());
                }
                "Vision" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some("GPT-4o and GPT-4 Turbo can process images".into());
                }
                "Reasoning Tokens" => {
                    f.support = super::SupportLevel::Partial;
                    f.notes = Some("Only o1-preview and o1-mini models use reasoning tokens; other models do not".into());
                }
                "Log Probabilities" => {
                    f.notes =
                        Some("Available on GPT-4o and GPT-3.5 Turbo via logprobs parameter".into());
                }
                "Structured Outputs" => {
                    f.notes = Some(
                        "GPT-4o supports strict JSON schema enforcement via response_format".into(),
                    );
                }
                "JSON Mode" => {
                    f.notes =
                        Some("All GPT-4 and GPT-3.5 Turbo models support JSON output mode".into());
                }
                "N Completions" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some("Generate up to 128 completion choices per request".into());
                }
                "Logit Bias" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some("Modify token likelihoods by token ID (-100 to 100)".into());
                }
                "Parallel Tool Calls" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes =
                        Some("Models can generate multiple tool calls in a single response".into());
                }
                "Reasoning Effort" => {
                    f.support = super::SupportLevel::Partial;
                    f.notes = Some(
                        "Only o-series reasoning models support low/medium/high effort".into(),
                    );
                }
                "Predicted Output" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes = Some(
                        "Supply predicted output for faster generation via speculative decoding"
                            .into(),
                    );
                }
                "Service Tier" => {
                    f.support = super::SupportLevel::Supported;
                    f.notes =
                        Some("Select 'auto' or 'default' latency tier for request routing".into());
                }
                "Audio Output" => {
                    f.support = super::SupportLevel::Partial;
                    f.notes = Some(
                        "Audio output via modalities parameter on gpt-4o-audio-preview models only"
                            .into(),
                    );
                }
                _ => {}
            }
        }

        // OpenAI endpoint-specific notes. Moderations, Responses, batches and
        // realtime keep the default rows, which follow this instance's
        // credentials (API key vs. ChatGPT subscription).
        for e in &mut support.endpoints {
            if matches!(
                e.name.as_str(),
                "Audio Transcription" | "Audio Speech (TTS)"
            ) {
                e.support = super::SupportLevel::Supported;
                e.notes =
                    Some("Whisper for speech-to-text, TTS-1/TTS-1-HD for text-to-speech".into());
            }
        }

        support
    }
}

/// Chat Completions accepts `metadata` only on stored completions; without
/// `store: true` OpenAI rejects the request with "The 'metadata' parameter is
/// only allowed when 'store' is enabled." Metadata only tags stored
/// completions, so dropping it otherwise loses nothing. Clients reach this
/// through /v1/chat/completions and through /v1/responses, whose own metadata
/// does not depend on `store`.
fn stored_completion_metadata(
    store: Option<bool>,
    metadata: Option<std::collections::HashMap<String, String>>,
) -> Option<std::collections::HashMap<String, String>> {
    metadata.filter(|m| store == Some(true) && !m.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listed_models_are_classified_by_name() {
        use crate::EndpointType::{self, *};
        let ids = [
            ("o1", vec![Chat, Messages, SystemOne]),
            ("o3-mini", vec![Chat, Messages, SystemOne]),
            ("o4-mini-2025-04-16", vec![Chat, Messages, SystemOne]),
            ("chatgpt-4o-latest", vec![Chat, Messages, SystemOne]),
            ("gpt-5.4", vec![Chat, Messages, SystemOne]),
            ("gpt-image-2", vec![ImageGeneration]),
            ("chatgpt-image-latest", vec![ImageGeneration]),
            ("dall-e-3", vec![ImageGeneration]),
            ("gpt-4o-transcribe", vec![Transcription, Translation]),
            ("whisper-1", vec![Transcription, Translation]),
            ("gpt-4o-mini-tts", vec![Speech]),
            ("text-embedding-3-small", vec![Embedding]),
        ];
        let unknown = ["nova-1", "gpt-realtime-2", "sora-2"];
        let data: Vec<_> = ids
            .iter()
            .map(|(id, _)| *id)
            .chain(unknown)
            .chain(["omni-moderation-latest", "text-moderation-stable"])
            .map(|id| serde_json::json!({"id": id, "object": "model", "created": 1, "owned_by": "o"}))
            .collect();
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/models"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"object": "list", "data": data})),
            )
            .mount(&server)
            .await;
        let models = OpenAIProvider::with_base_url("key".into(), server.uri())
            .unwrap()
            .list_models()
            .await
            .unwrap();
        assert_eq!(models.len(), ids.len() + unknown.len());

        let everything = [
            Chat,
            Messages,
            Embedding,
            Transcription,
            Translation,
            Speech,
            ImageGeneration,
            SystemOne,
        ];
        let answers = |capabilities: &[Capability]| -> Vec<EndpointType> {
            everything
                .into_iter()
                .filter(|endpoint| endpoint.is_compatible_with(capabilities))
                .collect()
        };
        for ((id, endpoints), model) in ids.iter().zip(&models) {
            assert_eq!(model.id, *id);
            assert_eq!(&answers(&model.capabilities), endpoints, "{id}");
        }
        for (id, model) in unknown.iter().zip(&models[ids.len()..]) {
            assert_eq!((model.id.as_str(), model.capabilities.len()), (*id, 0));
        }
        let calls_functions =
            |id: &str| model_capabilities(id).contains(&Capability::FunctionCalling);
        assert!(calls_functions("o1") && calls_functions("o3-mini"));
        assert!(!calls_functions("o1-mini") && !calls_functions("o1-preview"));
    }

    #[test]
    fn metadata_is_forwarded_only_for_stored_completions() {
        let metadata: std::collections::HashMap<String, String> =
            [("project".to_string(), "example".to_string())]
                .into_iter()
                .collect();
        assert_eq!(
            stored_completion_metadata(Some(true), Some(metadata.clone())),
            Some(metadata.clone())
        );
        assert_eq!(
            stored_completion_metadata(None, Some(metadata.clone())),
            None
        );
        assert_eq!(
            stored_completion_metadata(Some(false), Some(metadata)),
            None
        );
        assert_eq!(
            stored_completion_metadata(Some(true), Some(Default::default())),
            None
        );
    }

    #[tokio::test]
    async fn native_decisions_preserves_refusal_and_usage_details() {
        use wiremock::matchers::{body_partial_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(path("/decisions"))
            .and(header("authorization", "Bearer fake-key"))
            .and(body_partial_json(serde_json::json!({"model":"gpt-6-luna","questions":[{"type":"predicate","name":"q","instructions":"yes?"}]})))
            .respond_with(ResponseTemplate::new(200).insert_header("x-request-id","decision-1").set_body_json(serde_json::json!({"model":"gpt-6-luna","answers":[{"type":"refusal","name":"q"}],"usage":{"input_tokens":100,"output_tokens":0,"total_tokens":100,"input_tokens_details":{"cached_tokens":80,"cache_write_tokens":0}}})))
            .expect(1).mount(&server).await;
        let provider = OpenAIProvider::with_base_url("fake-key".into(), server.uri()).unwrap();
        assert!(provider.supports_systemone_model("gpt-6-luna").await);
        assert!(!provider.supports_systemone_model("gpt-4o").await);
        let request = serde_json::from_value(serde_json::json!({"model":"gpt-6-luna","state":"evidence","questions":{"q":{"type":"noul","instructions":"yes?"}}})).unwrap();
        let response = provider.systemone(request).await.unwrap();
        assert!(matches!(
            response.answers["q"],
            crate::SystemOneAnswer::Refusal { .. }
        ));
        assert_eq!(response.request_id.as_deref(), Some("decision-1"));
        assert_eq!(
            response.usage.extra["input_tokens_details"]["cached_tokens"],
            80
        );
    }

    #[tokio::test]
    async fn chat_completions_body_carries_metadata_only_with_store() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "c1", "object": "chat.completion", "created": 0, "model": "gpt-test",
                "choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            })))
            .mount(&server)
            .await;
        let provider = OpenAIProvider::with_base_url("k".into(), server.uri()).unwrap();
        let message: ChatMessage =
            serde_json::from_value(serde_json::json!({"role": "user", "content": "hi"})).unwrap();
        for store in [None, Some(false), Some(true)] {
            let mut request = CompletionRequest::new("gpt-test", vec![message.clone()]);
            request.store = store;
            request.metadata = Some([("project".into(), "example".into())].into_iter().collect());
            provider.complete(request).await.unwrap();
        }
        let bodies: Vec<serde_json::Value> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect();
        assert_eq!(bodies.len(), 3);
        assert!(bodies[0].get("metadata").is_none());
        assert!(bodies[1].get("metadata").is_none());
        assert_eq!(bodies[2]["store"], true);
        assert_eq!(bodies[2]["metadata"]["project"], "example");
    }

    #[test]
    fn test_pricing_info_gpt4() {
        let pricing = OpenAIProvider::get_model_pricing("gpt-4").unwrap();
        assert_eq!(pricing.input_cost_per_1k, 0.03);
        assert_eq!(pricing.output_cost_per_1k, 0.06);
        assert_eq!(pricing.currency, "USD");
    }

    #[test]
    fn test_pricing_info_gpt35_turbo() {
        let pricing = OpenAIProvider::get_model_pricing("gpt-3.5-turbo").unwrap();
        assert_eq!(pricing.input_cost_per_1k, 0.0005);
        assert_eq!(pricing.output_cost_per_1k, 0.0015);
        assert_eq!(pricing.currency, "USD");
    }

    #[test]
    fn test_pricing_info_gpt4o() {
        let pricing = OpenAIProvider::get_model_pricing("gpt-4o").unwrap();
        assert_eq!(pricing.input_cost_per_1k, 0.0025);
        assert_eq!(pricing.output_cost_per_1k, 0.01);
        assert_eq!(pricing.currency, "USD");
    }

    #[test]
    fn test_pricing_info_unknown_model() {
        let pricing = OpenAIProvider::get_model_pricing("unknown-model");
        assert!(pricing.is_none());
    }

    #[test]
    fn test_provider_name() {
        let provider = OpenAIProvider::new("test-key".to_string());
        assert_eq!(provider.name(), "openai");
    }

    #[tokio::test]
    async fn test_auth_header() {
        let provider = OpenAIProvider::new("sk-test123".to_string());
        assert_eq!(provider.auth_header().await.unwrap(), "Bearer sk-test123");
    }

    #[tokio::test]
    async fn api_key_auth_does_not_retry_on_unauthorized() {
        // Only OAuth instances have somewhere to go after a 401; an API key
        // is all this instance will ever have.
        let provider = OpenAIProvider::new("sk-test123".to_string());
        assert!(provider
            .auth
            .token_after_unauthorized("sk-test123")
            .await
            .is_none());
    }

    /// A ChatGPT-backend provider whose token comes from `source`.
    fn oauth_provider(source: Arc<OAuthTokenSource>, base_url: String) -> OpenAIProvider {
        OpenAIProvider {
            auth: ProviderAuth::OAuth(source),
            client: crate::http_client::default_client(),
            base_url,
        }
    }

    /// Stands in for both `chatgpt.com/backend-api/codex` and OpenAI's token
    /// endpoint: `/responses` rejects everything but `new-token`, and
    /// `/token` hands out `new-token` for the refresh grant. Returns the
    /// bearer token seen on each `/responses` call.
    async fn fake_codex_backend() -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let bearers = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&bearers);

        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let bearer = head
                        .lines()
                        .find_map(|l| l.strip_prefix("authorization: Bearer "))
                        .map(|v| v.trim().to_string())
                        .unwrap_or_default();

                    let body = if head.starts_with("POST /token") {
                        r#"{"access_token":"new-token","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-2"}"#.to_string()
                    } else {
                        recorded.lock().unwrap().push(bearer.clone());
                        if bearer != "new-token" {
                            let _ = sock
                                .write_all(
                                    b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                                )
                                .await;
                            return;
                        }
                        r#"{"id":"resp_1","object":"response","status":"completed","model":"gpt-5.5","output":[{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}"#.to_string()
                    };

                    let _ = sock
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });

        (addr, bearers)
    }

    fn completion_request() -> CompletionRequest {
        CompletionRequest {
            model: "gpt-5.5".to_string(),
            messages: vec![ChatMessage {
                annotations: None,
                role: "user".to_string(),
                content: super::super::ChatMessageContent::Text("hi".to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            }],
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

    /// The bug this guards: a live provider holding an expired token must
    /// recover on its own instead of 401-ing until it is re-created.
    #[tokio::test]
    async fn refreshes_and_retries_once_when_the_chatgpt_backend_returns_401() {
        let (addr, bearers) = fake_codex_backend().await;

        let keychain = lr_api_keys::CachedKeychain::new(Arc::new(lr_api_keys::MockKeychain::new()));
        keychain
            .store(OAUTH_KEYCHAIN_SERVICE, "test-codex_access_token", "expired")
            .unwrap();
        keychain
            .store(
                OAUTH_KEYCHAIN_SERVICE,
                "test-codex_refresh_token",
                "refresh-1",
            )
            .unwrap();

        let config = lr_oauth::browser::OAuthFlowConfig {
            token_url: format!("http://{addr}/token"),
            account_id: "test-codex".to_string(),
            ..crate::oauth::openai_codex::refresh_flow_config()
        };
        let source = Arc::new(OAuthTokenSource::with_keychain(config, keychain.clone()));
        let provider = oauth_provider(source, format!("http://{addr}"));

        let response = provider.complete(completion_request()).await.unwrap();
        assert_eq!(response.choices.len(), 1);

        // First attempt with the dead token, retry with the refreshed one.
        assert_eq!(
            *bearers.lock().unwrap(),
            vec!["expired".to_string(), "new-token".to_string()]
        );
        // The refreshed token is what the keychain holds afterwards, so a
        // restart doesn't fall back to the dead one.
        assert_eq!(
            keychain
                .get(OAUTH_KEYCHAIN_SERVICE, "test-codex_access_token")
                .unwrap(),
            Some("new-token".to_string())
        );
    }

    #[test]
    fn api_path_support_reflects_api_key_auth() {
        let provider = OpenAIProvider::new("sk-test".to_string());
        assert_eq!(
            provider.api_path_support("chat_completions"),
            SupportLevel::Supported
        );
        assert_eq!(
            provider.api_path_support("completions"),
            SupportLevel::Supported
        );
        assert_eq!(
            provider.api_path_support("responses"),
            SupportLevel::Translated
        );
        assert_eq!(
            provider.api_path_support("unknown"),
            SupportLevel::NotSupported
        );
    }

    #[test]
    fn api_path_support_reflects_chatgpt_oauth_backend() {
        let provider = OpenAIProvider::with_base_url(
            "oauth-token".to_string(),
            CHATGPT_BACKEND_API_BASE.to_string(),
        )
        .unwrap();
        assert_eq!(
            provider.api_path_support("responses"),
            SupportLevel::Supported
        );
        assert_eq!(
            provider.api_path_support("chat_completions"),
            SupportLevel::Translated
        );
        assert_eq!(
            provider.api_path_support("completions"),
            SupportLevel::Translated
        );
    }

    #[test]
    fn upstream_api_follows_the_backend() {
        let platform = OpenAIProvider::new("sk-test".to_string());
        assert_eq!(platform.upstream_api(), lr_types::LlmApi::ChatCompletions);
        let chatgpt = OpenAIProvider::with_base_url(
            "oauth-token".to_string(),
            CHATGPT_BACKEND_API_BASE.to_string(),
        )
        .unwrap();
        assert_eq!(chatgpt.upstream_api(), lr_types::LlmApi::Responses);
    }

    #[test]
    fn usage_account_follows_the_backend() {
        // An API key (e.g. ChatGPT Plus/Pro falling back to one) bills the API.
        let platform = OpenAIProvider::new("sk-test".to_string());
        assert_eq!(
            platform.usage_account(),
            Some(lr_usage::AccountRef::api("openai"))
        );
        let chatgpt = OpenAIProvider::with_base_url(
            "oauth-token".to_string(),
            CHATGPT_BACKEND_API_BASE.to_string(),
        )
        .unwrap();
        assert_eq!(
            chatgpt.usage_account(),
            Some(lr_usage::AccountRef::subscription("openai"))
        );
        // A ChatGPT access token names its account: the provider's traffic
        // lands on the same account as Codex signed in to it.
        use base64::Engine;
        let claims = serde_json::json!({
            "https://api.openai.com/auth": {"chatgpt_account_id": "acc-1"}
        });
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&claims).unwrap());
        let jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload}.sig");
        let chatgpt =
            OpenAIProvider::with_base_url(jwt, CHATGPT_BACKEND_API_BASE.to_string()).unwrap();
        assert_eq!(
            chatgpt.usage_account(),
            Some(lr_usage::AccountRef::chatgpt(Some("acc-1")))
        );
    }

    #[test]
    fn chatgpt_plus_fallback_list_covers_codex_visible_models() {
        let models = OpenAIProvider::chatgpt_plus_fallback_models();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        // Latest-first ordering — the picker uses the head of the list
        // as the default suggestion.
        assert_eq!(ids.first().copied(), Some("gpt-5.6-sol"));
        // Full codex `visibility: "list"` set — the 5.6 frontier trio plus
        // the older models codex still surfaces.
        assert!(ids.contains(&"gpt-5.6-sol"));
        assert!(ids.contains(&"gpt-5.6-terra"));
        assert!(ids.contains(&"gpt-5.6-luna"));
        assert!(ids.contains(&"gpt-5.5"));
        assert!(ids.contains(&"gpt-5.4"));
        assert!(ids.contains(&"gpt-5.4-mini"));
        assert!(ids.contains(&"gpt-5.2"));
        // The 5.6 frontier models carry the larger 372k window.
        let sol = models.iter().find(|m| m.id == "gpt-5.6-sol").unwrap();
        assert_eq!(sol.context_window, 372_000);
        // The old invalid ids must not sneak back in.
        assert!(!ids.contains(&"o1"));
        assert!(!ids.contains(&"o1-mini"));
        assert!(!ids.contains(&"gpt-4o"));
        assert!(!ids.contains(&"gpt-5-codex"));
    }

    #[tokio::test]
    async fn pricing_strips_provider_prefix_from_model_id() {
        // The CompletionResponse for ChatGPT Plus turns can come back
        // with `model = "ChatGPT Plus/gpt-5.4"` (the provider-qualified
        // form clients submit). `get_pricing` must strip the provider
        // prefix before consulting the catalog/fallback tables.
        let provider = OpenAIProvider::new("test-key".to_string());

        // Bare id resolves
        let bare = provider.get_pricing("gpt-5.4").await;
        // Prefixed id resolves to the same pricing
        let prefixed = provider.get_pricing("ChatGPT Plus/gpt-5.4").await;
        match (bare, prefixed) {
            (Ok(b), Ok(p)) => {
                assert!((b.input_cost_per_1k - p.input_cost_per_1k).abs() < f64::EPSILON);
                assert!((b.output_cost_per_1k - p.output_cost_per_1k).abs() < f64::EPSILON);
            }
            // If the catalog doesn't ship gpt-5.4 yet (test env quirk),
            // both forms must at least agree on Err — the prefix strip
            // shouldn't produce a different outcome than the bare id.
            (Err(_), Err(_)) => {}
            other => panic!(
                "prefix strip must produce the same outcome as the bare id, got {:?}",
                other
            ),
        }
    }

    /// OpenAI streams usage on a trailing usage-only chunk, and only when asked.
    #[tokio::test]
    async fn stream_reports_upstream_usage() {
        use crate::openai_compatible::stream_usage::test_support::*;

        let server = sse_server("/chat/completions", openai_stream(UsageAt::UsageOnlyChunk)).await;
        let provider = OpenAIProvider::with_base_url("sk-test".to_string(), server.uri()).unwrap();
        let stream = provider
            .stream_complete(stream_request("test-model"))
            .await
            .unwrap();
        assert_openai_stream(&collect(stream).await);
        assert!(asked_for_usage(&received_body(&server).await));
    }
}
