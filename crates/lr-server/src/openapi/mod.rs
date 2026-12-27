//! OpenAPI specification generation module
//!
//! Generates OpenAPI 3.1 specification from code annotations using utoipa.

pub mod extensions;

use utoipa::OpenApi;

/// OpenAPI documentation builder
///
/// This struct uses utoipa's derive macro to automatically generate
/// an OpenAPI 3.1 specification from the annotated route handlers and types.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "LocalRouter API",
        version = "0.1.0",
        description = "OpenAI-compatible API gateway with intelligent routing, multi-provider support, and advanced features"
    ),
    servers(
        (url = "http://localhost:3625", description = "Local development server"),
        (url = "http://127.0.0.1:3625", description = "Local development server (IPv4)")
    ),
    paths(
        crate::batch_jobs::api::cleanup,
        crate::batch_jobs::api::reconcile,
        crate::batch_jobs::api::create,
        crate::batch_jobs::api::list,
        crate::batch_jobs::api::retrieve,
        crate::batch_jobs::api::resume,
        crate::batch_jobs::api::submit,
        crate::batch_jobs::api::refresh,
        crate::batch_jobs::api::cancel,
        crate::routes::files::upload_file,
        crate::routes::files::list_files,
        crate::routes::files::retrieve_file,
        crate::routes::files::file_content,
        crate::routes::files::delete_file,
        // Chat endpoints
        crate::routes::chat::chat_completions,
        crate::routes::messages::create_message,
        crate::routes::messages::count_tokens,
        crate::routes::responses::create_response,

        // Completions endpoints
        crate::routes::completions::completions,

        // Embeddings endpoints
        crate::routes::embeddings::embeddings,
        crate::routes::search::search,
        crate::routes::ocr::ocr,
        crate::routes::rerank::rerank,
        crate::realtime::client_secret,
        crate::realtime::upgrade,
        crate::video_jobs::create,
        crate::video_jobs::list,
        crate::video_jobs::retrieve,
        crate::video_jobs::content,
        crate::video_jobs::delete,
        crate::video_jobs::cancel,
        crate::video_jobs::archive,

        // Moderations endpoints
        crate::routes::moderations::moderations,

        // Audio endpoints
        crate::routes::audio::audio_transcriptions,
        crate::routes::audio::audio_translations,
        crate::routes::audio::audio_speech,

        // Image endpoints
        crate::routes::images::image_generations,
        crate::routes::images::image_edits,

        // System One typed decisions
        crate::routes::systemone::systemone,
        crate::routes::decisions::decisions,

        // Models endpoints
        crate::routes::models::list_models,
        crate::routes::models::get_model,
        crate::routes::models::get_model_pricing,

        // Generation tracking
        crate::routes::generation::get_generation,

        // MCP endpoints
        crate::routes::mcp::mcp_gateway_get_handler,
        crate::routes::mcp::mcp_gateway_handler,
        crate::routes::mcp::mcp_gateway_delete_handler,
        crate::routes::mcp::elicitation_response_handler,
        crate::routes::events_watch::events_watch_handler,

        // OAuth endpoints
        crate::routes::oauth::token_endpoint,

        // System endpoints
        crate::health_check,
        crate::serve_openapi_json,
        crate::serve_openapi_yaml
    ),
    components(
        schemas(
            lr_providers::search::SearchRequest,
            lr_providers::search::SearchQuery,
            lr_providers::search::SearchType,
            lr_providers::search::SearchResponse,
            lr_providers::search::SearchResult,
            crate::realtime::TicketRequest,crate::realtime::TicketSession,crate::realtime::TicketResponse,crate::realtime::ExpiresAfter,
            crate::upstream_tools::PublicChatTool,
            crate::upstream_tools::PublicResponseTool,
            crate::upstream_tools::PublicFunctionTool,
            crate::upstream_tools::PublicResponseFunctionTool,
            crate::upstream_tools::PublicResponseCustomTool,
            crate::upstream_tools::PublicToolChoice,
            crate::upstream_tools::PublicForcedServerTool,
            lr_providers::server_tools::ServerToolDefinition,
            lr_providers::server_tools::SearchParameters,
            lr_providers::server_tools::SearchFilters,
            lr_providers::server_tools::FetchParameters,
            crate::batch_jobs::types::CreateBatchRequest,
            crate::batch_jobs::types::BatchObject,
            crate::batch_jobs::types::BatchList,
            lr_batches::FileObject, lr_batches::FileList, lr_batches::FileDeleted, crate::routes::files::FileUpload,
            lr_providers::gateway::GatewayPreferences,
            lr_providers::gateway::GatewayMaxPrice,
            lr_providers::gateway::GatewaySort,
            lr_providers::gateway::DataCollection,
            lr_providers::gateway::GatewayKind,
            lr_providers::gateway::GatewayAttribution,
            lr_providers::gateway::GatewayRoutingAttempt,
            lr_providers::gateway::GatewayCostSource,
            lr_providers::gateway::GatewayCostScope,
            lr_router::explanation::RoutingExplanation,
        lr_router::adaptive::ObservedPerformance,
        lr_router::adaptive::AttemptCosts,
        lr_providers::replay::ReplayOptions,
        lr_providers::replay::ReplayTools,
            lr_providers::response_cache::CacheOptions,
            lr_providers::response_cache::CacheMode,
            lr_providers::messages::MessagesRequest,
            lr_providers::messages::MessagesInput,
            lr_providers::messages::CountMessageTokensRequest,
            lr_providers::messages::MessagesResponse,
            lr_providers::messages::MessagesUsage,
            lr_providers::messages::MessagesCacheCreation,
            lr_providers::messages::CountMessageTokensResponse,
            crate::routes::messages::MessagesErrorResponse,
            crate::routes::messages::MessagesErrorDetail,
        lr_providers::session::SessionOptions,
        lr_providers::session::PromptCacheAccounting,
            lr_router::explanation::RouteExplanation,
            lr_router::explanation::CandidateExplanation,
            lr_router::explanation::PriceEstimate,
            // Request types
            crate::types::ChatCompletionRequest,
            crate::routes::responses::CreateResponseRequest,
            crate::routes::responses::ResponseInput,
            crate::routes::responses::ReasoningRequest,
            crate::types::CompletionRequest,
            crate::types::ImageGenerationRequest,
            crate::types::ImageGenerationResponse,
            crate::types::ImageData,
            crate::routes::images::ImageEditForm,
            crate::types::EmbeddingRequest,

            // Response types
            crate::types::ChatCompletionResponse,
            crate::types::ChatCompletionChunk,
            crate::types::CompletionResponse,
            crate::types::EmbeddingResponse,
            crate::types::ModelsResponse,
            crate::types::ModelData,
            crate::types::ModelPricing,
            crate::types::CatalogInfo,
            crate::types::PricingSource,
            crate::types::GenerationDetailsResponse,
            crate::types::ErrorResponse,
            crate::types::ApiError,

            // Message types
            crate::types::ChatMessage,
            crate::types::MessageContent,
            crate::types::ContentPart,
            lr_providers::documents::FileInput,
            lr_providers::ocr::OcrRequest,
            lr_providers::rerank::RerankRequest,
            lr_providers::videos::VideoRequest,
            lr_providers::videos::VideoSeconds,
            lr_providers::videos::VideoError,
            crate::video_jobs::types::VideoObject,
            crate::video_jobs::types::VideoList,
            crate::video_jobs::types::VideoDeleted,
            lr_providers::rerank::RerankResponse,
            lr_providers::rerank::RerankResult,
            lr_providers::rerank::RankedDocument,
            lr_providers::ocr::OcrDocument,
            lr_providers::ocr::OcrPages,
            lr_providers::ocr::OcrResponse,
            lr_providers::ocr::OcrPage,
            lr_providers::ocr::OcrUsage,
            lr_providers::documents::DocumentOptions,
            lr_providers::documents::DocumentMode,
            crate::types::ImageUrl,

            // Tool types (request)
            crate::types::Tool,
            crate::types::ToolChoice,
            crate::types::FunctionDefinition,
            crate::types::FunctionName,

            // Tool types (response)
            crate::types::ToolCall,
            crate::types::FunctionCall,
            crate::types::ToolCallDelta,
            crate::types::FunctionCallDelta,

            // Token usage types
            crate::types::TokenUsage,
            lr_providers::PromptTokensDetails,
            lr_providers::CompletionTokensDetails,

            // Configuration types
            crate::types::ResponseFormat,
            crate::types::JsonSchemaFormat,

            // Choice types
            crate::types::ChatCompletionChoice,
            crate::types::CompletionChoice,
            crate::types::ChatCompletionChunkChoice,
            crate::types::CompletionChunkChoice,
            crate::types::ChunkDelta,

            // Embedding types
            crate::types::EmbeddingData,
            crate::types::EmbeddingVector,
            crate::types::EmbeddingUsage,

            // Moderation types
            crate::types::ModerationRequest,
            crate::types::ModerationInput,
            crate::types::ModerationResponse,
            crate::types::ModerationResult,

            // Audio types
            crate::types::AudioTranscriptionResponse,
            crate::types::SpeechRequest,
            lr_providers::TranscriptionWord,
            lr_providers::TranscriptionSegment,

            // Decisions types
            lr_providers::systemone::decisions::DecisionRequest,
            lr_providers::systemone::decisions::DecisionResponse,
            lr_providers::systemone::decisions::DecisionInput,
            lr_providers::systemone::decisions::DecisionInputMessage,
            lr_providers::systemone::decisions::DecisionContent,
            lr_providers::systemone::decisions::DecisionInputPart,
            lr_providers::systemone::decisions::DecisionRole,
            lr_providers::systemone::decisions::DecisionMessageType,
            lr_providers::systemone::decisions::DecisionImageDetail,
            lr_providers::systemone::decisions::DecisionQuestion,
            lr_providers::systemone::decisions::DecisionChoice,
            lr_providers::systemone::decisions::DecisionValue,
            lr_providers::systemone::decisions::DecisionLevel,
            lr_providers::systemone::decisions::DecisionAnswer,
            lr_providers::systemone::decisions::DecisionProbability,
            lr_providers::systemone::decisions::DecisionScoreProbability,
            lr_providers::systemone::decisions::DecisionUsage,

            // System One types
            lr_providers::SystemOneRequest,
            lr_providers::SystemOneQuestion,
            lr_providers::SystemOneResponse,
            lr_providers::SystemOneAnswer,
            lr_providers::SystemOneUsage,

            // Provider types (for model capabilities and metrics)
            lr_providers::ModelCapabilities,
            lr_providers::PerformanceMetrics,

            // MCP protocol types
            lr_mcp::protocol::JsonRpcRequest,
            lr_mcp::protocol::JsonRpcResponse,
            lr_mcp::protocol::ElicitationResponse,
            crate::types::MessageResponse,

            // OAuth types
            crate::routes::oauth::TokenRequest,
            crate::routes::oauth::TokenResponse,
            crate::routes::oauth::TokenErrorResponse,

            // Generation tracking
            crate::routes::generation::GenerationQuery,

            // Feature adapter extension schemas
            crate::openapi::extensions::ExtendedThinkingParams,
            crate::openapi::extensions::ReasoningTokensParams,
            crate::openapi::extensions::ThinkingLevelParams,
            crate::openapi::extensions::StructuredOutputsParams,
            crate::openapi::extensions::PromptCachingParams,
            crate::openapi::extensions::CacheControl,
            crate::openapi::extensions::LogprobsParams,
            crate::openapi::extensions::JsonModeParams,
            crate::openapi::extensions::FeatureAdapterExtensions,
        )
    ),
    tags(
        (name = "chat", description = "Chat completion endpoints"),
        (name = "completions", description = "Text completion endpoints"),
        (name = "embeddings", description = "Embeddings endpoints"),
        (name = "moderations", description = "Content moderation endpoints"),
        (name = "audio", description = "Audio endpoints (STT + TTS)"),
        (name = "systemone", description = "System One typed decisions (choice / score / yes-no with calibrated probabilities)"),
        (name = "models", description = "Model management and information"),
        (name = "monitoring", description = "Usage tracking and monitoring"),
        (name = "mcp", description = "MCP server proxy endpoints"),
        (name = "oauth", description = "OAuth 2.0 authentication endpoints"),
        (name = "system", description = "System health and information")
    ),
    modifiers(&SecurityAddon)
)]
pub struct ApiDoc;

/// Security scheme addon
///
/// Adds bearer_auth and oauth2 security schemes to the OpenAPI spec.
struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(mut endpoint) = openapi.paths.paths.get("/").cloned() {
            if let Some(operation) = endpoint.post.as_mut() {
                operation.operation_id = Some("localrouter_mcp".into());
                operation.summary = Some("LocalRouter built-in MCP server".into());
                operation.description = Some("Send standard MCP JSON-RPC requests over loopback with an Authorization bearer credential for a client with LocalRouter enabled under MCP permissions.".into());
            }
            if let Some(operation) = endpoint.get.as_mut() {
                operation.operation_id = Some("localrouter_mcp_events".into());
            }
            if let Some(operation) = endpoint.delete.as_mut() {
                operation.operation_id = Some("localrouter_mcp_end_session".into());
            }
            openapi.paths.paths.insert(
                lr_mcp::gateway::types::LOCALROUTER_MCP_PATH.into(),
                endpoint,
            );
        }
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "anthropic_api_key",
                utoipa::openapi::security::SecurityScheme::ApiKey(
                    utoipa::openapi::security::ApiKey::Header(
                        utoipa::openapi::security::ApiKeyValue::new("x-api-key"),
                    ),
                ),
            );
            // Add bearer authentication for API key-based endpoints
            components.add_security_scheme(
                "bearer_auth",
                utoipa::openapi::security::SecurityScheme::Http(
                    utoipa::openapi::security::HttpBuilder::new()
                        .scheme(utoipa::openapi::security::HttpAuthScheme::Bearer)
                        .bearer_format("API Key")
                        .description(Some("API key authentication. Include your API key in the Authorization header as 'Bearer <your-api-key>'"))
                        .build()
                ),
            );

            // Add OAuth2 authentication for MCP proxy endpoints
            components.add_security_scheme(
                "oauth2",
                utoipa::openapi::security::SecurityScheme::OAuth2(
                    utoipa::openapi::security::OAuth2::new([
                        utoipa::openapi::security::Flow::ClientCredentials(
                            utoipa::openapi::security::ClientCredentials::new(
                                "/oauth/token",
                                utoipa::openapi::security::Scopes::new(),
                            ),
                        ),
                    ]),
                ),
            );
        }
    }
}

/// Get the OpenAPI specification as JSON
///
/// Returns the complete OpenAPI 3.1 specification in JSON format.
pub fn get_openapi_json() -> Result<String, serde_json::Error> {
    let mut spec = ApiDoc::openapi();
    spec.info.version = env!("CARGO_PKG_VERSION").to_string();
    serde_json::to_string_pretty(&spec)
}

/// Get the OpenAPI specification as YAML
///
/// Returns the complete OpenAPI 3.1 specification in YAML format.
pub fn get_openapi_yaml() -> Result<String, serde_yaml::Error> {
    let mut spec = ApiDoc::openapi();
    spec.info.version = env!("CARGO_PKG_VERSION").to_string();
    serde_yaml::to_string(&spec)
}

#[cfg(test)]
mod tests {

    fn components_has_systemone(spec: &utoipa::openapi::OpenApi) -> bool {
        spec.components.as_ref().is_some_and(|c| {
            [
                "SystemOneRequest",
                "SystemOneQuestion",
                "SystemOneResponse",
                "SystemOneAnswer",
            ]
            .iter()
            .all(|name| c.schemas.contains_key(*name))
        })
    }

    use super::*;

    #[test]
    fn test_openapi_spec_validity() {
        let mut spec = ApiDoc::openapi();
        // Apply the same version override as get_openapi_json/yaml
        spec.info.version = env!("CARGO_PKG_VERSION").to_string();

        // Note: OpenAPI version is validated by utoipa at compile time
        // We trust utoipa to use the correct version (3.1.0)

        // Validate info
        assert_eq!(spec.info.title, "LocalRouter API");
        assert_eq!(spec.info.version, env!("CARGO_PKG_VERSION"));

        // Validate paths exist
        assert!(spec.paths.paths.contains_key("/v1/chat/completions"));
        assert!(spec.paths.paths.contains_key("/v1/responses"));
        assert!(spec.paths.paths.contains_key("/v1/completions"));
        assert!(spec.paths.paths.contains_key("/v1/embeddings"));
        assert!(spec.paths.paths.contains_key("/v1/moderations"));
        assert!(spec.paths.paths.contains_key("/v1/models"));
        assert!(spec.paths.paths.contains_key("/v1/models/{id}"));
        assert!(spec
            .paths
            .paths
            .contains_key("/v1/models/{provider}/{model}/pricing"));
        assert!(spec.paths.paths.contains_key("/v1/generation"));
        assert!(spec.paths.paths.contains_key("/v1/audio/transcriptions"));
        assert!(spec.paths.paths.contains_key("/v1/audio/translations"));
        assert!(spec.paths.paths.contains_key("/v1/audio/speech"));
        assert!(spec.paths.paths.contains_key("/v1/systemone"));
        assert!(components_has_systemone(&spec));
        assert!(!spec.paths.paths.contains_key("/mcp/{server_id}"));
        assert!(!spec.paths.paths.contains_key("/mcp/{server_id}/stream"));
        assert!(spec.paths.paths.contains_key("/health"));
        assert!(spec.paths.paths.contains_key("/"));

        // Validate security schemes exist
        let components = spec.components.as_ref().unwrap();
        assert!(components.security_schemes.contains_key("bearer_auth"));
        assert!(components.security_schemes.contains_key("oauth2"));
    }

    #[test]
    fn native_tool_unions_and_call_limits_are_exposed_truthfully() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = &spec["components"]["schemas"];
        assert!(
            schemas["PublicChatTool"]["oneOf"].is_array(),
            "{}",
            schemas["PublicChatTool"]
        );
        assert!(
            schemas["PublicResponseTool"]["oneOf"].is_array(),
            "{}",
            schemas["PublicResponseTool"]
        );
        for request in ["ChatCompletionRequest", "CreateResponseRequest"] {
            let cap = &schemas[request]["properties"]["max_tool_calls"];
            assert_eq!(cap["maximum"], 30);
            assert_eq!(cap["minimum"], 1);
        }
    }
    #[test]
    fn routing_mode_metadata_key_is_documented_on_chat_and_responses() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        for schema in ["ChatCompletionRequest", "CreateResponseRequest"] {
            let metadata = &spec["components"]["schemas"][schema]["properties"]["metadata"];
            assert!(
                metadata["description"]
                    .as_str()
                    .is_some_and(|d| d.contains("localrouter.mode")),
                "{schema}: {metadata}"
            );
            assert_eq!(metadata["example"]["localrouter.mode"], "plan", "{schema}");
        }
        assert!(spec["paths"]["/v1/responses"]["post"].is_object());
    }

    #[test]
    fn test_json_generation() {
        let json = get_openapi_json();
        assert!(json.is_ok());

        let json_str = json.unwrap();
        assert!(json_str.contains("\"openapi\": \"3.1.0\""));
        assert!(json_str.contains("LocalRouter API"));
    }

    #[test]
    fn test_yaml_generation() {
        let yaml = get_openapi_yaml();
        assert!(yaml.is_ok());

        let yaml_str = yaml.unwrap();
        assert!(yaml_str.contains("openapi: 3.1.0"));
        assert!(yaml_str.contains("LocalRouter API"));
    }
}
