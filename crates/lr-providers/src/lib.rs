//! Model provider implementations
//!
//! Abstractions and implementations for various AI model providers.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use utoipa::ToSchema;

use lr_types::{AppError, AppResult};

// ==================== FEATURE SUPPORT MATRIX TYPES ====================

/// Level of support for a feature or endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportLevel {
    /// Full native support
    Supported,
    /// Some models/configurations only
    Partial,
    /// Supported via LocalRouter translation layer
    Translated,
    /// Not available for this provider
    NotSupported,
    /// Planned but not yet implemented. No endpoint or feature reports this
    /// today; the variant stays so serialized values keep loading.
    NotImplemented,
}

/// Support information for a single API endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EndpointSupport {
    /// Human-readable endpoint name (e.g., "Chat Completions")
    pub name: String,
    /// API path (e.g., "/v1/chat/completions")
    pub endpoint: String,
    /// Level of support
    pub support: SupportLevel,
    /// Hover tooltip text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Support information for a single feature.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FeatureSupport {
    /// Feature name (e.g., "Guardrails", "Extended Thinking")
    pub name: String,
    /// Level of support
    pub support: SupportLevel,
    /// Hover tooltip text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Complete feature support information for a provider.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProviderFeatureSupport {
    /// Provider type identifier (e.g., "openai")
    pub provider_type: String,
    /// Provider instance name (e.g., "My OpenAI")
    pub provider_instance: String,
    /// API endpoint support
    pub endpoints: Vec<EndpointSupport>,
    /// Model feature support
    pub model_features: Vec<FeatureSupport>,
    /// Optimization feature support
    pub optimization_features: Vec<FeatureSupport>,
}

/// A cell in the feature-endpoint matrix.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixCell {
    pub support: SupportLevel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// A row in the feature × endpoint matrix.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureEndpointRow {
    pub feature_name: String,
    pub cells: Vec<MatrixCell>,
}

/// A row in the feature/endpoint × client mode matrix.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureModeRow {
    pub name: String,
    pub cells: Vec<MatrixCell>,
}

/// Static matrix showing which optimization features apply to which endpoints and client modes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureEndpointMatrix {
    /// Column headers for the feature × endpoint table
    pub endpoints: Vec<String>,
    /// Column headers for the client mode table
    pub client_modes: Vec<String>,
    /// Feature × endpoint rows
    pub feature_rows: Vec<FeatureEndpointRow>,
    /// Feature/endpoint × client mode rows
    pub mode_rows: Vec<FeatureModeRow>,
}

// ==================== MODEL PULL TYPES ====================

/// Progress event for model pull/download operations.
///
/// Used by providers that support downloading models on-demand (Ollama, LM Studio, LocalAI).
/// Emitted as a stream of events during the pull process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullProgress {
    pub status: String,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub completed: Option<u64>,
}

pub mod anthropic;
mod anthropic_schema;
pub mod batches;
pub mod cerebras;
mod chat_translate;
#[cfg(test)]
mod chat_translate_tests;
pub mod cohere;
pub mod deepinfra;
pub mod documents;
pub mod embedded;
pub mod factory;
pub mod fastflowlm;
pub mod features;
pub mod free_models;
pub mod gateway;
pub mod gemini;
pub mod gpt4all;
pub mod groq;
pub mod health;
pub mod health_cache;
pub mod http_client;
pub mod jan;
pub mod key_storage;
pub mod listing_metadata;
pub mod llamacpp;
pub mod lmstudio;
pub mod localai;
pub mod messages;
pub mod messages_stream;
pub mod mistral;
pub mod model_settings;
pub mod oauth;
pub mod ocr;
pub mod ollama;
pub mod openai;
pub mod openai_compatible;
pub mod openai_responses;
pub mod openrouter;
pub mod perplexity;
pub mod privacy;
pub mod realtime;
pub mod registry;
pub mod rerank;
pub mod search;
pub mod server_tools;
pub(crate) mod sse_lines;
pub mod systemone;
pub mod togetherai;
pub mod transcripts;
#[cfg(test)]
mod upstream_error_tests;
pub mod videos;
pub mod xai;

pub use indexmap::IndexMap;
pub use systemone::{
    SystemOneAnswer, SystemOneBackend, SystemOneQuestion, SystemOneRequest, SystemOneResponse,
    SystemOneUsage,
};

/// Common provider trait for all AI model providers
#[async_trait]
pub trait ModelProvider: Send + Sync {
    /// Returns the name of the provider (e.g., "ollama", "openai")
    fn name(&self) -> &str;

    /// Performs a health check on the provider
    async fn health_check(&self) -> ProviderHealth;

    /// Multiplier for the global periodic health check interval.
    /// Default is 1 (check every cycle). A value of 6 means check every 6th cycle
    /// (e.g., every 60 min instead of every 10 min). Use for rate-limited providers.
    fn health_check_interval_multiplier(&self) -> u32 {
        1
    }

    /// Lists all available models from this provider
    async fn list_models(&self) -> AppResult<Vec<ModelInfo>>;

    /// The model listing with what the registry needs to know about it.
    /// Defaults to [`Self::list_models`]; providers whose listing names more
    /// than they can serve right away say so here.
    async fn list_model_listing(&self) -> AppResult<ModelListing> {
        Ok(ModelListing {
            models: self.list_models().await?,
            ..Default::default()
        })
    }

    /// Gets pricing information for a specific model
    async fn get_pricing(&self, model: &str) -> AppResult<PricingInfo>;

    /// Sends a chat completion request
    async fn complete(&self, request: CompletionRequest) -> AppResult<CompletionResponse>;

    /// Native inline file transport; text-only chat compatibility is separate.
    fn document_protocol(
        &self,
        _request: &CompletionRequest,
    ) -> Option<documents::DocumentProtocol> {
        None
    }
    fn realtime_transport(&self) -> AppResult<Option<realtime::RealtimeTransport>> {
        Ok(None)
    }

    fn video_transport(&self) -> AppResult<Option<videos::VideoTransport>> {
        Ok(None)
    }
    fn rerank_protocol(&self) -> Option<rerank::RerankProtocol> {
        None
    }
    async fn rerank(&self, _request: rerank::RerankRequest) -> AppResult<rerank::RerankResponse> {
        Err(AppError::InvalidParams(
            "Provider has no native Rerank API".into(),
        ))
    }
    fn ocr_protocol(&self) -> Option<ocr::OcrProtocol> {
        None
    }
    async fn ocr(&self, _request: ocr::OcrRequest) -> AppResult<ocr::OcrResponse> {
        Err(AppError::InvalidParams(
            "Provider has no native OCR API".into(),
        ))
    }

    fn search_protocol(&self) -> Option<search::SearchProtocol> {
        None
    }
    async fn search(&self, _request: search::SearchRequest) -> AppResult<search::SearchResponse> {
        Err(AppError::InvalidParams(
            "Provider has no native ranked search API".into(),
        ))
    }

    /// Only verified provider/endpoint server-tool protocols opt in.
    fn server_tools_protocol(
        &self,
        _request: &CompletionRequest,
    ) -> Option<server_tools::ServerToolsProtocol> {
        None
    }
    /// True only for a verified downstream no-retention filter. This does
    /// not attest the gateway account or third-party tool retention policy.
    fn supports_no_retention_filter(&self) -> bool {
        false
    }
    fn native_batch_kind(&self) -> Option<batches::NativeBatchKind> {
        None
    }

    fn native_batch_transport(&self) -> AppResult<Option<batches::NativeBatchTransport>> {
        Ok(None)
    }

    fn supports_native_messages(&self) -> bool {
        false
    }

    fn supports_native_message_count(&self) -> bool {
        false
    }

    async fn native_messages(
        &self,
        _request: &messages::MessagesRequest,
        _headers: &messages::MessagesHeaders,
        _operation: messages::MessagesOperation,
    ) -> AppResult<reqwest::Response> {
        Err(AppError::InvalidParams(format!(
            "Provider '{}' does not support native Anthropic Messages",
            self.name()
        )))
    }

    /// Sends a streaming chat completion request
    async fn stream_complete(
        &self,
        request: CompletionRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<CompletionChunk>> + Send>>>;

    /// Generate embeddings for text
    ///
    /// Used by: POST /v1/embeddings endpoint
    ///
    /// Default implementation returns an error indicating embeddings are not supported.
    /// Providers that support embeddings should override this method.
    async fn embed(&self, _request: EmbeddingRequest) -> AppResult<EmbeddingResponse> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support embeddings",
            self.name()
        )))
    }

    /// Generate images from text prompts
    ///
    /// Used by: POST /v1/images/generations endpoint
    ///
    /// Default implementation returns an error indicating image generation is not supported.
    /// Providers that support image generation (e.g., OpenAI with DALL-E) should override this method.
    async fn generate_image(
        &self,
        _request: ImageGenerationRequest,
    ) -> AppResult<ImageGenerationResponse> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support image generation",
            self.name()
        )))
    }

    /// Edit images with a text prompt (reference images plus an optional
    /// mask).
    ///
    /// Used by: POST /v1/images/edits endpoint
    async fn edit_image(&self, _request: ImageEditRequest) -> AppResult<ImageGenerationResponse> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support image edits",
            self.name()
        )))
    }

    /// Whether the provider translates `response_format` to a setting of its
    /// own that holds answers to JSON or to a JSON Schema.
    fn enforces_json(&self) -> bool {
        false
    }

    /// Check if this provider supports a specific feature
    ///
    /// Features include things like:
    /// - "extended_thinking" (Anthropic Claude)
    /// - "reasoning_tokens" (OpenAI o1 series)
    /// - "structured_outputs" (OpenAI, Anthropic, Gemini)
    /// - "prompt_caching" (Anthropic, OpenRouter)
    /// - "thinking_level" (Google Gemini 3)
    ///
    /// Default implementation returns false for all features.
    fn supports_feature(&self, _feature: &str) -> bool {
        false
    }

    /// Get a feature adapter for a specific feature
    ///
    /// Returns None if the feature is not supported.
    /// Default implementation returns None for all features.
    fn get_feature_adapter(
        &self,
        _feature: &str,
    ) -> Option<Box<dyn crate::features::FeatureAdapter>> {
        None
    }

    /// Check remaining credits/balance with this provider's API (if supported).
    ///
    /// Only providers with credit-check APIs implement this (e.g., OpenRouter).
    /// Default implementation returns None, meaning no API-based credit checking.
    async fn check_credits(&self) -> Option<ProviderCreditsInfo> {
        None
    }

    /// Ask the provider's documented usage / credits endpoint with this
    /// instance's own credentials, for the usage tracker. `None` when the
    /// provider has no such endpoint (no request is made).
    ///
    /// Implementations mark the request with
    /// [`http_client::UsagePoll`] so it is not counted as traffic. The
    /// caller decides whether polling is allowed (Settings → Usage).
    async fn fetch_usage(
        &self,
    ) -> Option<Result<lr_usage::UsageReport, lr_usage::fetch::FetchError>> {
        None
    }

    /// Whether this provider supports embeddings.
    /// Default: false. Override to true in providers that implement embed().
    fn supports_embeddings(&self) -> bool {
        false
    }

    /// Whether this provider supports image generation.
    /// Default: false. Override to true in providers that implement generate_image().
    fn supports_image_generation(&self) -> bool {
        false
    }

    /// Whether this provider supports image edits (`edit_image`).
    fn supports_image_edits(&self) -> bool {
        false
    }

    /// Transcribe audio to text (Speech-to-Text)
    ///
    /// Used by: POST /v1/audio/transcriptions endpoint
    ///
    /// Default implementation returns an error indicating transcription is not supported.
    /// Providers that support STT should override this method.
    async fn transcribe(
        &self,
        _request: AudioTranscriptionRequest,
    ) -> AppResult<AudioTranscriptionResponse> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support audio transcription",
            self.name()
        )))
    }

    /// Translate audio to English text (Speech-to-Text translation)
    ///
    /// Used by: POST /v1/audio/translations endpoint
    ///
    /// Default implementation returns an error indicating audio translation is not supported.
    /// Providers that support STT translation should override this method.
    async fn translate_audio(
        &self,
        _request: AudioTranslationRequest,
    ) -> AppResult<AudioTranslationResponse> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support audio translation",
            self.name()
        )))
    }

    /// Generate speech from text (Text-to-Speech)
    ///
    /// Used by: POST /v1/audio/speech endpoint
    ///
    /// Default implementation returns an error indicating TTS is not supported.
    /// Providers that support TTS should override this method.
    async fn speech(&self, _request: SpeechRequest) -> AppResult<SpeechResponse> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support text-to-speech",
            self.name()
        )))
    }

    /// Whether this provider supports audio transcription (STT).
    /// Default: false. Override to true in providers that implement transcribe().
    fn supports_transcription(&self) -> bool {
        false
    }

    /// Whether this provider supports audio translation.
    /// Default: false. Override to true in providers that implement translate_audio().
    fn supports_audio_translation(&self) -> bool {
        false
    }

    /// Whether this provider supports text-to-speech.
    /// Default: false. Override to true in providers that implement speech().
    fn supports_speech(&self) -> bool {
        false
    }

    /// Answer typed System One questions (choice / score / noul).
    ///
    /// Used by: POST /v1/systemone endpoint
    ///
    /// Default implementation returns an error. Providers that speak the
    /// System One protocol natively override this and `supports_systemone()`.
    /// Chat-capable providers without native support are served by the
    /// router's chat translation instead.
    async fn systemone(&self, _request: SystemOneRequest) -> AppResult<SystemOneResponse> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support system one decisions",
            self.name()
        )))
    }

    /// Whether this provider answers `/v1/systemone` natively.
    /// Default: false. Override to true in providers that implement systemone().
    fn supports_systemone(&self) -> bool {
        false
    }

    /// Whether native decision execution uses the OpenAI Decisions contract,
    /// which can carry images, typed choice values and refusals.
    fn supports_decisions(&self) -> bool {
        false
    }

    /// Namespaced upstream routing controls are never silently dropped.
    fn supports_prompt_cache_key(&self) -> bool {
        false
    }

    fn supports_gateway_options(&self) -> bool {
        false
    }

    /// Preflight typed constraints before an automatic route attempts IO.
    fn validate_gateway_options(&self, request: &CompletionRequest) -> AppResult<()> {
        if request
            .extensions
            .as_ref()
            .is_some_and(|e| e.contains_key(gateway::EXTENSION))
        {
            return Err(AppError::InvalidParams(
                "Provider does not support gateway routing controls".into(),
            ));
        }
        Ok(())
    }

    /// A sanitized, IO-free projection of effective gateway controls for previews.
    fn effective_gateway_preferences(
        &self,
        request: &CompletionRequest,
    ) -> AppResult<Option<gateway::GatewayPreferences>> {
        self.validate_gateway_options(request)?;
        Ok(None)
    }

    /// Native endpoint controls differ from chat controls; inspection remains IO-free.
    fn effective_native_gateway_preferences(
        &self,
        request: &CompletionRequest,
    ) -> AppResult<Option<gateway::GatewayPreferences>> {
        self.effective_gateway_preferences(request)
    }

    async fn validate_systemone_gateway_options(
        &self,
        request: &SystemOneRequest,
    ) -> AppResult<()> {
        let mut completion =
            CompletionRequest::new(request.model.clone().unwrap_or_default(), Vec::new());
        completion.extensions = request
            .extra
            .get("extensions")
            .and_then(serde_json::Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        self.validate_gateway_options(&completion)
    }

    /// Whether `model` is answered natively through `systemone()`, for
    /// providers that serve both chat models and decision models (gateways
    /// such as OpenRouter). Other models of such a provider are translated
    /// onto chat. Default: the provider-level answer.
    async fn supports_systemone_model(&self, _model: &str) -> bool {
        self.supports_systemone()
    }

    /// Whether this provider serves chat completions.
    /// Default: true. Decision-only providers override this to false.
    fn supports_chat(&self) -> bool {
        true
    }

    /// Engine controls for Local Embedded providers (load/unload models, engine
    /// state). `None` for providers that talk to someone else's server.
    fn embedded_control(&self) -> Option<&dyn crate::embedded::EmbeddedControl> {
        None
    }

    /// Returns feature support information for this provider.
    /// Default calls `default_feature_support()`. Override to customize.
    fn get_feature_support(&self, instance_name: &str) -> ProviderFeatureSupport {
        default_feature_support(self, instance_name)
    }

    /// Support level for a given inbound LocalRouter API path.
    ///
    /// `path` is the short id used by the UI: `"chat_completions"`,
    /// `"completions"`, or `"responses"`. Default assumes the provider
    /// speaks a chat-style API natively, so LocalRouter can serve
    /// `/v1/chat/completions` without translation, and that both the
    /// legacy `/v1/completions` and `/v1/responses` shapes are
    /// translated on top of it. Providers whose upstream *is* the
    /// Responses API (OAuth'd ChatGPT Plus/Pro) invert that.
    fn api_path_support(&self, path: &str) -> SupportLevel {
        match path {
            "messages" if self.supports_native_messages() => SupportLevel::Supported,
            "messages" if self.supports_chat() => SupportLevel::Translated,
            "messages_count_tokens" if self.supports_native_message_count() => {
                SupportLevel::Supported
            }
            "chat_completions" => SupportLevel::Supported,
            "completions" => SupportLevel::Translated,
            "responses" => SupportLevel::Translated,
            _ => SupportLevel::NotSupported,
        }
    }

    /// The wire API this provider instance speaks upstream for chat-style
    /// requests (`complete` / `stream_complete`). Compared with the API the
    /// client called, it shows whether LocalRouter translated a request.
    fn upstream_api(&self) -> lr_types::LlmApi {
        lr_types::LlmApi::ChatCompletions
    }

    /// The usage account this instance's traffic bills to, when its
    /// credentials decide it (a subscription login vs. an API key). `None`
    /// means the provider type's account
    /// ([`lr_usage::account_for_provider_type`]).
    fn usage_account(&self) -> Option<lr_usage::AccountRef> {
        None
    }

    /// Whether this provider supports pulling (downloading) models on demand.
    ///
    /// Providers that return true must also implement `pull_model()`.
    /// Currently supported by: Ollama, LM Studio, LocalAI.
    fn supports_pull(&self) -> bool {
        false
    }

    /// Pull (download) a model. Returns a stream of progress events.
    ///
    /// The stream should emit `PullProgress` items and end with status `"success"` on completion.
    /// Default implementation returns an error for providers that don't support pulling.
    async fn pull_model(
        &self,
        _model_name: &str,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<PullProgress>> + Send>>> {
        Err(AppError::Provider(format!(
            "Provider '{}' does not support model pulling",
            self.name()
        )))
    }
}

/// Whether a provider instance answers `/v1/moderations`, from the user's
/// GuardRails configuration. The endpoint is served by GuardRails safety
/// models running on a chat provider; it is never forwarded to a provider's
/// own moderation API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModerationHosting {
    /// The moderation endpoint is disabled in Settings > GuardRails.
    EndpointDisabled,
    /// No enabled safety model is configured on this provider instance.
    NoSafetyModel,
    /// Enabled safety models configured on this instance (their labels).
    SafetyModels(Vec<String>),
}

impl ModerationHosting {
    /// What `guardrails` configures on `instance_name`.
    pub fn from_config(guardrails: &lr_config::GuardrailsConfig, instance_name: &str) -> Self {
        if !guardrails.moderation_api_enabled {
            return Self::EndpointDisabled;
        }
        let labels: Vec<String> = guardrails
            .safety_models
            .iter()
            .filter(|model| {
                model.enabled
                    && model.model_name.is_some()
                    && model.provider_id.as_deref() == Some(instance_name)
            })
            .map(|model| model.label.clone())
            .collect();
        if labels.is_empty() {
            Self::NoSafetyModel
        } else {
            Self::SafetyModels(labels)
        }
    }
}

fn moderation_support(has_chat: bool, hosting: &ModerationHosting) -> (SupportLevel, String) {
    if !has_chat {
        return (
            SupportLevel::NotSupported,
            "GuardRails safety models need a chat provider; this provider cannot host one".into(),
        );
    }
    match hosting {
        ModerationHosting::EndpointDisabled => (
            SupportLevel::NotSupported,
            "The moderation endpoint is disabled in Settings > GuardRails".into(),
        ),
        ModerationHosting::NoSafetyModel => (
            SupportLevel::NotSupported,
            "No GuardRails safety model is configured on this provider; add one in Settings > GuardRails to answer moderations with it".into(),
        ),
        ModerationHosting::SafetyModels(labels) => (
            SupportLevel::Translated,
            format!(
                "Answered by LocalRouter GuardRails with {} on this provider, not the provider's moderation API",
                labels.join(", ")
            ),
        ),
    }
}

/// The moderations row's endpoint path in [`ProviderFeatureSupport`].
pub const MODERATIONS_ENDPOINT: &str = "/v1/moderations";

/// Set the `/v1/moderations` row of `support` from the user's GuardRails
/// configuration (see [`ModerationHosting`]).
pub fn apply_moderation_hosting(
    support: &mut ProviderFeatureSupport,
    has_chat: bool,
    hosting: &ModerationHosting,
) {
    let (level, notes) = moderation_support(has_chat, hosting);
    for endpoint in &mut support.endpoints {
        if endpoint.endpoint == MODERATIONS_ENDPOINT {
            endpoint.support = level.clone();
            endpoint.notes = Some(notes.clone());
        }
    }
}

/// The `/v1/videos` row: native-only, and it says which follow-up
/// operations the upstream supports.
fn video_support(transport: AppResult<Option<videos::VideoTransport>>) -> (SupportLevel, String) {
    match transport {
        Ok(Some(transport)) => {
            let delete = if transport.supports_delete() {
                "deleting finished videos is supported"
            } else {
                "deleting videos is not available"
            };
            let cancel = if transport.supports_cancel() {
                "renders can be cancelled"
            } else {
                "renders cannot be cancelled once started"
            };
            (
                SupportLevel::Supported,
                format!("Native video generation; {delete}; {cancel}"),
            )
        }
        Ok(None) => (
            SupportLevel::NotSupported,
            "LocalRouter has no native video mapping for this provider".into(),
        ),
        Err(_) => (
            SupportLevel::NotSupported,
            "Videos are unavailable with this instance's current configuration".into(),
        ),
    }
}

/// Default feature support builder. Used by the trait default and called by
/// providers that want to start from the default and then customize.
pub fn default_feature_support(
    provider: &(impl ModelProvider + ?Sized),
    instance_name: &str,
) -> ProviderFeatureSupport {
    let has_chat = provider.supports_chat();
    let has_embeddings = provider.supports_embeddings();
    let chat_support = |notes: &str| {
        if has_chat {
            (SupportLevel::Supported, notes.to_string())
        } else {
            (
                SupportLevel::NotSupported,
                "This provider only answers System One decisions".to_string(),
            )
        }
    };
    let (chat_level, chat_notes) = chat_support("Send messages and receive AI responses");
    let (legacy_level, legacy_notes) =
        chat_support("Converted to chat completions internally by LocalRouter");
    let (stream_level, stream_notes) =
        chat_support("Server-sent events for real-time token streaming");
    let has_images = provider.supports_image_generation();

    // `/v1/moderations` depends on the user's GuardRails configuration, which
    // the provider does not know; callers that do apply it with
    // `apply_moderation_hosting`. Without it, nothing is configured.
    let (moderations_level, moderations_notes) =
        moderation_support(has_chat, &ModerationHosting::NoSafetyModel);
    // `/v1/responses` routes through the chat pipeline; `api_path_support`
    // says whether the provider speaks the Responses API upstream.
    let (responses_level, responses_notes) = match provider.api_path_support("responses") {
        _ if !has_chat => (
            SupportLevel::NotSupported,
            "This provider does not answer chat-style requests",
        ),
        SupportLevel::Supported => (
            SupportLevel::Supported,
            "Forwarded to the provider's native Responses API",
        ),
        SupportLevel::Translated => (
            SupportLevel::Translated,
            "Translated onto chat completions by LocalRouter; stored turns are kept locally",
        ),
        other => (other, "This provider does not answer the Responses API"),
    };
    // Batches are native-only: there is no emulation on top of chat.
    let (batch_level, batch_notes) = match provider.native_batch_kind() {
        Some(batches::NativeBatchKind::Openai) => (
            SupportLevel::Supported,
            "Native asynchronous batches, including cancellation",
        ),
        Some(batches::NativeBatchKind::Openrouter) => (
            SupportLevel::Supported,
            "Native asynchronous batches, including remote batch deletion",
        ),
        None => (
            SupportLevel::NotSupported,
            "LocalRouter has no native batch mapping for this provider",
        ),
    };
    // Realtime is native-only too, and depends on the instance's credentials
    // and gateway settings.
    let (realtime_level, realtime_notes) = match provider.realtime_transport() {
        Ok(Some(_)) => (
            SupportLevel::Supported,
            "Native realtime sessions relayed over WebSocket",
        ),
        Ok(None) => (
            SupportLevel::NotSupported,
            "LocalRouter has no native realtime mapping for this provider",
        ),
        Err(_) => (
            SupportLevel::NotSupported,
            "Realtime is unavailable with this instance's current configuration",
        ),
    };
    let (videos_level, videos_notes) = video_support(provider.video_transport());

    let endpoints = vec![
        EndpointSupport {
            name: "Anthropic Messages".into(),
            endpoint: "/v1/messages".into(),
            support: if provider.supports_native_messages() {
                SupportLevel::Supported
            } else if has_chat {
                SupportLevel::Translated
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(
                if provider.supports_native_messages() {
                    "Native blocks, signatures, client tool history and SSE"
                } else {
                    "Validated text/image/client-tool subset; native-only semantics fail explicitly"
                }
                .into(),
            ),
        },
        EndpointSupport {
            name: "Count Messages Tokens".into(),
            endpoint: "/v1/messages/count_tokens".into(),
            support: if provider.supports_native_message_count() {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some("Provider token-count estimate; explicit provider/model required".into()),
        },
        EndpointSupport {
            name: "Chat Completions".into(),
            endpoint: "/v1/chat/completions".into(),
            support: chat_level,
            notes: Some(chat_notes),
        },
        EndpointSupport {
            name: "Completions (legacy)".into(),
            endpoint: "/v1/completions".into(),
            support: legacy_level,
            notes: Some(legacy_notes),
        },
        EndpointSupport {
            name: "Streaming".into(),
            endpoint: "/v1/chat/completions".into(),
            support: stream_level,
            notes: Some(stream_notes),
        },
        EndpointSupport {
            name: "Embeddings".into(),
            endpoint: "/v1/embeddings".into(),
            support: if has_embeddings {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if has_embeddings {
                "Generate vector embeddings for text".into()
            } else {
                "This provider does not offer an embeddings API".into()
            }),
        },
        EndpointSupport {
            name: "Image Generation".into(),
            endpoint: "/v1/images/generations".into(),
            support: if has_images {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if has_images {
                "Generate images from text prompts".into()
            } else {
                "This provider does not offer image generation".into()
            }),
        },
        EndpointSupport {
            name: "Image Edits".into(),
            endpoint: "/v1/images/edits".into(),
            support: if provider.supports_image_edits() {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_image_edits() {
                "Edit images with a prompt (reference images and an optional mask)".into()
            } else {
                "This provider does not offer image edits".into()
            }),
        },
        EndpointSupport {
            name: "Audio Transcription".into(),
            endpoint: "/v1/audio/transcriptions".into(),
            support: if provider.supports_transcription() {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_transcription() {
                "Speech-to-text transcription (e.g., Whisper)".into()
            } else {
                "LocalRouter has no speech-to-text mapping for this provider".into()
            }),
        },
        EndpointSupport {
            name: "Audio Speech (TTS)".into(),
            endpoint: "/v1/audio/speech".into(),
            support: if provider.supports_speech() {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_speech() {
                "Text-to-speech audio generation".into()
            } else {
                "LocalRouter has no text-to-speech mapping for this provider".into()
            }),
        },
        EndpointSupport {
            name: "System One Decisions".into(),
            endpoint: "/v1/systemone".into(),
            support: if provider.supports_systemone() {
                SupportLevel::Supported
            } else if has_chat {
                SupportLevel::Translated
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_systemone() {
                "Typed choice / score / yes-no decisions".into()
            } else if has_chat {
                "Translated onto chat completions by LocalRouter (logprobs when available, otherwise JSON)".into()
            } else {
                "This provider does not answer System One decisions".into()
            }),
        },
        EndpointSupport {
            name: "Decisions".into(),
            endpoint: "/v1/decisions".into(),
            support: if provider.supports_decisions() {
                SupportLevel::Supported
            } else if provider.supports_systemone() || has_chat {
                SupportLevel::Translated
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_decisions() {
                "Native typed decisions; image support depends on the selected model".into()
            } else if provider.supports_systemone() {
                "Text decisions translated to the legacy System One wire format".into()
            } else if has_chat {
                "Text decisions translated onto chat; probabilities are not asserted to be calibrated".into()
            } else {
                "This provider does not answer decisions".into()
            }),
        },
        EndpointSupport {
            name: "Moderations".into(),
            endpoint: MODERATIONS_ENDPOINT.into(),
            support: moderations_level,
            notes: Some(moderations_notes),
        },
        EndpointSupport {
            name: "Responses API".into(),
            endpoint: "/v1/responses".into(),
            support: responses_level,
            notes: Some(responses_notes.into()),
        },
        EndpointSupport {
            name: "Batch Processing".into(),
            endpoint: "/v1/batches".into(),
            support: batch_level,
            notes: Some(batch_notes.into()),
        },
        EndpointSupport {
            name: "Realtime (WebSocket)".into(),
            endpoint: "/v1/realtime".into(),
            support: realtime_level,
            notes: Some(realtime_notes.into()),
        },
        EndpointSupport {
            name: "Videos".into(),
            endpoint: "/v1/videos".into(),
            support: videos_level,
            notes: Some(videos_notes),
        },
    ];

    let model_features = vec![
        FeatureSupport {
            name: "Function Calling".into(),
            support: if provider.supports_feature("function_calling") {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_feature("function_calling") {
                "Models can call functions/tools defined in the request".into()
            } else {
                "This provider's models do not support function/tool calling".into()
            }),
        },
        FeatureSupport {
            name: "Vision".into(),
            support: if provider.supports_feature("vision") {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_feature("vision") {
                "Models can process images alongside text".into()
            } else {
                "This provider's models do not accept image inputs".into()
            }),
        },
        FeatureSupport {
            name: "Structured Outputs".into(),
            support: if provider.supports_feature("structured_outputs") || provider.enforces_json()
            {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(
                if provider.supports_feature("structured_outputs") || provider.enforces_json() {
                    "Enforce JSON schema compliance in model responses".into()
                } else {
                    "This provider does not support strict JSON schema enforcement".into()
                },
            ),
        },
        FeatureSupport {
            name: "JSON Mode".into(),
            support: if provider.get_feature_adapter("json_mode").is_some()
                || provider.enforces_json()
            {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(
                if provider.get_feature_adapter("json_mode").is_some() || provider.enforces_json() {
                    "Force model to output valid JSON".into()
                } else {
                    "This provider does not support JSON-only output mode".into()
                },
            ),
        },
        FeatureSupport {
            name: "Log Probabilities".into(),
            support: if provider.supports_feature("logprobs") {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_feature("logprobs") {
                "Return per-token log probabilities with responses".into()
            } else {
                "This provider does not expose token log probabilities".into()
            }),
        },
        FeatureSupport {
            name: "Reasoning Tokens".into(),
            support: if provider.supports_feature("reasoning_tokens") {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_feature("reasoning_tokens") {
                "Models use internal reasoning tokens before answering".into()
            } else {
                "This provider does not support reasoning token models".into()
            }),
        },
        FeatureSupport {
            name: "Extended Thinking".into(),
            support: if provider.supports_feature("extended_thinking") {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_feature("extended_thinking") {
                "Configurable thinking budget for deep reasoning".into()
            } else {
                "This provider does not support extended thinking".into()
            }),
        },
        FeatureSupport {
            name: "Thinking Level".into(),
            support: if provider.supports_feature("thinking_level") {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_feature("thinking_level") {
                "Adjustable thinking intensity (low/medium/high)".into()
            } else {
                "This provider does not support thinking level control".into()
            }),
        },
        FeatureSupport {
            name: "Prompt Caching".into(),
            support: if provider.supports_feature("prompt_caching") {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if provider.supports_feature("prompt_caching") {
                "Cache repeated prompt prefixes for faster/cheaper requests".into()
            } else {
                "This provider does not support server-side prompt caching".into()
            }),
        },
        // Chat completion parameter support
        FeatureSupport {
            name: "N Completions".into(),
            support: SupportLevel::NotSupported,
            notes: Some("Generate multiple completion choices per request (n parameter)".into()),
        },
        FeatureSupport {
            name: "Logit Bias".into(),
            support: SupportLevel::NotSupported,
            notes: Some("Modify token likelihoods by token ID".into()),
        },
        FeatureSupport {
            name: "Parallel Tool Calls".into(),
            support: SupportLevel::NotSupported,
            notes: Some("Allow model to make multiple tool calls concurrently".into()),
        },
        FeatureSupport {
            name: "Reasoning Effort".into(),
            support: SupportLevel::NotSupported,
            notes: Some(
                "Control reasoning intensity (low/medium/high) for reasoning models".into(),
            ),
        },
        FeatureSupport {
            name: "Predicted Output".into(),
            support: SupportLevel::NotSupported,
            notes: Some(
                "Supply predicted output for faster generation (speculative decoding)".into(),
            ),
        },
        FeatureSupport {
            name: "Service Tier".into(),
            support: SupportLevel::NotSupported,
            notes: Some("Select latency tier for request processing".into()),
        },
        FeatureSupport {
            name: "Audio Output".into(),
            support: SupportLevel::NotSupported,
            notes: Some("Generate audio alongside text via modalities/audio parameters".into()),
        },
    ];

    // Input-side checks also run on System One requests (state, questions),
    // so decision-only providers get them too.
    let scans_inputs = has_chat || provider.supports_systemone();
    let decision_only = !has_chat && provider.supports_systemone();
    let optimization_features = vec![
        FeatureSupport {
            name: "Guardrails".into(),
            support: if scans_inputs {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if decision_only {
                "Content safety scanning on System One state and questions".into()
            } else {
                "Content safety scanning on chat/completion requests".into()
            }),
        },
        FeatureSupport {
            name: "Prompt Compression".into(),
            support: if scans_inputs {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some(if decision_only {
                "LLMLingua-2 compression of the System One state".into()
            } else {
                "LLMLingua-2 token-level compression for chat requests".into()
            }),
        },
        FeatureSupport {
            name: "JSON Repair".into(),
            support: if has_chat {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some("Automatic fix of malformed JSON responses".into()),
        },
        FeatureSupport {
            name: "Decision Routing".into(),
            support: if has_chat {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some("Strong/weak model routing based on request complexity".into()),
        },
        FeatureSupport {
            name: "Secret Scanning".into(),
            support: if scans_inputs {
                SupportLevel::Supported
            } else {
                SupportLevel::NotSupported
            },
            notes: Some("Detect potential secrets in outbound requests".into()),
        },
        FeatureSupport {
            name: "Rate Limiting".into(),
            support: SupportLevel::Supported,
            notes: Some("Available for all endpoints".into()),
        },
        FeatureSupport {
            name: "Model Firewall".into(),
            support: SupportLevel::Supported,
            notes: Some("Available for all LLM endpoints".into()),
        },
        FeatureSupport {
            name: "Generation Tracking".into(),
            support: SupportLevel::Supported,
            notes: Some("Available for all endpoints".into()),
        },
        FeatureSupport {
            name: "Cost Calculation".into(),
            support: SupportLevel::Supported,
            notes: Some("Based on catalog pricing data".into()),
        },
    ];

    ProviderFeatureSupport {
        provider_type: provider.name().to_string(),
        provider_instance: instance_name.to_string(),
        endpoints,
        model_features,
        optimization_features,
    }
}

/// Credit/balance information returned by a provider's API
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCreditsInfo {
    /// Total credits in USD (if known)
    pub total_credits_usd: Option<f64>,
    /// Credits used in USD (if known)
    pub used_credits_usd: Option<f64>,
    /// Credits remaining in USD (if known)
    pub remaining_credits_usd: Option<f64>,
    /// Whether the key is on the provider's free tier
    pub is_free_tier: Option<bool>,
}

/// Information about a model
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ModelInfo {
    /// Model ID (e.g., "llama3.3", "gpt-4")
    pub id: String,
    /// Human-readable name
    pub name: String,
    /// Provider name
    pub provider: String,
    /// Number of parameters (if known)
    pub parameter_count: Option<u64>,
    /// Context window size in tokens
    pub context_window: u32,
    /// Whether the model supports streaming
    pub supports_streaming: bool,
    /// Model capabilities (basic)
    pub capabilities: Vec<Capability>,
    /// Detailed capability information (Phase 1)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detailed_capabilities: Option<ModelCapabilities>,
}

impl ModelInfo {
    /// Enrich this model with catalog metadata using model name only
    ///
    /// This variant is designed for multi-provider systems (Ollama, LMStudio,
    /// DeepInfra, TogetherAI, OpenRouter, OpenAI-compatible) where the model
    /// may come from various providers and we want to search by model name only.
    ///
    /// # Returns
    /// Self with potentially updated context_window and capabilities
    pub fn enrich_with_catalog_by_name(mut self) -> Self {
        use lr_catalog as catalog;

        if let Some(catalog_model) = catalog::find_model_by_name(&self.id) {
            tracing::debug!(
                "Enriching model '{}' from catalog (provider-agnostic search)",
                self.id
            );

            // Update context window if catalog has better info
            if catalog_model.context_length > self.context_window {
                tracing::debug!(
                    "Updating context window for '{}': {} -> {}",
                    self.id,
                    self.context_window,
                    catalog_model.context_length
                );
                self.context_window = catalog_model.context_length;
            }

            // Add capabilities from catalog data
            Self::enrich_capabilities_from_catalog(&mut self.capabilities, catalog_model);
        } else {
            tracing::debug!(
                "Model '{}' not found in catalog (provider-agnostic search)",
                self.id
            );
        }

        self
    }

    /// Add capabilities derived from catalog model data (vision, embedding, audio, TTS)
    fn enrich_capabilities_from_catalog(
        capabilities: &mut Vec<Capability>,
        catalog_model: &lr_catalog::CatalogModel,
    ) {
        use lr_catalog as catalog;

        if catalog_model.modality == catalog::Modality::Multimodal
            && !capabilities.contains(&Capability::Vision)
        {
            capabilities.push(Capability::Vision);
        }
        if catalog_model.capabilities.embedding && !capabilities.contains(&Capability::Embedding) {
            capabilities.push(Capability::Embedding);
        }
        if catalog_model.capabilities.audio_input && !capabilities.contains(&Capability::Audio) {
            capabilities.push(Capability::Audio);
        }
        if catalog_model.capabilities.audio_output
            && !capabilities.contains(&Capability::TextToSpeech)
        {
            capabilities.push(Capability::TextToSpeech);
        }
        if catalog_model.capabilities.tool_call
            && !capabilities.contains(&Capability::FunctionCalling)
        {
            capabilities.push(Capability::FunctionCalling);
        }
    }
}

/// A provider's model listing, as the registry caches it.
#[derive(Debug, Clone, Default)]
pub struct ModelListing {
    /// The listed ("discovered") models
    pub models: Vec<ModelInfo>,
    /// The listing names every model the provider could serve, not only the
    /// ones ready to use (FastFlowLM's full catalog when the installed models
    /// cannot be determined). Discovered models without an entry of their own
    /// are then hidden unless the user turns "show new models" on.
    pub new_models_hidden: bool,
    /// Each listed model's own entry in the provider's listing (raw JSON),
    /// by model id, for providers that keep it. Free-model rules read it.
    pub metadata: listing_metadata::ModelMetadata,
}

impl Capability {
    /// The capability a configured override names; `None` for one this
    /// version does not know.
    pub fn from_kind(kind: lr_config::ModelCapabilityKind) -> Option<Self> {
        use lr_config::ModelCapabilityKind as K;
        Some(match kind {
            K::Chat => Capability::Chat,
            K::Completion => Capability::Completion,
            K::Embedding => Capability::Embedding,
            K::Vision => Capability::Vision,
            K::FunctionCalling => Capability::FunctionCalling,
            K::Audio => Capability::Audio,
            K::TextToSpeech => Capability::TextToSpeech,
            K::Decision => Capability::Decision,
            K::ImageGeneration => Capability::ImageGeneration,
            K::Unknown => return None,
        })
    }

    /// The config form of this capability.
    pub fn kind(&self) -> lr_config::ModelCapabilityKind {
        use lr_config::ModelCapabilityKind as K;
        match self {
            Capability::Chat => K::Chat,
            Capability::Completion => K::Completion,
            Capability::Embedding => K::Embedding,
            Capability::Vision => K::Vision,
            Capability::FunctionCalling => K::FunctionCalling,
            Capability::Audio => K::Audio,
            Capability::TextToSpeech => K::TextToSpeech,
            Capability::Decision => K::Decision,
            Capability::ImageGeneration => K::ImageGeneration,
        }
    }
}

/// Model capabilities (basic categorization)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub enum Capability {
    Chat,
    Completion,
    Embedding,
    Vision,
    FunctionCalling,
    Audio,
    TextToSpeech,
    /// Typed System One decisions (choice / score / noul) via /v1/systemone
    Decision,
    /// Image generation via /v1/images/generations
    ImageGeneration,
}

/// Core capability categories (for backward compatibility)
pub type CoreCapability = Capability;

/// API endpoint types for capability-based model filtering during auto-routing.
///
/// Used to check whether a model is compatible with a given endpoint before
/// attempting the request. Models with empty capabilities are treated as
/// "unknown" and compatible with all endpoint types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndpointType {
    Chat,
    /// Native Messages or an explicitly validated chat translation.
    Messages,
    Embedding,
    Transcription,
    Translation,
    Speech,
    ImageGeneration,
    /// POST /v1/systemone (native, or translated onto chat)
    SystemOne,
}

impl EndpointType {
    /// Check if a model's capabilities indicate support for this endpoint.
    /// Returns true if compatible OR if capabilities are unknown (empty).
    pub fn is_compatible_with(&self, capabilities: &[Capability]) -> bool {
        if capabilities.is_empty() {
            return true; // Unknown capabilities — try everything
        }
        match self {
            EndpointType::Chat | EndpointType::Messages => {
                capabilities.contains(&Capability::Chat)
                    || capabilities.contains(&Capability::Completion)
            }
            EndpointType::Embedding => capabilities.contains(&Capability::Embedding),
            EndpointType::Transcription | EndpointType::Translation => {
                capabilities.contains(&Capability::Audio)
            }
            EndpointType::Speech => capabilities.contains(&Capability::TextToSpeech),
            EndpointType::ImageGeneration => capabilities.contains(&Capability::ImageGeneration),
            // Decision models answer natively; chat models via translation.
            EndpointType::SystemOne => {
                capabilities.contains(&Capability::Decision)
                    || capabilities.contains(&Capability::Chat)
                    || capabilities.contains(&Capability::Completion)
            }
        }
    }

    /// Check provider-level support for this endpoint type
    pub fn is_supported_by_provider(&self, provider: &dyn ModelProvider) -> bool {
        match self {
            EndpointType::Chat => provider.supports_chat(),
            EndpointType::Messages => {
                provider.supports_native_messages() || provider.supports_chat()
            }
            EndpointType::Embedding => provider.supports_embeddings(),
            EndpointType::Transcription => provider.supports_transcription(),
            EndpointType::Translation => provider.supports_audio_translation(),
            EndpointType::Speech => provider.supports_speech(),
            EndpointType::ImageGeneration => provider.supports_image_generation(),
            EndpointType::SystemOne => provider.supports_systemone() || provider.supports_chat(),
        }
    }
}

/// Advanced feature capability with metadata
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FeatureCapability {
    /// Feature name (e.g., "structured_outputs", "thinking", "caching")
    pub name: String,
    /// Whether this feature is supported
    pub supported: bool,
    /// Feature version (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Cost multiplier for using this feature (1.0 = no extra cost)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_multiplier: Option<f64>,
}

impl FeatureCapability {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            supported: true,
            version: None,
            cost_multiplier: None,
        }
    }
}

/// Sampling parameter support information
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SamplingParameter {
    Temperature { min: f32, max: f32, default: f32 },
    TopP { min: f32, max: f32, default: f32 },
    TopK { min: u32, max: u32, default: u32 },
    RepetitionPenalty { min: f32, max: f32, default: f32 },
    FrequencyPenalty { min: f32, max: f32, default: f32 },
    PresencePenalty { min: f32, max: f32, default: f32 },
    Seed { supported: bool },
}

/// Parameter support information
#[derive(Debug, Clone, Serialize, Deserialize, Default, ToSchema)]
pub struct ParameterSupport {
    /// Sampling parameters supported
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub sampling: Vec<SamplingParameter>,
}

/// Performance metrics for a model
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PerformanceMetrics {
    /// Average latency in milliseconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_latency_ms: Option<u64>,
    /// Throughput in tokens per second
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
    /// Cache hit rate (0.0 to 1.0)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit_rate: Option<f32>,
}

/// Enhanced model capabilities with detailed feature tracking
#[derive(Debug, Clone, Serialize, Deserialize, Default, ToSchema)]
pub struct ModelCapabilities {
    /// Core capabilities (for backward compatibility)
    pub core: Vec<CoreCapability>,

    /// Advanced features with metadata
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub features: Vec<FeatureCapability>,

    /// Supported parameters
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<ParameterSupport>,

    /// Performance characteristics
    #[serde(skip_serializing_if = "Option::is_none")]
    pub performance: Option<PerformanceMetrics>,
}

/// Pricing information for a model
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PricingInfo {
    /// Cost per 1K input tokens
    pub input_cost_per_1k: f64,
    /// Cost per 1K output tokens
    pub output_cost_per_1k: f64,
    /// Cost per 1K reasoning tokens (if different from output tokens)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_cost_per_1k: Option<f64>,
    /// Cost per 1K prompt tokens read from the provider's cache (input rate
    /// when unknown)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_cost_per_1k: Option<f64>,
    /// Cost per 1K prompt tokens written to the provider's cache (input rate
    /// when unknown)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_cost_per_1k: Option<f64>,
    /// Currency (e.g., "USD")
    pub currency: String,
}

impl PricingInfo {
    /// Creates a free pricing info (for local models like Ollama)
    pub fn free() -> Self {
        Self {
            input_cost_per_1k: 0.0,
            output_cost_per_1k: 0.0,
            reasoning_cost_per_1k: None,
            cache_read_cost_per_1k: None,
            cache_write_cost_per_1k: None,
            currency: "USD".to_string(),
        }
    }

    /// Cost of the prompt side of `usage`. `prompt_tokens` is the whole
    /// prompt; cached reads (`cache_read_tokens`, else `cached_tokens`) and
    /// cache writes (`cache_creation_tokens`) are parts of it charged at
    /// their own rates.
    pub fn input_cost(&self, usage: &TokenUsage) -> f64 {
        let details = usage.prompt_tokens_details.as_ref();
        let read = details
            .and_then(|d| d.cache_read_tokens.or(d.cached_tokens))
            .unwrap_or(0) as u64;
        let write = details.and_then(|d| d.cache_creation_tokens).unwrap_or(0) as u64;
        let prompt = usage.prompt_tokens as u64;
        // Never charge more cache tokens than the prompt has
        let read = read.min(prompt);
        let write = write.min(prompt - read);
        // Native Anthropic reports the one-hour share separately. Its verified
        // rate is 2x base input, rather than the five-minute 1.25x write rate.
        let one_hour = details
            .and_then(|d| d.anthropic_cache_creation_1h_tokens)
            .unwrap_or(0) as u64;
        let one_hour = one_hour.min(write);
        let uncached = prompt - read - write;
        let per_token = |per_1k: f64| per_1k / 1000.0;
        uncached as f64 * per_token(self.input_cost_per_1k)
            + read as f64
                * per_token(
                    self.cache_read_cost_per_1k
                        .unwrap_or(self.input_cost_per_1k),
                )
            + one_hour as f64 * per_token(self.input_cost_per_1k * 2.0)
            + (write - one_hour) as f64
                * per_token(
                    self.cache_write_cost_per_1k
                        .unwrap_or(self.input_cost_per_1k),
                )
    }

    /// Cost of the completion side of `usage`. Reasoning tokens are part
    /// of `completion_tokens` and charged at the reasoning rate when one is
    /// set.
    pub fn output_cost(&self, usage: &TokenUsage) -> f64 {
        let completion = usage.completion_tokens as u64;
        let reasoning = usage
            .completion_tokens_details
            .as_ref()
            .and_then(|d| d.reasoning_tokens.or(d.thinking_tokens))
            .unwrap_or(0) as u64;
        let reasoning = reasoning.min(completion);
        let reasoning_rate = self
            .reasoning_cost_per_1k
            .unwrap_or(self.output_cost_per_1k);
        (completion - reasoning) as f64 * self.output_cost_per_1k / 1000.0
            + reasoning as f64 * reasoning_rate / 1000.0
    }

    /// Total cost of `usage`.
    pub fn cost(&self, usage: &TokenUsage) -> f64 {
        self.input_cost(usage) + self.output_cost(usage)
    }
}

/// Provider health status
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProviderHealth {
    /// Current health status
    pub status: HealthStatus,
    /// Response latency in milliseconds (if available)
    pub latency_ms: Option<u64>,
    /// When the health check was performed
    pub last_checked: DateTime<Utc>,
    /// Error message if unhealthy
    pub error_message: Option<String>,
}

/// Health status enum
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Unhealthy,
}

/// Policy result computed before compression and retained through a tool cycle.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PreComputedRouting {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_config_fingerprint: Option<String>,
    pub route: String,
    pub source: String,
    pub reason: String,
    pub probabilities: std::collections::BTreeMap<String, f64>,
    pub latency_ms: u64,
    pub policy_version: u32,
    pub context_omitted: u64,
    #[serde(default)]
    pub classifier_cost_usd: Option<f64>,
    #[serde(default)]
    pub classifier_cost_estimated: Option<bool>,
}

/// Chat completion request (OpenAI-compatible format)
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompletionRequest {
    /// Model to use
    pub model: String,
    /// Array of messages
    pub messages: Vec<ChatMessage>,
    /// Temperature (0.0 to 2.0)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Maximum tokens to generate
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Whether to stream the response
    #[serde(default)]
    pub stream: bool,
    /// Top-p sampling
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    /// Frequency penalty
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f32>,
    /// Presence penalty
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f32>,
    /// Stop sequences
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,

    // Extended parameters (Phase 1)
    /// Top-k sampling
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    /// Seed for deterministic generation
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Repetition penalty
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repetition_penalty: Option<f32>,
    /// Provider-specific extensions (Phase 3)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<std::collections::HashMap<String, serde_json::Value>>,

    // Tool calling (Bug #4 fix)
    /// Tool definitions for function calling
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
    /// Tool choice mode (auto, none, or specific function)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,

    // Response format (Bug #7 fix)
    /// Response format specification for structured outputs
    /// Note: Providers should enforce this using their native JSON mode or structured output features
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,

    // Log probabilities (Bug #6 fix)
    /// Whether to return log probabilities of the output tokens
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logprobs: Option<bool>,
    /// Number of most likely tokens to return at each position (0-20)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_logprobs: Option<u32>,

    // Additional OpenAI-compatible parameters (pass-through)
    /// Number of completions to generate (default: 1)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    /// Modify token likelihoods by token ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logit_bias: Option<std::collections::HashMap<String, f32>>,
    /// Allow concurrent function calling
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Latency tier selection ("auto", "default")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Store for distillation/evaluation
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Developer-defined tags
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::HashMap<String, String>>,
    /// Output modalities: ["text"], ["text", "audio"]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modalities: Option<Vec<String>>,
    /// Audio output configuration (voice, format)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<serde_json::Value>,
    /// Predicted output for faster generation
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prediction: Option<serde_json::Value>,
    /// Reasoning effort level (low/medium/high) for reasoning models
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,

    /// Pre-computed policy routing (set by chat pipeline, never serialized)
    #[serde(skip)]
    pub pre_computed_routing: Option<PreComputedRouting>,

    /// Native Messages history is never deserialized from Chat input or sent
    /// as a vendor extension. The Messages ingress installs it after scanning.
    #[serde(skip)]
    pub native_messages: Option<Box<messages::MessagesContext>>,
    /// Derived by gateway ingress, never accepted from CompletionRequest JSON.
    #[serde(skip)]
    pub server_tools: Option<Box<server_tools::ServerToolsContext>>,
    /// Protected document provenance survives routing but never enters wire JSON.
    #[serde(skip)]
    pub documents: Option<Box<documents::DocumentContext>>,
}

impl CompletionRequest {
    pub fn endpoint_type(&self) -> EndpointType {
        if self.native_messages.is_some() {
            EndpointType::Messages
        } else {
            EndpointType::Chat
        }
    }

    /// Consume LocalRouter-only control metadata before forwarding upstream.
    pub fn without_routing_metadata(mut self) -> Self {
        if let Some(extensions) = self.extensions.as_mut() {
            extensions.remove(session::EXTENSION);
            extensions.remove(session::CONTROL_TOKEN);
            extensions.remove(replay::EXTENSION);
            extensions.remove(response_cache::SCOPE);
            extensions.remove(response_cache::EXTENSION);
            extensions.remove(privacy::INTERNAL_EXTENSION);
            extensions.remove(privacy::ROUTE_CLIENT_EXTENSION);
            extensions.remove(server_tools::INGRESS_EXTENSION);
            extensions.remove(documents::OPTIONS_EXTENSION);
            extensions.remove(documents::PROVENANCE_EXTENSION);
            extensions.remove(documents::METADATA_EXTENSION);
            if extensions.is_empty() {
                self.extensions = None;
            }
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.remove("localrouter.mode");
            if metadata.is_empty() {
                self.metadata = None;
            }
        }
        self
    }

    /// A non-streaming request with only a model and messages set.
    pub fn new(model: impl Into<String>, messages: Vec<ChatMessage>) -> Self {
        Self {
            model: model.into(),
            messages,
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
}

/// Tool definition for function calling
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Tool {
    #[serde(rename = "type")]
    pub tool_type: String,
    pub function: FunctionDefinition,
}

/// Function definition for tools
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FunctionDefinition {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: serde_json::Value,
    /// Strict schema adherence (OpenAI structured tool calls). `None` when
    /// the client did not say, which Chat Completions treats as non-strict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// Function name for tool choice
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FunctionName {
    pub name: String,
}

/// Tool choice mode
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum ToolChoice {
    /// Auto mode - let the model decide
    Auto(String),
    /// Specific tool selection
    Specific {
        #[serde(rename = "type")]
        tool_type: String,
        function: FunctionName,
    },
}

impl ToolChoice {
    /// Returns true if this represents `tool_choice: "none"` (disable tool use).
    pub fn is_none_mode(&self) -> bool {
        matches!(self, ToolChoice::Auto(s) if s == "none")
    }
}

/// Tool call in the assistant's response
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ToolCall {
    /// Unique ID for this tool call
    pub id: String,
    /// Type of tool (always "function" for now)
    #[serde(rename = "type")]
    pub tool_type: String,
    /// Function call details
    pub function: FunctionCall,
}

/// Function call details
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FunctionCall {
    /// Function name
    pub name: String,
    /// Function arguments (JSON string)
    pub arguments: String,
}

/// OpenAI's `response_format`: the form of the answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    try_from = "ReceivedResponseFormat"
)]
pub enum ResponseFormat {
    /// Plain text, as without a `response_format`
    Text,
    /// Any valid JSON object
    JsonObject,
    /// JSON that conforms to a schema
    JsonSchema { json_schema: JsonSchemaFormat },
}

/// The schema of a `json_schema` response format
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JsonSchemaFormat {
    /// Letters, digits, underscores and dashes, at most 64
    #[serde(default = "JsonSchemaFormat::default_name")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The JSON Schema
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub schema: Option<serde_json::Value>,
    /// Whether the provider must hold the answer to the schema exactly
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

impl JsonSchemaFormat {
    /// The name sent for a schema that came without one: OpenAI requires it.
    fn default_name() -> String {
        "response".to_string()
    }

    /// The format for `schema`, with a stand-in name and `strict` left open.
    pub fn of(schema: serde_json::Value) -> Self {
        Self {
            name: Self::default_name(),
            description: None,
            schema: Some(schema),
            strict: None,
        }
    }
}

/// [`ResponseFormat`] as clients send it: the parts of a `json_schema` are
/// also taken from beside `type`, where the Responses API has them.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ReceivedResponseFormat {
    Text,
    JsonObject,
    JsonSchema {
        json_schema: Option<JsonSchemaFormat>,
        #[serde(flatten)]
        flat: Box<JsonSchemaFormat>,
    },
}

impl TryFrom<ReceivedResponseFormat> for ResponseFormat {
    type Error = &'static str;

    fn try_from(received: ReceivedResponseFormat) -> Result<Self, Self::Error> {
        Ok(match received {
            ReceivedResponseFormat::Text => Self::Text,
            ReceivedResponseFormat::JsonObject => Self::JsonObject,
            ReceivedResponseFormat::JsonSchema { json_schema, flat } => Self::JsonSchema {
                json_schema: json_schema
                    .or_else(|| flat.schema.is_some().then_some(*flat))
                    .ok_or("missing field `json_schema`")?,
            },
        })
    }
}

/// Image URL for multimodal messages
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImageUrl {
    pub url: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Content part for multimodal messages
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
    File { file: documents::FileInput },
}

/// Message content - either simple text or multimodal parts
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum ChatMessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl ChatMessageContent {
    /// Extract text content from the message, ignoring images
    pub fn as_text(&self) -> String {
        match self {
            ChatMessageContent::Text(text) => text.clone(),
            ChatMessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Text { text } => Some(text.clone()),
                    ContentPart::ImageUrl { .. } | ContentPart::File { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    /// Check if this message contains any images
    pub fn has_images(&self) -> bool {
        match self {
            ChatMessageContent::Text(_) => false,
            ChatMessageContent::Parts(parts) => parts
                .iter()
                .any(|part| matches!(part, ContentPart::ImageUrl { .. })),
        }
    }

    /// Get a reference to text content as a string slice
    /// For multimodal content, extracts and concatenates text parts
    pub fn as_str(&self) -> std::borrow::Cow<'_, str> {
        match self {
            ChatMessageContent::Text(text) => std::borrow::Cow::Borrowed(text.as_str()),
            ChatMessageContent::Parts(_) => std::borrow::Cow::Owned(self.as_text()),
        }
    }

    /// Check if the content is empty (no text or images)
    pub fn is_empty(&self) -> bool {
        match self {
            ChatMessageContent::Text(text) => text.is_empty(),
            ChatMessageContent::Parts(parts) => parts.is_empty(),
        }
    }
}

impl Default for ChatMessageContent {
    fn default() -> Self {
        ChatMessageContent::Text(String::new())
    }
}

/// Deserialize `content` tolerating a `null` or absent value.
///
/// OpenAI (and OpenAI-compatible) providers return `"content": null` on an
/// assistant message that carries `tool_calls`. `content` is a required,
/// non-optional field, so without this a non-streaming `.json()` decode of
/// such a response fails with "error decoding response body" (surfaced to
/// clients as a 502). We map `null`/missing to empty text — the assistant
/// turn's signal lives in `tool_calls`, not `content`. The streaming path
/// already tolerates this because its delta `content` is `Option<String>`.
fn deserialize_nullable_content<'de, D>(deserializer: D) -> Result<ChatMessageContent, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<ChatMessageContent>::deserialize(deserializer)?.unwrap_or_default())
}

/// Chat message
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChatMessage {
    /// Role (system, user, assistant, tool)
    pub role: String,
    /// Message content (text or multimodal)
    #[serde(default, deserialize_with = "deserialize_nullable_content")]
    pub content: ChatMessageContent,
    /// Tool calls made by the assistant (only for assistant role)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// Tool call ID (only for tool role)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Function name (deprecated, use tool_calls instead)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Reasoning/thinking content from reasoning models (e.g., Qwen3, DeepSeek-R1, o1)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    /// Provider URL citations, preserved in their native annotation shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Vec<Object>>)]
    pub annotations: Option<Vec<serde_json::Value>>,
}

/// Chat completion response
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompletionResponse {
    /// Response ID
    pub id: String,
    /// Object type ("chat.completion")
    pub object: String,
    /// Creation timestamp
    pub created: i64,
    /// Model used
    pub model: String,
    /// Provider name
    pub provider: String,
    /// Response choices
    pub choices: Vec<CompletionChoice>,
    /// Token usage information
    pub usage: TokenUsage,
    /// Model version identifier
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_fingerprint: Option<String>,
    /// Tier used for request
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Provider-specific extensions (Phase 3)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<std::collections::HashMap<String, serde_json::Value>>,
    /// Legacy response field, retained for historical readers; no longer produced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routellm_win_rate: Option<f32>,
    /// Per-iteration token usage breakdown (only present when multiple LLM calls were made)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_usage_entries: Option<Vec<TokenUsage>>,
}

/// Completion choice
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompletionChoice {
    /// Choice index
    pub index: u32,
    /// Message content
    pub message: ChatMessage,
    /// Finish reason ("stop", "length", "content_filter", "tool_calls")
    pub finish_reason: Option<String>,
    /// Log probability information for the choice
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logprobs: Option<Logprobs>,
}

/// Log probability information for tokens
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Logprobs {
    /// List of message content tokens with log probability information
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<TokenLogprob>>,
}

impl Logprobs {
    /// Parse `choices[].logprobs` from a provider response.
    ///
    /// Accepts the OpenAI chat format (`{"content": [{token, logprob,
    /// top_logprobs: [{token, logprob}]}]}`) and the legacy/completions
    /// format used by Together and others (`{"tokens": [..],
    /// "token_logprobs": [..], "top_logprobs": [{token: logprob}, ..]}`).
    /// Returns `None` for null, empty, or unrecognized values.
    pub fn from_wire(value: &serde_json::Value) -> Option<Self> {
        if value.is_null() {
            return None;
        }
        if value.get("content").is_some() {
            return serde_json::from_value::<Logprobs>(value.clone())
                .ok()
                .filter(|l| l.content.as_ref().is_some_and(|c| !c.is_empty()));
        }
        let tokens = value.get("tokens")?.as_array()?;
        let token_logprobs = value.get("token_logprobs").and_then(|v| v.as_array());
        let top = value.get("top_logprobs").and_then(|v| v.as_array());
        let content: Vec<TokenLogprob> = tokens
            .iter()
            .enumerate()
            .filter_map(|(i, tok)| {
                let token = tok.as_str()?.to_string();
                let logprob = token_logprobs
                    .and_then(|l| l.get(i))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let top_logprobs = top
                    .and_then(|t| t.get(i))
                    .and_then(|m| m.as_object())
                    .map(|m| {
                        m.iter()
                            .filter_map(|(t, lp)| {
                                Some(TopLogprob {
                                    token: t.clone(),
                                    logprob: lp.as_f64()?,
                                    bytes: None,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some(TokenLogprob {
                    token,
                    logprob,
                    bytes: None,
                    top_logprobs,
                })
            })
            .collect();
        (!content.is_empty()).then_some(Logprobs {
            content: Some(content),
        })
    }
}

/// Log probability information for a single token
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TokenLogprob {
    /// The token
    pub token: String,
    /// The log probability of this token
    pub logprob: f64,
    /// A list of integers representing the UTF-8 bytes of the token
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<Vec<u8>>,
    /// List of the most likely tokens and their log probabilities
    pub top_logprobs: Vec<TopLogprob>,
}

/// Top alternative token with log probability
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TopLogprob {
    /// The token
    pub token: String,
    /// The log probability of this token
    pub logprob: f64,
    /// A list of integers representing the UTF-8 bytes of the token
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<Vec<u8>>,
}

/// Token usage information
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TokenUsage {
    /// Number of prompt tokens
    pub prompt_tokens: u32,
    /// Number of completion tokens
    pub completion_tokens: u32,
    /// Total tokens
    pub total_tokens: u32,
    /// Detailed prompt token breakdown (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    /// Detailed completion token breakdown (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
}

/// Rough token estimates (about 4 characters per token), used only when
/// an upstream reports no usage.
pub mod usage_estimate {
    use super::{ChatMessage, ChatMessageContent, CompletionChunk, ContentPart, Tool};

    /// Tokens charged for an image part (OpenAI's low-detail figure).
    const IMAGE_TOKENS: u64 = 85;
    /// Per-message framing overhead.
    const PER_MESSAGE_TOKENS: u64 = 4;

    pub fn chars_to_tokens(chars: u64) -> u64 {
        chars.div_ceil(4)
    }

    /// The whole prompt: every message (text, image parts, tool calls and
    /// results) plus tool definitions, as the upstream bills it.
    pub fn prompt_tokens(messages: &[ChatMessage], tools: Option<&[Tool]>) -> u64 {
        let mut chars: u64 = 0;
        let mut tokens: u64 = 0;
        for m in messages {
            tokens += PER_MESSAGE_TOKENS;
            match &m.content {
                ChatMessageContent::Text(t) => chars += t.len() as u64,
                ChatMessageContent::Parts(parts) => {
                    for p in parts {
                        match p {
                            ContentPart::Text { text } => chars += text.len() as u64,
                            ContentPart::ImageUrl { .. } => tokens += IMAGE_TOKENS,
                            // Opaque files have no text-token estimate. Native
                            // document dispatch requires authoritative usage.
                            ContentPart::File { .. } => {}
                        }
                    }
                }
            }
            for call in m.tool_calls.iter().flatten() {
                chars += (call.function.name.len() + call.function.arguments.len()) as u64;
            }
            if let Some(r) = &m.reasoning_content {
                chars += r.len() as u64;
            }
        }
        for t in tools.unwrap_or_default() {
            chars += t.function.name.len() as u64
                + t.function.description.as_deref().map_or(0, str::len) as u64
                + t.function.parameters.to_string().len() as u64;
        }
        tokens + chars_to_tokens(chars)
    }

    /// Generated characters in one stream chunk: text, reasoning, and tool
    /// call names and arguments (a tool-call-only turn still has output).
    pub fn chunk_output_chars(chunk: &CompletionChunk) -> u64 {
        chunk
            .choices
            .iter()
            .map(|c| {
                let d = &c.delta;
                d.content.as_deref().map_or(0, str::len) as u64
                    + d.reasoning_content.as_deref().map_or(0, str::len) as u64
                    + d.tool_calls
                        .iter()
                        .flatten()
                        .map(|t| {
                            t.function.as_ref().map_or(0, |f| {
                                f.name.as_deref().map_or(0, str::len)
                                    + f.arguments.as_deref().map_or(0, str::len)
                            }) as u64
                        })
                        .sum::<u64>()
            })
            .sum()
    }
}

/// Detailed breakdown of prompt token usage
///
/// Used to track advanced token metrics like prompt caching.
/// All fields are optional to maintain compatibility across providers.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PromptTokensDetails {
    /// Verified native Anthropic one-hour cache writes (part of creation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_cache_creation_1h_tokens: Option<u32>,
    /// Number of cached tokens (tokens already in cache)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u32>,
    /// Number of tokens written to cache (cache creation)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u32>,
    /// Number of tokens read from cache (cache hits)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u32>,
}

/// Detailed breakdown of completion token usage
///
/// Used to track special token types like reasoning tokens, thinking tokens, and audio tokens.
/// All fields are optional to maintain compatibility across providers.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompletionTokensDetails {
    /// Number of reasoning tokens (e.g., OpenAI o1 series)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
    /// Number of thinking tokens (e.g., Anthropic extended thinking)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_tokens: Option<u32>,
    /// Number of audio tokens (for TTS/STT models)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_tokens: Option<u32>,
}

/// Streaming completion chunk
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompletionChunk {
    /// Chunk ID
    pub id: String,
    /// Object type ("chat.completion.chunk")
    pub object: String,
    /// Creation timestamp
    pub created: i64,
    /// Model used
    pub model: String,
    /// Chunk choices
    pub choices: Vec<ChunkChoice>,
    /// Provider-specific extensions (Phase 3)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<std::collections::HashMap<String, serde_json::Value>>,
    /// Token usage reported by the upstream, usually on the last chunk (or
    /// on a usage-only chunk with no choices). Cumulative for the response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Provider instance that served the stream, stamped by the router.
    #[serde(skip)]
    pub provider: Option<String>,
}

impl CompletionChunk {
    /// The usage the upstream reported on this chunk: `usage`, else an
    /// OpenAI-shaped `extensions.usage` (`prompt_tokens` /
    /// `completion_tokens`, where some providers leave it). Never both, so
    /// a chunk carrying the same report twice counts once.
    pub fn reported_usage(&self) -> Option<TokenUsage> {
        self.usage.clone().or_else(|| {
            self.extensions
                .as_ref()
                .and_then(|ext| ext.get("usage"))
                .and_then(usage_from_extension)
        })
    }
}

#[cfg(test)]
mod reported_usage_tests {
    use super::*;

    fn chunk(usage: Option<TokenUsage>, extension: Option<serde_json::Value>) -> CompletionChunk {
        CompletionChunk {
            id: "c".into(),
            object: "chat.completion.chunk".into(),
            created: 0,
            model: "m".into(),
            choices: vec![],
            extensions: extension.map(|u| [("usage".to_string(), u)].into_iter().collect()),
            usage,
            provider: None,
        }
    }

    fn usage(prompt: u32, completion: u32) -> TokenUsage {
        TokenUsage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt + completion,
            prompt_tokens_details: None,
            completion_tokens_details: None,
        }
    }

    #[test]
    fn usage_field_wins_over_the_extension_and_is_never_added_to_it() {
        let both = chunk(
            Some(usage(3, 4)),
            Some(serde_json::json!({"prompt_tokens": 3, "completion_tokens": 4})),
        );
        let got = both.reported_usage().unwrap();
        assert_eq!((got.prompt_tokens, got.completion_tokens), (3, 4));
    }

    #[test]
    fn openai_shaped_extension_usage_is_read() {
        let got = chunk(
            None,
            Some(
                serde_json::json!({"prompt_tokens": 7, "completion_tokens": 2,
                "completion_tokens_details": {"reasoning_tokens": 1}}),
            ),
        )
        .reported_usage()
        .unwrap();
        assert_eq!(
            (got.prompt_tokens, got.completion_tokens, got.total_tokens),
            (7, 2, 9)
        );
        assert_eq!(
            got.completion_tokens_details.unwrap().reasoning_tokens,
            Some(1)
        );
    }

    #[test]
    fn other_shapes_and_absent_usage_are_none() {
        // Anthropic's cache breakdown shape is not a usage report here.
        let anthropic = chunk(
            None,
            Some(serde_json::json!({"input_tokens": 5, "cache_read_input_tokens": 9})),
        );
        assert!(anthropic.reported_usage().is_none());
        assert!(chunk(None, None).reported_usage().is_none());
    }
}

/// Usage a provider left in `extensions.usage` (OpenAI wire shape). Other
/// shapes (e.g. Anthropic's `input_tokens`) are not usage in this sense.
fn usage_from_extension(v: &serde_json::Value) -> Option<TokenUsage> {
    let count = |key: &str| {
        v.get(key)
            .and_then(serde_json::Value::as_u64)
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
    };
    let prompt_tokens = count("prompt_tokens")?;
    let completion_tokens = count("completion_tokens").unwrap_or(0);
    let reasoning = v
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(serde_json::Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    Some(TokenUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens: prompt_tokens.saturating_add(completion_tokens),
        prompt_tokens_details: None,
        completion_tokens_details: reasoning.map(|r| CompletionTokensDetails {
            reasoning_tokens: Some(r),
            thinking_tokens: None,
            audio_tokens: None,
        }),
    })
}

/// Streaming chunk choice
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChunkChoice {
    /// Choice index
    pub index: u32,
    /// Delta content
    pub delta: ChunkDelta,
    /// Finish reason (present in final chunk)
    pub finish_reason: Option<String>,
}

/// Delta content in streaming chunk
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChunkDelta {
    /// Role (only in first chunk)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Content delta
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Tool calls delta (for streaming tool calls)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallDelta>>,
    /// Reasoning/thinking content delta from reasoning models
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    /// Provider URL citations, preserved in their native annotation shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Vec<Object>>)]
    pub annotations: Option<Vec<serde_json::Value>>,
}

/// Tool call delta for streaming
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ToolCallDelta {
    pub index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub tool_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<FunctionCallDelta>,
}

/// Tool calls one answer may hold. Their number comes from the upstream, and a
/// list is kept up to the highest index.
pub const MAX_STREAMED_TOOL_CALLS: usize = 1024;

impl ToolCallDelta {
    /// Where the call belongs in a list of the answer's calls; `None` when the
    /// index is out of range (see [`MAX_STREAMED_TOOL_CALLS`]).
    pub fn slot(&self) -> Option<usize> {
        usize::try_from(self.index)
            .ok()
            .filter(|index| *index < MAX_STREAMED_TOOL_CALLS)
    }
}

/// Function call delta for streaming
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FunctionCallDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

// ==================== EMBEDDING TYPES ====================

/// Embedding request
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmbeddingRequest {
    /// Model to use for embeddings
    pub model: String,
    /// Input text(s) to embed
    pub input: EmbeddingInput,
    /// Encoding format for the embeddings
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding_format: Option<EncodingFormat>,
    /// Custom dimensions (if supported by model)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
    /// User identifier for tracking
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// Input for embedding request (can be single string, array of strings, or token arrays)
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum EmbeddingInput {
    /// Single text string
    Single(String),
    /// Multiple text strings
    Multiple(Vec<String>),
    /// Pre-tokenized input
    Tokens(Vec<Vec<u32>>),
}

/// Encoding format asked of a provider. Embeddings are floats everywhere in
/// LocalRouter; the embeddings route encodes them for a client that wants
/// base64.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum EncodingFormat {
    /// Floating point array
    Float,
}

/// Embedding response
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmbeddingResponse {
    /// Object type ("list")
    pub object: String,
    /// Array of embeddings
    pub data: Vec<Embedding>,
    /// Model used
    pub model: String,
    /// Token usage information
    pub usage: EmbeddingUsage,
}

/// Single embedding
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Embedding {
    /// Object type ("embedding")
    pub object: String,
    /// Embedding vector
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    /// Index in the input array
    pub index: usize,
}

/// Token usage for embeddings
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmbeddingUsage {
    /// Number of prompt tokens
    pub prompt_tokens: u32,
    /// Total tokens (same as prompt_tokens for embeddings)
    pub total_tokens: u32,
}

// ==================== Image Generation ====================

/// Image generation request
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImageGenerationRequest {
    /// The model to use (e.g., "dall-e-3", "dall-e-2")
    pub model: String,
    /// The text prompt describing the image to generate
    pub prompt: String,
    /// Number of images to generate (1-10)
    #[serde(default = "default_image_n")]
    pub n: Option<u32>,
    /// Size of generated images (e.g., "1024x1024")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Quality level ("standard" or "hd", DALL-E 3 only)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// Style ("vivid" or "natural", DALL-E 3 only)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// Response format ("url" or "b64_json")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// User identifier for tracking
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

fn default_image_n() -> Option<u32> {
    Some(1)
}

/// Image generation response
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImageGenerationResponse {
    /// Unix timestamp of creation
    pub created: i64,
    /// Array of generated images
    pub data: Vec<GeneratedImage>,
}

/// An uploaded image (reference image or mask) for an image edit.
#[derive(Debug, Clone)]
pub struct ImageInput {
    pub data: Vec<u8>,
    pub file_name: String,
    /// MIME type, e.g. `image/png`.
    pub content_type: String,
}

/// Image edit request (POST /v1/images/edits).
#[derive(Debug, Clone)]
pub struct ImageEditRequest {
    pub model: String,
    pub prompt: String,
    /// Reference images, in order (at least one).
    pub images: Vec<ImageInput>,
    /// Optional mask: transparent areas are edited.
    pub mask: Option<ImageInput>,
    pub n: Option<u32>,
    pub size: Option<String>,
    pub response_format: Option<String>,
    pub user: Option<String>,
}

/// Single generated image
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GeneratedImage {
    /// URL of the generated image (if response_format is "url")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Base64-encoded image data (if response_format is "b64_json")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b64_json: Option<String>,
    /// The revised prompt (DALL-E 3 may modify the prompt)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
}

// ==================== Audio Types ====================

/// Audio transcription request (Speech-to-Text)
#[derive(Debug, Clone)]
pub struct AudioTranscriptionRequest {
    /// The audio file data
    pub file: Vec<u8>,
    /// Original filename of the audio file
    pub file_name: String,
    /// The model to use (e.g., "whisper-1")
    pub model: String,
    /// The language of the audio in ISO-639-1 format
    pub language: Option<String>,
    /// Optional prompt to guide the model's style
    pub prompt: Option<String>,
    /// Response format: json, text, srt, verbose_json, vtt
    pub response_format: Option<String>,
    /// Sampling temperature (0 to 1)
    pub temperature: Option<f32>,
    /// Timestamp granularities: word, segment
    pub timestamp_granularities: Option<Vec<String>>,
}

/// Audio transcription response
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AudioTranscriptionResponse {
    /// The transcribed text
    pub text: String,
    /// The task type (always "transcribe")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The detected language
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The duration of the audio in seconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Word-level timestamps (when requested)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<TranscriptionWord>>,
    /// Segment-level timestamps (when requested)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<TranscriptionSegment>>,
}

/// Word with timestamp from transcription
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TranscriptionWord {
    pub word: String,
    pub start: f64,
    pub end: f64,
}

/// Segment with timestamp from transcription
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TranscriptionSegment {
    pub id: u32,
    pub seek: u32,
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub tokens: Vec<u32>,
    pub temperature: f64,
    pub avg_logprob: f64,
    pub compression_ratio: f64,
    pub no_speech_prob: f64,
}

/// Audio translation request (Speech-to-English)
#[derive(Debug, Clone)]
pub struct AudioTranslationRequest {
    /// The audio file data
    pub file: Vec<u8>,
    /// Original filename of the audio file
    pub file_name: String,
    /// The model to use (e.g., "whisper-1")
    pub model: String,
    /// Optional prompt to guide the model's style
    pub prompt: Option<String>,
    /// Response format: json, text, srt, verbose_json, vtt
    pub response_format: Option<String>,
    /// Sampling temperature (0 to 1)
    pub temperature: Option<f32>,
}

/// Audio translation response (same structure as transcription)
pub type AudioTranslationResponse = AudioTranscriptionResponse;

/// Text-to-Speech request
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SpeechRequest {
    /// The model to use (e.g., "tts-1", "tts-1-hd")
    pub model: String,
    /// The text to synthesize (max 4096 characters)
    pub input: String,
    /// The voice to use (alloy, echo, fable, onyx, nova, shimmer)
    pub voice: String,
    /// Audio output format: mp3, opus, aac, flac, wav, pcm
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// Speech speed (0.25 to 4.0)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
}

/// Text-to-Speech response (binary audio data)
#[derive(Debug)]
pub struct SpeechResponse {
    /// The raw audio data
    pub audio_data: Vec<u8>,
    /// The content type (e.g., "audio/mpeg", "audio/opus")
    pub content_type: String,
}

// ==================== FEATURE ENDPOINT MATRIX BUILDER ====================

/// Helper to create a MatrixCell.
fn cell(support: SupportLevel, notes: Option<&str>) -> MatrixCell {
    MatrixCell {
        support,
        notes: notes.map(|s| s.to_string()),
    }
}

/// Build the static feature × endpoint × client mode matrix.
/// This is hardcoded data that doesn't change per provider.
pub fn build_feature_endpoint_matrix() -> FeatureEndpointMatrix {
    use SupportLevel::*;

    let endpoints = vec![
        "Chat".into(),
        "Completions".into(),
        "Embeddings".into(),
        "Images".into(),
        "Audio".into(),
        "Moderations".into(),
        "Responses".into(),
        "Batches".into(),
        "Realtime".into(),
    ];

    let client_modes = vec![
        "LLM Only".into(),
        "MCP Only".into(),
        "MCP & LLM".into(),
        "MCP via LLM".into(),
    ];

    //                          Chat       Compl      Embed      Images     Audio      Mod        Resp       Batches    Realtime
    let feature_rows = vec![
        FeatureEndpointRow {
            feature_name: "Guardrails".into(),
            cells: vec![
                cell(Supported, None),
                cell(Supported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(Translated, Some("Via translation to chat completions")),
                cell(
                    Partial,
                    Some("Sequential validation before native submission; text subset only"),
                ),
                cell(NotSupported, None),
            ],
        },
        FeatureEndpointRow {
            feature_name: "Prompt Compression".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(Translated, Some("Via translation to chat completions")),
                cell(
                    NotSupported,
                    Some("Native batches preserve the approved snapshot"),
                ),
                cell(NotSupported, None),
            ],
        },
        FeatureEndpointRow {
            feature_name: "JSON Repair".into(),
            cells: vec![
                cell(Supported, None),
                cell(Supported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(Translated, Some("Via translation to chat completions")),
                cell(NotSupported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureEndpointRow {
            feature_name: "Decision Routing".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureEndpointRow {
            feature_name: "Secret Scanning".into(),
            cells: vec![
                cell(Supported, None),
                cell(Supported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(
                    Partial,
                    Some("TTS input text only; audio binary not scannable"),
                ),
                cell(NotSupported, None),
                cell(Translated, Some("Via translation to chat completions")),
                cell(
                    Partial,
                    Some("Sequential validation of supported native text payloads"),
                ),
                cell(NotSupported, None),
            ],
        },
        FeatureEndpointRow {
            feature_name: "Rate Limiting".into(),
            cells: vec![
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Partial, Some("Connection-time only, no per-message")),
            ],
        },
        FeatureEndpointRow {
            feature_name: "Model Firewall".into(),
            cells: vec![
                cell(Supported, None),
                cell(Supported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Partial, Some("Approve at batch creation time")),
                cell(Supported, None),
            ],
        },
        FeatureEndpointRow {
            feature_name: "Generation Tracking".into(),
            cells: vec![
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Partial, Some("Per-session aggregation")),
            ],
        },
        FeatureEndpointRow {
            feature_name: "Cost Calculation".into(),
            cells: vec![
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
    ];

    //                                        LLM Only   MCP Only   MCP&LLM    MCP via LLM
    let mode_rows = vec![
        FeatureModeRow {
            name: "Chat Completions".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Completions".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "Embeddings".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "Image Generation".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "Audio (STT/TTS)".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "Moderations".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "Responses API".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "Batch Processing".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "Realtime".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "MCP Gateway".into(),
            cells: vec![
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "MCP WebSocket".into(),
            cells: vec![
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(NotSupported, None),
            ],
        },
        FeatureModeRow {
            name: "MCP → LLM Tools".into(),
            cells: vec![
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(NotSupported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Guardrails".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Prompt Compression".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "JSON Repair".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Decision Routing".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Secret Scanning".into(),
            cells: vec![
                cell(Supported, None),
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Context Management".into(),
            cells: vec![
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Catalog Compression".into(),
            cells: vec![
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
        FeatureModeRow {
            name: "Response RAG".into(),
            cells: vec![
                cell(NotSupported, None),
                cell(Supported, None),
                cell(Supported, None),
                cell(Supported, None),
            ],
        },
    ];

    FeatureEndpointMatrix {
        endpoints,
        client_modes,
        feature_rows,
        mode_rows,
    }
}

#[cfg(test)]
mod tests {

    /// The compatibility matrix must report what the server routes can do
    /// with each provider instance, from the same hooks those routes call.
    mod endpoint_matrix {
        use crate::gateway::GatewayKind;
        use crate::openai::OpenAIProvider;
        use crate::openai_compatible::OpenAICompatibleProvider;
        use crate::openrouter::OpenRouterProvider;
        use crate::systemone::{SystemOneFlavor, SystemOneProvider};
        use crate::{
            apply_moderation_hosting, ModelProvider, ModerationHosting, ProviderFeatureSupport,
            SupportLevel,
        };

        fn row(support: &ProviderFeatureSupport, endpoint: &str) -> (SupportLevel, String) {
            let rows: Vec<_> = support
                .endpoints
                .iter()
                .filter(|e| e.endpoint == endpoint)
                .collect();
            assert_eq!(rows.len(), 1, "exactly one row for {endpoint}");
            (
                rows[0].support.clone(),
                rows[0].notes.clone().unwrap_or_default(),
            )
        }

        fn level(support: &ProviderFeatureSupport, endpoint: &str) -> SupportLevel {
            row(support, endpoint).0
        }

        fn chatgpt_subscription() -> OpenAIProvider {
            OpenAIProvider::with_base_url(
                "subscription-token".into(),
                "https://chatgpt.com/backend-api/codex".into(),
            )
            .unwrap()
        }

        fn generic() -> OpenAICompatibleProvider {
            OpenAICompatibleProvider::new(
                "generic".into(),
                "https://gateway.example/v1".into(),
                Some("key".into()),
            )
        }

        fn providers() -> Vec<Box<dyn ModelProvider>> {
            vec![
                Box::new(OpenAIProvider::new("key".into())),
                Box::new(chatgpt_subscription()),
                Box::new(OpenRouterProvider::new("key".into())),
                Box::new(generic()),
                Box::new(
                    generic()
                        .with_gateway_preferences(GatewayKind::Llmgateway, Default::default())
                        .unwrap(),
                ),
                Box::new(SystemOneProvider::new(SystemOneFlavor::Laya, None, None).unwrap()),
            ]
        }

        #[test]
        fn openai_api_key_instance_reports_native_batches_and_realtime() {
            let support = OpenAIProvider::new("key".into()).get_feature_support("openai");
            assert_eq!(level(&support, "/v1/batches"), SupportLevel::Supported);
            assert_eq!(level(&support, "/v1/realtime"), SupportLevel::Supported);
            assert_eq!(level(&support, "/v1/responses"), SupportLevel::Translated);
            // Nothing is known about GuardRails here: no safety model.
            assert_eq!(
                level(&support, "/v1/moderations"),
                SupportLevel::NotSupported
            );
            assert!(row(&support, "/v1/moderations").1.contains("GuardRails"));
        }

        fn guardrails(models: &[(&str, &str, bool)]) -> lr_config::GuardrailsConfig {
            lr_config::GuardrailsConfig {
                safety_models: models
                    .iter()
                    .map(|(id, provider, enabled)| lr_config::SafetyModelConfig {
                        id: (*id).into(),
                        label: format!("{id} label"),
                        model_type: "llama_guard".into(),
                        enabled: *enabled,
                        provider_id: Some((*provider).into()),
                        model_name: Some("guard:1b".into()),
                        confidence_threshold: None,
                        enabled_categories: None,
                        prompt_template: None,
                        safe_indicator: None,
                        output_regex: None,
                        category_mapping: None,
                    })
                    .collect(),
                ..Default::default()
            }
        }

        #[test]
        fn moderation_hosting_follows_the_guardrails_configuration() {
            let config = guardrails(&[
                ("guard", "ollama", true),
                ("off", "openai", false),
                ("second", "ollama", true),
            ]);
            assert_eq!(
                ModerationHosting::from_config(&config, "ollama"),
                ModerationHosting::SafetyModels(vec!["guard label".into(), "second label".into()])
            );
            // A disabled safety model does not serve moderations.
            assert_eq!(
                ModerationHosting::from_config(&config, "openai"),
                ModerationHosting::NoSafetyModel
            );
            assert_eq!(
                ModerationHosting::from_config(&config, "groq"),
                ModerationHosting::NoSafetyModel
            );
            // A model without a model name never loads.
            let mut unnamed = guardrails(&[("guard", "ollama", true)]);
            unnamed.safety_models[0].model_name = None;
            assert_eq!(
                ModerationHosting::from_config(&unnamed, "ollama"),
                ModerationHosting::NoSafetyModel
            );
            let mut disabled = config.clone();
            disabled.moderation_api_enabled = false;
            assert_eq!(
                ModerationHosting::from_config(&disabled, "ollama"),
                ModerationHosting::EndpointDisabled
            );
        }

        #[test]
        fn moderations_row_is_translated_only_where_a_safety_model_runs() {
            let mut support = OpenAIProvider::new("key".into()).get_feature_support("openai");
            apply_moderation_hosting(
                &mut support,
                true,
                &ModerationHosting::SafetyModels(vec!["Llama Guard".into()]),
            );
            let (level_hosted, notes) = row(&support, "/v1/moderations");
            assert_eq!(level_hosted, SupportLevel::Translated);
            assert!(notes.contains("Llama Guard"), "{notes}");

            apply_moderation_hosting(&mut support, true, &ModerationHosting::EndpointDisabled);
            let (level_disabled, notes) = row(&support, "/v1/moderations");
            assert_eq!(level_disabled, SupportLevel::NotSupported);
            assert!(notes.contains("disabled"), "{notes}");

            // A provider without chat cannot host a safety model at all.
            apply_moderation_hosting(
                &mut support,
                false,
                &ModerationHosting::SafetyModels(vec!["x".into()]),
            );
            assert_eq!(
                level(&support, "/v1/moderations"),
                SupportLevel::NotSupported
            );
        }

        #[test]
        fn chatgpt_subscription_instance_reports_only_native_responses() {
            let support = chatgpt_subscription().get_feature_support("chatgpt");
            assert_eq!(level(&support, "/v1/responses"), SupportLevel::Supported);
            assert_eq!(level(&support, "/v1/batches"), SupportLevel::NotSupported);
            assert_eq!(level(&support, "/v1/realtime"), SupportLevel::NotSupported);
        }

        #[test]
        fn videos_row_says_which_follow_up_operations_exist() {
            let (support, notes) = row(
                &OpenAIProvider::new("key".into()).get_feature_support("openai"),
                "/v1/videos",
            );
            assert_eq!(support, SupportLevel::Supported);
            assert!(
                notes.contains("deleting finished videos is supported"),
                "{notes}"
            );
            assert!(notes.contains("cannot be cancelled"), "{notes}");

            let gateway = generic()
                .with_gateway_preferences(GatewayKind::Llmgateway, Default::default())
                .unwrap();
            let (support, notes) = row(&gateway.get_feature_support("gateway"), "/v1/videos");
            assert_eq!(support, SupportLevel::Supported);
            assert!(
                notes.contains("deleting videos is not available"),
                "{notes}"
            );

            let controlled = generic()
                .with_gateway_preferences(
                    GatewayKind::Llmgateway,
                    serde_json::from_value(serde_json::json!({"only": ["openai"]})).unwrap(),
                )
                .unwrap();
            let (support, notes) = row(&controlled.get_feature_support("gateway"), "/v1/videos");
            assert_eq!(support, SupportLevel::NotSupported);
            assert!(notes.contains("current configuration"), "{notes}");

            for (support, name) in [
                (generic().get_feature_support("generic"), "generic"),
                (
                    chatgpt_subscription().get_feature_support("chatgpt"),
                    "chatgpt",
                ),
            ] {
                assert_eq!(
                    level(&support, "/v1/videos"),
                    SupportLevel::NotSupported,
                    "{name}"
                );
            }
        }

        #[test]
        fn openrouter_reports_native_batches_without_realtime() {
            let support = OpenRouterProvider::new("key".into()).get_feature_support("openrouter");
            assert_eq!(level(&support, "/v1/batches"), SupportLevel::Supported);
            assert_eq!(level(&support, "/v1/realtime"), SupportLevel::NotSupported);
            assert_eq!(level(&support, "/v1/responses"), SupportLevel::Translated);
        }

        #[test]
        fn generic_compatible_instance_does_not_claim_unmapped_endpoints() {
            let support = generic().get_feature_support("generic");
            for endpoint in [
                "/v1/batches",
                "/v1/realtime",
                "/v1/audio/transcriptions",
                "/v1/audio/speech",
            ] {
                assert_eq!(
                    level(&support, endpoint),
                    SupportLevel::NotSupported,
                    "{endpoint}"
                );
            }
            assert_eq!(level(&support, "/v1/responses"), SupportLevel::Translated);
        }

        #[test]
        fn gateway_realtime_follows_the_instance_configuration() {
            let plain = generic()
                .with_gateway_preferences(GatewayKind::Llmgateway, Default::default())
                .unwrap();
            assert_eq!(
                level(&plain.get_feature_support("gateway"), "/v1/realtime"),
                SupportLevel::Supported
            );

            // Gateway controls have no realtime mapping, so the transport
            // refuses to build and the matrix must not advertise it.
            let controlled = generic()
                .with_gateway_preferences(
                    GatewayKind::Llmgateway,
                    serde_json::from_value(serde_json::json!({"only": ["openai"]})).unwrap(),
                )
                .unwrap();
            assert!(controlled.realtime_transport().is_err());
            let (support, notes) = row(&controlled.get_feature_support("gateway"), "/v1/realtime");
            assert_eq!(support, SupportLevel::NotSupported);
            assert!(notes.contains("current configuration"), "{notes}");
        }

        #[test]
        fn decision_only_provider_reports_none_of_the_chat_backed_endpoints() {
            let support = SystemOneProvider::new(SystemOneFlavor::Laya, None, None)
                .unwrap()
                .get_feature_support("laya");
            for endpoint in [
                "/v1/moderations",
                "/v1/responses",
                "/v1/batches",
                "/v1/realtime",
            ] {
                assert_eq!(
                    level(&support, endpoint),
                    SupportLevel::NotSupported,
                    "{endpoint}"
                );
            }
        }

        #[test]
        fn rows_agree_with_the_hooks_the_server_routes_use() {
            for provider in providers() {
                let support = provider.get_feature_support("instance");
                let name = provider.name().to_string();
                assert_eq!(
                    level(&support, "/v1/batches") == SupportLevel::Supported,
                    provider.native_batch_kind().is_some(),
                    "batches for {name}"
                );
                assert_eq!(
                    level(&support, "/v1/realtime") == SupportLevel::Supported,
                    provider.realtime_transport().ok().flatten().is_some(),
                    "realtime for {name}"
                );
                let responses = level(&support, "/v1/responses");
                if provider.supports_chat() {
                    assert_eq!(
                        responses,
                        provider.api_path_support("responses"),
                        "responses for {name}"
                    );
                } else {
                    assert_eq!(
                        responses,
                        SupportLevel::NotSupported,
                        "responses for {name}"
                    );
                }
                // Without GuardRails configuration no provider hosts one.
                assert_eq!(
                    level(&support, "/v1/moderations"),
                    SupportLevel::NotSupported,
                    "moderations for {name}"
                );
                assert_eq!(
                    level(&support, "/v1/audio/transcriptions") == SupportLevel::Supported,
                    provider.supports_transcription(),
                    "transcription for {name}"
                );
                assert_eq!(
                    level(&support, "/v1/audio/speech") == SupportLevel::Supported,
                    provider.supports_speech(),
                    "speech for {name}"
                );
            }
        }

        #[test]
        fn no_row_claims_a_routed_endpoint_is_unbuilt() {
            for provider in providers() {
                let support = provider.get_feature_support("instance");
                for endpoint in &support.endpoints {
                    assert_ne!(
                        endpoint.support,
                        SupportLevel::NotImplemented,
                        "{} on {}",
                        endpoint.name,
                        provider.name()
                    );
                    let notes = endpoint.notes.clone().unwrap_or_default();
                    assert!(!notes.contains("not yet"), "{}: {notes}", endpoint.name);
                }
            }
        }
    }

    #[test]
    fn logprobs_from_wire_openai_format() {
        let v = serde_json::json!({"content": [
            {"token": "A", "logprob": -0.1, "top_logprobs": [{"token": "A", "logprob": -0.1}, {"token": "B", "logprob": -2.3}]}
        ]});
        let l = Logprobs::from_wire(&v).unwrap();
        let c = l.content.unwrap();
        assert_eq!(c[0].token, "A");
        assert_eq!(c[0].top_logprobs.len(), 2);
    }

    #[test]
    fn logprobs_from_wire_together_format() {
        let v = serde_json::json!({
            "tokens": ["B"],
            "token_logprobs": [-0.2],
            "top_logprobs": [{"B": -0.2, "A": -1.8}]
        });
        let c = Logprobs::from_wire(&v).unwrap().content.unwrap();
        assert_eq!(c[0].token, "B");
        assert_eq!(c[0].logprob, -0.2);
        assert!(c[0]
            .top_logprobs
            .iter()
            .any(|t| t.token == "A" && t.logprob == -1.8));
    }

    #[test]
    fn logprobs_from_wire_rejects_empty_and_unknown() {
        assert!(Logprobs::from_wire(&serde_json::Value::Null).is_none());
        assert!(Logprobs::from_wire(&serde_json::json!({"content": []})).is_none());
        assert!(Logprobs::from_wire(&serde_json::json!({"something": 1})).is_none());
    }

    use super::*;

    #[test]
    fn chat_message_tolerates_null_content_with_tool_calls() {
        // Regression: OpenAI (and compatible providers) return
        // `"content": null` alongside `tool_calls` on a non-streaming
        // assistant turn. This MUST decode rather than fail `.json()` with
        // "error decoding response body" (which surfaced to clients as 502).
        let json = r#"{
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}
            ]
        }"#;
        let msg: ChatMessage = serde_json::from_str(json).expect("null content must parse");
        assert_eq!(msg.role, "assistant");
        assert!(msg.content.is_empty());
        let calls = msg.tool_calls.expect("tool_calls must survive");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "get_weather");

        // A completely absent `content` field must also decode.
        let msg2: ChatMessage =
            serde_json::from_str(r#"{"role":"assistant"}"#).expect("missing content must parse");
        assert!(msg2.content.is_empty());

        // Normal text content still round-trips unchanged.
        let msg3: ChatMessage =
            serde_json::from_str(r#"{"role":"assistant","content":"hi"}"#).unwrap();
        assert_eq!(msg3.content.as_str(), "hi");
    }

    #[test]
    fn test_token_usage_basic_serialization() {
        let usage = TokenUsage {
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            prompt_tokens_details: None,
            completion_tokens_details: None,
        };

        let json = serde_json::to_value(&usage).unwrap();

        // Verify basic fields
        assert_eq!(json["prompt_tokens"], 100);
        assert_eq!(json["completion_tokens"], 50);
        assert_eq!(json["total_tokens"], 150);

        // Verify optional fields are NOT present (OpenAI compatibility)
        assert!(json.get("prompt_tokens_details").is_none());
        assert!(json.get("completion_tokens_details").is_none());
    }

    #[test]
    fn test_token_usage_with_prompt_details() {
        let usage = TokenUsage {
            prompt_tokens: 1000,
            completion_tokens: 200,
            total_tokens: 1200,
            prompt_tokens_details: Some(PromptTokensDetails {
                anthropic_cache_creation_1h_tokens: None,
                cached_tokens: Some(500),
                cache_creation_tokens: Some(300),
                cache_read_tokens: Some(200),
            }),
            completion_tokens_details: None,
        };

        let json = serde_json::to_value(&usage).unwrap();

        // Verify basic fields
        assert_eq!(json["prompt_tokens"], 1000);
        assert_eq!(json["completion_tokens"], 200);
        assert_eq!(json["total_tokens"], 1200);

        // Verify prompt details are present
        let prompt_details = json["prompt_tokens_details"].as_object().unwrap();
        assert_eq!(prompt_details["cached_tokens"], 500);
        assert_eq!(prompt_details["cache_creation_tokens"], 300);
        assert_eq!(prompt_details["cache_read_tokens"], 200);

        // Verify completion details are NOT present
        assert!(json.get("completion_tokens_details").is_none());
    }

    #[test]
    fn test_token_usage_with_completion_details() {
        let usage = TokenUsage {
            prompt_tokens: 100,
            completion_tokens: 250,
            total_tokens: 350,
            prompt_tokens_details: None,
            completion_tokens_details: Some(CompletionTokensDetails {
                reasoning_tokens: Some(50),
                thinking_tokens: Some(30),
                audio_tokens: Some(20),
            }),
        };

        let json = serde_json::to_value(&usage).unwrap();

        // Verify completion details are present
        let completion_details = json["completion_tokens_details"].as_object().unwrap();
        assert_eq!(completion_details["reasoning_tokens"], 50);
        assert_eq!(completion_details["thinking_tokens"], 30);
        assert_eq!(completion_details["audio_tokens"], 20);

        // Verify prompt details are NOT present
        assert!(json.get("prompt_tokens_details").is_none());
    }

    #[test]
    fn test_token_usage_with_all_details() {
        let usage = TokenUsage {
            prompt_tokens: 1000,
            completion_tokens: 300,
            total_tokens: 1300,
            prompt_tokens_details: Some(PromptTokensDetails {
                anthropic_cache_creation_1h_tokens: None,
                cached_tokens: Some(500),
                cache_creation_tokens: Some(200),
                cache_read_tokens: Some(200),
            }),
            completion_tokens_details: Some(CompletionTokensDetails {
                reasoning_tokens: Some(100),
                thinking_tokens: Some(50),
                audio_tokens: None,
            }),
        };

        let json = serde_json::to_value(&usage).unwrap();

        // Verify all fields are present
        assert_eq!(json["prompt_tokens"], 1000);
        assert_eq!(json["completion_tokens"], 300);
        assert_eq!(json["total_tokens"], 1300);

        let prompt_details = json["prompt_tokens_details"].as_object().unwrap();
        assert_eq!(prompt_details["cached_tokens"], 500);

        let completion_details = json["completion_tokens_details"].as_object().unwrap();
        assert_eq!(completion_details["reasoning_tokens"], 100);
        assert_eq!(completion_details["thinking_tokens"], 50);
        // audio_tokens should not be present since it's None
        assert!(completion_details.get("audio_tokens").is_none());
    }

    #[test]
    fn test_token_usage_deserialization_basic() {
        // Test that old format (without details) deserializes correctly
        let json = r#"{
            "prompt_tokens": 100,
            "completion_tokens": 50,
            "total_tokens": 150
        }"#;

        let usage: TokenUsage = serde_json::from_str(json).unwrap();

        assert_eq!(usage.prompt_tokens, 100);
        assert_eq!(usage.completion_tokens, 50);
        assert_eq!(usage.total_tokens, 150);
        assert!(usage.prompt_tokens_details.is_none());
        assert!(usage.completion_tokens_details.is_none());
    }

    #[test]
    fn test_token_usage_deserialization_with_details() {
        let json = r#"{
            "prompt_tokens": 1000,
            "completion_tokens": 200,
            "total_tokens": 1200,
            "prompt_tokens_details": {
                "cached_tokens": 500,
                "cache_creation_tokens": 300,
                "cache_read_tokens": 200
            },
            "completion_tokens_details": {
                "reasoning_tokens": 50,
                "thinking_tokens": 30
            }
        }"#;

        let usage: TokenUsage = serde_json::from_str(json).unwrap();

        assert_eq!(usage.prompt_tokens, 1000);
        assert_eq!(usage.completion_tokens, 200);
        assert_eq!(usage.total_tokens, 1200);

        let prompt_details = usage.prompt_tokens_details.unwrap();
        assert_eq!(prompt_details.cached_tokens, Some(500));
        assert_eq!(prompt_details.cache_creation_tokens, Some(300));
        assert_eq!(prompt_details.cache_read_tokens, Some(200));

        let completion_details = usage.completion_tokens_details.unwrap();
        assert_eq!(completion_details.reasoning_tokens, Some(50));
        assert_eq!(completion_details.thinking_tokens, Some(30));
        assert_eq!(completion_details.audio_tokens, None);
    }

    #[test]
    fn test_prompt_tokens_details_partial_fields() {
        // Test that PromptTokensDetails with some None values works correctly
        let details = PromptTokensDetails {
            anthropic_cache_creation_1h_tokens: None,
            cached_tokens: Some(100),
            cache_creation_tokens: None,
            cache_read_tokens: Some(50),
        };

        let json = serde_json::to_value(&details).unwrap();

        assert_eq!(json["cached_tokens"], 100);
        assert_eq!(json["cache_read_tokens"], 50);
        // cache_creation_tokens should not be serialized
        assert!(json.get("cache_creation_tokens").is_none());
    }

    #[test]
    fn test_completion_tokens_details_partial_fields() {
        // Test that CompletionTokensDetails with some None values works correctly
        let details = CompletionTokensDetails {
            reasoning_tokens: Some(75),
            thinking_tokens: None,
            audio_tokens: None,
        };

        let json = serde_json::to_value(&details).unwrap();

        assert_eq!(json["reasoning_tokens"], 75);
        // Other fields should not be serialized
        assert!(json.get("thinking_tokens").is_none());
        assert!(json.get("audio_tokens").is_none());
    }

    #[test]
    fn test_openai_compatibility() {
        // Verify that TokenUsage without details matches OpenAI's exact format
        let usage = TokenUsage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            prompt_tokens_details: None,
            completion_tokens_details: None,
        };

        let json_str = serde_json::to_string(&usage).unwrap();

        // Parse back to verify only expected fields are present
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        let obj = parsed.as_object().unwrap();

        // Should have exactly 3 fields
        assert_eq!(obj.len(), 3);
        assert!(obj.contains_key("prompt_tokens"));
        assert!(obj.contains_key("completion_tokens"));
        assert!(obj.contains_key("total_tokens"));
    }

    // ==================== Audio Type Tests ====================

    #[test]
    fn test_audio_transcription_response_serialization() {
        let response = AudioTranscriptionResponse {
            text: "Hello world".to_string(),
            task: Some("transcribe".to_string()),
            language: Some("en".to_string()),
            duration: Some(1.5),
            words: None,
            segments: None,
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["text"], "Hello world");
        assert_eq!(json["task"], "transcribe");
        assert_eq!(json["language"], "en");
        assert_eq!(json["duration"], 1.5);
    }

    #[test]
    fn test_audio_transcription_response_deserialization() {
        let json = r#"{"text": "test", "task": "transcribe", "language": "en", "duration": 2.0}"#;
        let response: AudioTranscriptionResponse = serde_json::from_str(json).unwrap();
        assert_eq!(response.text, "test");
        assert_eq!(response.task.as_deref(), Some("transcribe"));
        assert_eq!(response.duration, Some(2.0));
    }

    #[test]
    fn test_audio_transcription_response_minimal_deserialization() {
        let json = r#"{"text": "minimal"}"#;
        let response: AudioTranscriptionResponse = serde_json::from_str(json).unwrap();
        assert_eq!(response.text, "minimal");
        assert!(response.task.is_none());
        assert!(response.language.is_none());
        assert!(response.duration.is_none());
        assert!(response.words.is_none());
        assert!(response.segments.is_none());
    }

    #[test]
    fn test_transcription_word_roundtrip() {
        let word = TranscriptionWord {
            word: "hello".to_string(),
            start: 0.5,
            end: 1.0,
        };
        let json = serde_json::to_string(&word).unwrap();
        let parsed: TranscriptionWord = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.word, "hello");
        assert_eq!(parsed.start, 0.5);
        assert_eq!(parsed.end, 1.0);
    }

    #[test]
    fn test_transcription_segment_roundtrip() {
        let segment = TranscriptionSegment {
            id: 0,
            seek: 0,
            start: 0.0,
            end: 5.0,
            text: "Test".to_string(),
            tokens: vec![1, 2, 3],
            temperature: 0.0,
            avg_logprob: -0.5,
            compression_ratio: 1.2,
            no_speech_prob: 0.01,
        };
        let json = serde_json::to_string(&segment).unwrap();
        let parsed: TranscriptionSegment = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.text, "Test");
        assert_eq!(parsed.tokens.len(), 3);
        assert_eq!(parsed.no_speech_prob, 0.01);
    }

    #[test]
    fn test_speech_request_serialization() {
        let request = SpeechRequest {
            model: "tts-1".to_string(),
            input: "Test".to_string(),
            voice: "alloy".to_string(),
            response_format: Some("opus".to_string()),
            speed: Some(1.5),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["model"], "tts-1");
        assert_eq!(json["input"], "Test");
        assert_eq!(json["voice"], "alloy");
        assert_eq!(json["response_format"], "opus");
        assert_eq!(json["speed"], 1.5);
    }

    #[test]
    fn test_speech_request_optional_omission() {
        let request = SpeechRequest {
            model: "tts-1".to_string(),
            input: "Test".to_string(),
            voice: "alloy".to_string(),
            response_format: None,
            speed: None,
        };
        let json = serde_json::to_value(&request).unwrap();
        assert!(json.get("response_format").is_none());
        assert!(json.get("speed").is_none());
    }

    #[test]
    fn test_capability_enum_has_audio_variants() {
        let audio = Capability::Audio;
        let tts = Capability::TextToSpeech;
        // Verify they serialize correctly
        let json_audio = serde_json::to_value(&audio).unwrap();
        let json_tts = serde_json::to_value(&tts).unwrap();
        assert_eq!(json_audio, "Audio");
        assert_eq!(json_tts, "TextToSpeech");
    }

    #[test]
    fn test_audio_translation_response_is_same_as_transcription() {
        // AudioTranslationResponse is a type alias for AudioTranscriptionResponse
        let response: AudioTranslationResponse =
            serde_json::from_str(r#"{"text": "Hello in English", "language": "en"}"#).unwrap();
        assert_eq!(response.text, "Hello in English");
    }
}

#[cfg(test)]
mod pricing_cost_tests {
    use super::*;

    fn pricing(read: Option<f64>, write: Option<f64>, reasoning: Option<f64>) -> PricingInfo {
        PricingInfo {
            input_cost_per_1k: 1.0,
            output_cost_per_1k: 2.0,
            reasoning_cost_per_1k: reasoning,
            cache_read_cost_per_1k: read,
            cache_write_cost_per_1k: write,
            currency: "USD".to_string(),
        }
    }

    fn usage(prompt: u32, completion: u32, details: Option<PromptTokensDetails>) -> TokenUsage {
        TokenUsage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt + completion,
            prompt_tokens_details: details,
            completion_tokens_details: None,
        }
    }

    fn cached(cached: Option<u32>, read: Option<u32>, write: Option<u32>) -> PromptTokensDetails {
        PromptTokensDetails {
            anthropic_cache_creation_1h_tokens: None,
            cached_tokens: cached,
            cache_creation_tokens: write,
            cache_read_tokens: read,
        }
    }

    #[test]
    fn plain_usage_is_input_plus_output() {
        let cost = pricing(None, None, None).cost(&usage(1000, 500, None));
        assert!((cost - 2.0).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn openai_cached_tokens_are_part_of_the_prompt() {
        // 1000 prompt, 800 of them cached at 0.25
        let cost = pricing(Some(0.25), None, None).input_cost(&usage(
            1000,
            0,
            Some(cached(Some(800), None, None)),
        ));
        assert!((cost - (0.2 + 0.2)).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn cache_reads_and_writes_have_their_own_rates() {
        let cost = pricing(Some(0.1), Some(1.25), None).input_cost(&usage(
            2125,
            0,
            Some(cached(Some(2000), Some(2000), Some(100))),
        ));
        let expected = 0.025 + 2.0 * 0.1 + 0.1 * 1.25;
        assert!((cost - expected).abs() < 1e-9, "{cost} vs {expected}");
    }

    #[test]
    fn unknown_cache_rates_fall_back_to_the_input_rate() {
        let cost = pricing(None, None, None).input_cost(&usage(
            1000,
            0,
            Some(cached(None, Some(600), Some(300))),
        ));
        assert!((cost - 1.0).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn cache_counts_never_exceed_the_prompt() {
        let cost = pricing(Some(0.0), Some(0.0), None).input_cost(&usage(
            100,
            0,
            Some(cached(None, Some(80), Some(80))),
        ));
        assert!(cost.abs() < 1e-12, "{cost}");
    }

    #[test]
    fn reasoning_tokens_use_the_reasoning_rate() {
        let mut u = usage(0, 1000, None);
        u.completion_tokens_details = Some(CompletionTokensDetails {
            reasoning_tokens: Some(400),
            thinking_tokens: None,
            audio_tokens: None,
        });
        let cost = pricing(None, None, Some(3.0)).output_cost(&u);
        assert!((cost - (0.6 * 2.0 + 0.4 * 3.0)).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn pricing_without_cache_fields_still_deserializes() {
        let p: PricingInfo = serde_json::from_str(
            r#"{"input_cost_per_1k":1.0,"output_cost_per_1k":2.0,"currency":"USD"}"#,
        )
        .unwrap();
        assert_eq!(p.cache_read_cost_per_1k, None);
        assert_eq!(p.cache_write_cost_per_1k, None);
    }
}

pub mod session;

pub mod replay;
pub mod response_cache;
