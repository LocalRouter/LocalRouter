//! Router integration tests against scripted mock providers: failover across
//! a strategy's prioritized models, and rate-limit admission (in-flight
//! reservations) through the same paths.
//!
//! Every provider instance serves one model, `m`, and is registered through
//! a `ProviderFactory` like a real provider, so requests travel the whole
//! router: client and strategy lookup, admission, candidate assessment,
//! dispatch, usage accounting.

use super::*;
use crate::rate_limit::{RateLimitType, RateLimiter};
use async_trait::async_trait;
use lr_config::{AppConfig, RateLimitTimeWindow, StrategyRateLimit};
use lr_providers::factory::{ParameterType, ProviderCategory, ProviderFactory, SetupParameter};
use lr_providers::{
    Capability, ChatMessage, ChatMessageContent, ChunkChoice, ChunkDelta, CompletionChoice,
    HealthStatus, ModelInfo, ModelProvider, PricingInfo, ProviderHealth, TokenUsage,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Tokens every scripted completion reports.
const PROMPT_TOKENS: u32 = 100;
const COMPLETION_TOKENS: u32 = 10;

/// A failure a scripted provider answers with.
#[derive(Clone, Copy)]
enum Fail {
    /// 503 from the upstream: retryable.
    Unavailable,
    /// 429 with a `Retry-After`: retryable, and backs the provider off.
    RateLimited(u64),
    /// The model's context window is too small: retryable.
    ContextLength,
    /// The provider does not know the model: retryable.
    ModelNotFound,
    /// The upstream says so in the text of its 400: retryable.
    PromptTooLong,
    /// The upstream rejected the request itself (400): not retryable.
    BadRequest,
    /// LocalRouter rejected the request's parameters: not retryable.
    InvalidParams,
}

impl Fail {
    fn error(self) -> AppError {
        match self {
            Fail::Unavailable => AppError::ProviderUnavailable {
                status: 503,
                message: "upstream overloaded".into(),
                retry_after_secs: None,
            },
            Fail::RateLimited(retry_after_secs) => {
                AppError::RateLimitWithRetryAfter { retry_after_secs }
            }
            Fail::ContextLength => AppError::ContextLengthExceeded {
                max: Some(8),
                requested: Some(9),
            },
            Fail::ModelNotFound => AppError::ModelNotFound { model: "m".into() },
            Fail::PromptTooLong => AppError::ProviderStatus {
                status: 400,
                message: "prompt is too long: 9 tokens > 8 maximum".into(),
            },
            Fail::BadRequest => AppError::ProviderStatus {
                status: 400,
                message: "malformed request".into(),
            },
            Fail::InvalidParams => AppError::InvalidParams("unsupported parameter".into()),
        }
    }
}

#[derive(Clone, Copy)]
enum Behavior {
    /// Answer (or stream two chunks, the last carrying usage).
    Succeed,
    /// Fail the dispatch before anything is produced.
    Fail(Fail),
    /// Streaming only: produce one chunk, then fail mid-stream.
    BreakAfterFirstChunk,
}

/// A hook run inside a provider call, to look at router state mid-request.
type Probe = Box<dyn Fn() + Send + Sync>;

/// One provider instance's script and what it observed.
struct Script {
    name: String,
    behavior: parking_lot::Mutex<Behavior>,
    healthy: bool,
    calls: AtomicUsize,
    /// Dispatches that entered the provider and have not returned.
    entered: AtomicUsize,
    /// When set, a call waits for a permit before answering.
    gate: parking_lot::Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    probe: parking_lot::Mutex<Option<Probe>>,
    /// What the provider says a chat call cost, when it says so.
    reported_cost: parking_lot::Mutex<Option<f64>>,
    /// Call order across every provider of the harness.
    order: Arc<parking_lot::Mutex<Vec<String>>>,
}

impl Script {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn set(&self, behavior: Behavior) {
        *self.behavior.lock() = behavior;
    }

    /// Hold every call inside the provider until the returned gate gets
    /// permits.
    fn hold(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.gate.lock() = Some(gate.clone());
        gate
    }

    fn probe(&self, probe: impl Fn() + Send + Sync + 'static) {
        *self.probe.lock() = Some(Box::new(probe));
    }

    /// The response extensions that carry the reported cost.
    fn extensions(&self) -> Option<HashMap<String, serde_json::Value>> {
        let cost = (*self.reported_cost.lock())?;
        Some(HashMap::from([(
            lr_providers::gateway::EXTENSION.to_string(),
            serde_json::json!({ "cost_usd": cost }),
        )]))
    }

    /// Common start of a call: count it, run the probe, wait at the gate.
    async fn begin(&self) -> Behavior {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.order.lock().push(self.name.clone());
        if let Some(probe) = self.probe.lock().as_ref() {
            probe();
        }
        let gate = self.gate.lock().clone();
        if let Some(gate) = gate {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let permit = gate.acquire().await;
            self.entered.fetch_sub(1, Ordering::SeqCst);
            permit.expect("gate closed").forget();
        }
        *self.behavior.lock()
    }
}

struct MockProvider(Arc<Script>);

fn usage() -> TokenUsage {
    TokenUsage {
        prompt_tokens: PROMPT_TOKENS,
        completion_tokens: COMPLETION_TOKENS,
        total_tokens: PROMPT_TOKENS + COMPLETION_TOKENS,
        prompt_tokens_details: None,
        completion_tokens_details: None,
    }
}

fn message(role: &str, text: &str) -> ChatMessage {
    ChatMessage {
        annotations: None,
        role: role.into(),
        content: ChatMessageContent::Text(text.into()),
        tool_calls: None,
        tool_call_id: None,
        name: None,
        reasoning_content: None,
    }
}

fn chunk(content: &str, usage: Option<TokenUsage>) -> CompletionChunk {
    CompletionChunk {
        id: "chunk".into(),
        object: "chat.completion.chunk".into(),
        created: 0,
        model: "m".into(),
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                annotations: None,
                role: None,
                content: Some(content.into()),
                tool_calls: None,
                reasoning_content: None,
            },
            finish_reason: None,
        }],
        extensions: None,
        usage,
        provider: None,
    }
}

#[async_trait]
impl ModelProvider for MockProvider {
    /// The provider named "responses" speaks the Responses API.
    fn upstream_api(&self) -> lr_types::LlmApi {
        if self.0.name == "responses" {
            lr_types::LlmApi::Responses
        } else {
            lr_types::LlmApi::ChatCompletions
        }
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn supports_embeddings(&self) -> bool {
        true
    }
    async fn health_check(&self) -> ProviderHealth {
        ProviderHealth {
            status: if self.0.healthy {
                HealthStatus::Healthy
            } else {
                HealthStatus::Unhealthy
            },
            latency_ms: Some(1),
            last_checked: chrono::Utc::now(),
            error_message: (!self.0.healthy).then(|| "health probe failed".into()),
        }
    }
    async fn list_models(&self) -> AppResult<Vec<ModelInfo>> {
        Ok(vec![ModelInfo {
            id: "m".into(),
            name: "m".into(),
            provider: "mock".into(),
            parameter_count: None,
            context_window: 4096,
            supports_streaming: true,
            capabilities: vec![Capability::Chat, Capability::Embedding],
            detailed_capabilities: None,
        }])
    }
    async fn get_pricing(&self, _model: &str) -> AppResult<PricingInfo> {
        Ok(PricingInfo {
            input_cost_per_1k: 0.001,
            output_cost_per_1k: 0.002,
            reasoning_cost_per_1k: None,
            cache_read_cost_per_1k: None,
            cache_write_cost_per_1k: None,
            currency: "USD".into(),
        })
    }
    async fn complete(&self, _request: CompletionRequest) -> AppResult<CompletionResponse> {
        match self.0.begin().await {
            Behavior::Fail(fail) => Err(fail.error()),
            _ => Ok(CompletionResponse {
                id: "response".into(),
                object: "chat.completion".into(),
                created: 0,
                model: "m".into(),
                provider: "mock".into(),
                choices: vec![CompletionChoice {
                    index: 0,
                    message: message("assistant", &format!("answer from {}", self.0.name)),
                    finish_reason: Some("stop".into()),
                    logprobs: None,
                }],
                usage: usage(),
                system_fingerprint: None,
                service_tier: None,
                extensions: self.0.extensions(),
                routellm_win_rate: None,
                request_usage_entries: None,
            }),
        }
    }
    async fn stream_complete(
        &self,
        _request: CompletionRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<CompletionChunk>> + Send>>> {
        let name = &self.0.name;
        let items: Vec<AppResult<CompletionChunk>> = match self.0.begin().await {
            Behavior::Fail(fail) => return Err(fail.error()),
            Behavior::Succeed => vec![
                Ok(chunk(&format!("first from {name}"), None)),
                Ok(CompletionChunk {
                    extensions: self.0.extensions(),
                    ..chunk(&format!("last from {name}"), Some(usage()))
                }),
            ],
            Behavior::BreakAfterFirstChunk => vec![
                Ok(chunk(&format!("first from {name}"), None)),
                Err(Fail::Unavailable.error()),
            ],
        };
        Ok(Box::pin(futures::stream::iter(items)))
    }
    async fn transcribe(
        &self,
        _request: AudioTranscriptionRequest,
    ) -> AppResult<AudioTranscriptionResponse> {
        match self.0.begin().await {
            Behavior::Fail(fail) => Err(fail.error()),
            _ => Ok(AudioTranscriptionResponse {
                text: format!("text from {}", self.0.name),
                task: None,
                language: None,
                duration: None,
                words: None,
                segments: None,
            }),
        }
    }

    async fn translate_audio(
        &self,
        request: AudioTranslationRequest,
    ) -> AppResult<AudioTranslationResponse> {
        self.transcribe(AudioTranscriptionRequest {
            file: request.file,
            file_name: request.file_name,
            model: request.model,
            language: None,
            prompt: None,
            response_format: None,
            temperature: None,
            timestamp_granularities: None,
        })
        .await
    }

    async fn speech(&self, _request: SpeechRequest) -> AppResult<SpeechResponse> {
        match self.0.begin().await {
            Behavior::Fail(fail) => Err(fail.error()),
            _ => Ok(SpeechResponse {
                audio_data: vec![1],
                content_type: "audio/mpeg".into(),
            }),
        }
    }

    async fn embed(
        &self,
        _request: lr_providers::EmbeddingRequest,
    ) -> AppResult<lr_providers::EmbeddingResponse> {
        match self.0.begin().await {
            Behavior::Fail(fail) => Err(fail.error()),
            _ => Ok(lr_providers::EmbeddingResponse {
                object: "list".into(),
                data: vec![lr_providers::Embedding {
                    object: "embedding".into(),
                    embedding: Some(vec![0.5]),
                    index: 0,
                }],
                model: "m".into(),
                usage: lr_providers::EmbeddingUsage {
                    prompt_tokens: PROMPT_TOKENS,
                    total_tokens: PROMPT_TOKENS,
                },
            }),
        }
    }
}

struct MockFactory {
    type_name: String,
    script: Arc<Script>,
}

impl ProviderFactory for MockFactory {
    fn provider_type(&self) -> &str {
        &self.type_name
    }
    fn display_name(&self) -> &str {
        &self.type_name
    }
    fn category(&self) -> ProviderCategory {
        ProviderCategory::Generic
    }
    fn description(&self) -> &str {
        "scripted mock"
    }
    fn setup_parameters(&self) -> Vec<SetupParameter> {
        vec![SetupParameter::optional(
            "base_url",
            ParameterType::BaseUrl,
            "unused",
            None::<String>,
            false,
        )]
    }
    fn create(
        &self,
        _instance_name: String,
        _config: HashMap<String, String>,
    ) -> AppResult<Arc<dyn ModelProvider>> {
        Ok(Arc::new(MockProvider(self.script.clone())))
    }
    fn validate_config(&self, _config: &HashMap<String, String>) -> AppResult<()> {
        Ok(())
    }
}

/// A provider instance to register: its name, script, and health.
struct Instance {
    name: &'static str,
    behavior: Behavior,
    healthy: bool,
}

fn ok(name: &'static str) -> Instance {
    Instance {
        name,
        behavior: Behavior::Succeed,
        healthy: true,
    }
}

fn failing(name: &'static str, fail: Fail) -> Instance {
    Instance {
        name,
        behavior: Behavior::Fail(fail),
        healthy: true,
    }
}

struct Harness {
    router: Arc<Router>,
    client_id: String,
    strategy_id: String,
    scripts: HashMap<&'static str, Arc<Script>>,
    order: Arc<parking_lot::Mutex<Vec<String>>>,
    health: Arc<lr_providers::health_cache::HealthCacheManager>,
}

impl Harness {
    fn script(&self, name: &str) -> &Arc<Script> {
        &self.scripts[name]
    }

    fn order(&self) -> Vec<String> {
        self.order.lock().clone()
    }

    fn limiter(&self) -> &Arc<RateLimiterManager> {
        &self.router.rate_limiter
    }

    /// Limit the harness client itself (the per-client limiter).
    fn limit_client(&self, limits: Vec<RateLimiter>) {
        self.limiter()
            .add_api_key_limiters(self.client_id.clone(), limits);
    }

    async fn recorded(&self, limit_type: RateLimitType) -> f64 {
        self.limiter()
            .get_api_key_usage(&self.client_id, limit_type)
            .await
            .map_or(0.0, |(used, _, _)| used)
    }

    fn in_flight_requests(&self) -> u64 {
        self.limiter().api_key_in_flight(&self.client_id).requests
    }

    async fn complete(
        &self,
        model: &str,
    ) -> AppResult<(CompletionResponse, Option<serde_json::Value>)> {
        self.router.complete(&self.client_id, request(model)).await
    }
}

fn request(model: &str) -> CompletionRequest {
    CompletionRequest::new(model, vec![message("user", "hello there")])
}

const AUTO: &str = "localrouter/auto";

/// A router over the given provider instances with one client whose strategy
/// allows every model and auto-routes over all instances in the given order.
async fn harness(instances: Vec<Instance>) -> Harness {
    harness_with(instances, |_| {}).await
}

async fn harness_with(
    instances: Vec<Instance>,
    mutate: impl FnOnce(&mut lr_config::Strategy),
) -> Harness {
    let order = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let registry = Arc::new(ProviderRegistry::new());
    let mut scripts = HashMap::new();
    let mut prioritized = Vec::new();
    for instance in instances {
        let script = Arc::new(Script {
            name: instance.name.into(),
            behavior: parking_lot::Mutex::new(instance.behavior),
            healthy: instance.healthy,
            calls: AtomicUsize::new(0),
            entered: AtomicUsize::new(0),
            gate: parking_lot::Mutex::new(None),
            probe: parking_lot::Mutex::new(None),
            reported_cost: parking_lot::Mutex::new(None),
            order: order.clone(),
        });
        let type_name = format!("mock-{}", instance.name);
        registry.register_factory(Arc::new(MockFactory {
            type_name: type_name.clone(),
            script: script.clone(),
        }));
        registry
            .create_provider(instance.name.to_string(), type_name, HashMap::new())
            .await
            .unwrap();
        prioritized.push((instance.name.to_string(), "m".to_string()));
        scripts.insert(instance.name, script);
    }

    let mut strategy = lr_config::Strategy::new("failover".into());
    strategy.auto_config.as_mut().unwrap().prioritized_models = prioritized;
    mutate(&mut strategy);
    let client = lr_config::Client::new_with_strategy("client".into(), strategy.id.clone());
    let client_id = client.id.clone();
    let strategy_id = strategy.id.clone();
    let mut config = AppConfig::default();
    config.strategies.push(strategy);
    config.clients.push(client);

    let config_manager = Arc::new(ConfigManager::new(
        config,
        std::env::temp_dir().join(format!("failover-{}.yaml", uuid::Uuid::new_v4())),
    ));
    let metrics_db = Arc::new(
        lr_monitoring::storage::MetricsDatabase::new(
            std::env::temp_dir().join(format!("failover-metrics-{}.db", uuid::Uuid::new_v4())),
        )
        .unwrap(),
    );
    let health = Arc::new(lr_providers::health_cache::HealthCacheManager::new());
    let router = Router::new_without_free_tier(
        config_manager,
        registry,
        Arc::new(RateLimiterManager::new(None)),
        Arc::new(lr_monitoring::metrics::MetricsCollector::new(metrics_db)),
    )
    .with_health_cache(health.clone());
    Harness {
        router: Arc::new(router),
        client_id,
        strategy_id,
        scripts,
        order,
        health,
    }
}

/// The `attempts` a routing explanation lists, as `(provider, outcome)`.
fn attempts(metadata: &serde_json::Value) -> Vec<(String, String)> {
    metadata["attempts"]
        .as_array()
        .expect("routing metadata lists attempts")
        .iter()
        .map(|attempt| {
            (
                attempt["provider"].as_str().unwrap_or_default().to_string(),
                attempt["outcome"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// Poll until `condition` holds; usage accounting of a dropped stream runs
/// on a spawned task.
async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..400 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for: {what}");
}

// ============================================================================
// Failover across the strategy's prioritized models
// ============================================================================

#[tokio::test]
async fn first_model_succeeding_means_no_other_model_is_called() {
    let h = harness(vec![ok("a"), ok("b"), ok("c")]).await;

    let (response, metadata) = h.complete(AUTO).await.unwrap();

    assert_eq!(response.provider, "a");
    assert_eq!(response.model, "m");
    assert_eq!(h.order(), ["a"]);
    assert_eq!(h.script("b").calls(), 0);
    assert_eq!(h.script("c").calls(), 0);
    let metadata = metadata.unwrap();
    assert_eq!(attempts(&metadata), pairs(&[("a", "success")]));
    assert_eq!(metadata["successful_attempt"], 0);
}

#[tokio::test]
async fn retryable_failures_fail_over_in_priority_order() {
    let h = harness(vec![
        failing("a", Fail::Unavailable),
        failing("b", Fail::RateLimited(30)),
        failing("c", Fail::ContextLength),
        failing("d", Fail::ModelNotFound),
        ok("e"),
        ok("f"),
    ])
    .await;

    let (response, metadata) = h.complete(AUTO).await.unwrap();

    assert_eq!(response.provider, "e");
    assert_eq!(h.order(), ["a", "b", "c", "d", "e"]);
    assert_eq!(h.script("f").calls(), 0, "nothing after the first success");
    let metadata = metadata.unwrap();
    assert_eq!(
        attempts(&metadata),
        pairs(&[
            ("a", "unreachable"),
            ("b", "rate_limited"),
            ("c", "context_length"),
            ("d", "endpoint_not_supported"),
            ("e", "success"),
        ])
    );
    assert_eq!(metadata["successful_attempt"], 4);
    assert_eq!(
        metadata["candidate_models"],
        serde_json::json!(["a/m", "b/m", "c/m", "d/m", "e/m", "f/m"])
    );
}

/// Makes one ready provider, to put a real one next to the scripted ones.
struct ReadyFactory(Arc<dyn ModelProvider>);

impl ProviderFactory for ReadyFactory {
    fn provider_type(&self) -> &str {
        "ready"
    }
    fn display_name(&self) -> &str {
        "ready"
    }
    fn category(&self) -> ProviderCategory {
        ProviderCategory::Local
    }
    fn description(&self) -> &str {
        "a real provider"
    }
    fn setup_parameters(&self) -> Vec<SetupParameter> {
        Vec::new()
    }
    fn create(
        &self,
        _instance_name: String,
        _config: HashMap<String, String>,
    ) -> AppResult<Arc<dyn ModelProvider>> {
        Ok(self.0.clone())
    }
    fn validate_config(&self, _config: &HashMap<String, String>) -> AppResult<()> {
        Ok(())
    }
}

/// A harness whose first model, `real/m`, is served by `provider`, followed
/// by the scripted `b/m`.
async fn harness_behind(provider: Arc<dyn ModelProvider>) -> Harness {
    let h = harness_with(vec![ok("b")], |strategy| {
        let auto = strategy.auto_config.as_mut().unwrap();
        auto.prioritized_models
            .insert(0, ("real".into(), "m".into()));
    })
    .await;
    let registry = &h.router.provider_registry;
    registry.register_factory(Arc::new(ReadyFactory(provider)));
    registry
        .create_provider("real".into(), "ready".into(), HashMap::new())
        .await
        .unwrap();
    h
}

#[tokio::test]
async fn real_providers_that_fail_upstream_are_failed_over() {
    use lr_providers::{anthropic::AnthropicProvider, ollama::OllamaProvider};
    use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

    let busy = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "5"))
        .mount(&busy)
        .await;
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };

    for (base, outcome) in [(busy.uri(), "rate_limited"), (closed, "unreachable")] {
        let providers: [Arc<dyn ModelProvider>; 2] = [
            Arc::new(AnthropicProvider::with_base_url("key".into(), base.clone()).unwrap()),
            Arc::new(OllamaProvider::with_base_url(base)),
        ];
        for provider in providers {
            let h = harness_behind(provider.clone()).await;
            let (response, metadata) = h.complete(AUTO).await.unwrap();
            assert_eq!(response.provider, "b");
            assert_eq!(
                attempts(&metadata.unwrap()),
                pairs(&[("real", outcome), ("b", "success")])
            );

            let h = harness_behind(provider).await;
            let (stream, _) = h
                .router
                .stream_complete(&h.client_id, request(AUTO))
                .await
                .unwrap();
            assert!(!collect(stream).await.is_empty());
            assert_eq!(h.order(), ["b"]);
        }
    }
}

#[tokio::test]
async fn a_model_missing_on_a_local_server_is_tried_again() {
    use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(serde_json::json!({"error": "model 'm' not found"})),
        )
        .mount(&server)
        .await;
    let h = harness_behind(Arc::new(
        lr_providers::ollama::OllamaProvider::with_base_url(server.uri()),
    ))
    .await;

    for _ in 0..2 {
        let (response, _) = h.complete(AUTO).await.unwrap();
        assert_eq!(response.provider, "b");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[test]
fn upstream_answers_about_the_request_are_classified_by_their_text() {
    let status = |message: &str| {
        let error = AppError::ProviderStatus {
            status: 400,
            message: message.into(),
        };
        RouterError::classify(&error, "p", "m").outcome_str()
    };
    for message in [
        "Anthropic API error (400): prompt is too long: 210000 tokens > 200000 maximum",
        "Gemini API error (400): The input token count (9) exceeds the maximum number of tokens allowed (8).",
        "llama.cpp API error (400): the request exceeds the available context size",
        "This model's maximum context length is 8192 tokens",
    ] {
        assert_eq!(status(message), "context_length", "{message}");
    }
    assert_eq!(status("violates our usage policy"), "policy_violation");
    assert_eq!(status("temperature must be at most 1"), "error");
}

#[tokio::test]
async fn an_exhausted_request_keeps_the_upstream_answer_about_itself() {
    let h = harness(vec![
        failing("a", Fail::Unavailable),
        failing("b", Fail::PromptTooLong),
    ])
    .await;

    let AppError::RoutingFailure { error, explanation } = h.complete(AUTO).await.unwrap_err()
    else {
        panic!("expected the upstream's own error");
    };
    assert!(
        matches!(&*error, AppError::ProviderStatus { status: 400, message }
            if message.contains("prompt is too long")),
        "{error:?}"
    );
    assert_eq!(
        attempts(&explanation),
        pairs(&[("a", "unreachable"), ("b", "context_length")])
    );
}

#[tokio::test]
async fn non_retryable_error_stops_without_trying_the_next_model() {
    for fail in [Fail::BadRequest, Fail::InvalidParams] {
        let h = harness(vec![failing("a", fail), ok("b")]).await;

        let error = h.complete(AUTO).await.unwrap_err();

        assert_eq!(h.order(), ["a"], "the next model must not be tried");
        let AppError::RoutingFailure { error, explanation } = error else {
            panic!("expected the provider's own error with a routing explanation, got {error:?}");
        };
        match fail {
            Fail::BadRequest => assert!(
                matches!(*error, AppError::ProviderStatus { status: 400, .. }),
                "the upstream status must survive: {error:?}"
            ),
            _ => assert!(matches!(*error, AppError::InvalidParams(_)), "{error:?}"),
        }
        assert_eq!(attempts(&explanation), pairs(&[("a", "error")]));
    }
}

#[tokio::test]
async fn rate_limited_provider_is_skipped_while_it_backs_off() {
    let h = harness(vec![failing("a", Fail::RateLimited(120)), ok("b")]).await;

    let (first, _) = h.complete(AUTO).await.unwrap();
    assert_eq!(first.provider, "b");
    assert_eq!(h.order(), ["a", "b"]);

    // `a` answered 429 with a Retry-After: it is not called again while that
    // lasts, even though it would now succeed.
    h.script("a").set(Behavior::Succeed);
    let (second, metadata) = h.complete(AUTO).await.unwrap();

    assert_eq!(second.provider, "b");
    assert_eq!(h.script("a").calls(), 1, "a backed-off provider is skipped");
    assert_eq!(h.order(), ["a", "b", "b"]);
    assert_eq!(
        attempts(&metadata.unwrap()),
        pairs(&[("a", "backoff"), ("b", "success")])
    );
}

#[tokio::test]
async fn every_model_failing_returns_routing_exhausted_with_all_attempts() {
    let h = harness(vec![
        failing("a", Fail::Unavailable),
        failing("b", Fail::Unavailable),
    ])
    .await;

    let error = h.complete(AUTO).await.unwrap_err();

    assert_eq!(h.order(), ["a", "b"]);
    let AppError::RoutingExhausted {
        message,
        explanation,
    } = error
    else {
        panic!("expected RoutingExhausted, got {error:?}");
    };
    assert_eq!(
        message,
        "All auto-routing models failed. Last error: unreachable"
    );
    assert_eq!(
        attempts(&explanation),
        pairs(&[("a", "unreachable"), ("b", "unreachable")])
    );
    assert!(explanation.get("successful_attempt").is_none());
}

#[tokio::test]
async fn every_model_backing_off_is_a_rate_limit_without_calling_any() {
    let h = harness(vec![ok("a"), ok("b")]).await;
    for (provider, wait) in [("a", 60), ("b", 90)] {
        h.router.free_tier_manager.record_rate_limit_error(
            provider,
            "m",
            429,
            Some(wait),
            None,
            false,
        );
    }

    let error = h.complete(AUTO).await.unwrap_err();

    assert!(h.order().is_empty(), "no provider may be called");
    let AppError::RoutingFailure { error, explanation } = error else {
        panic!("expected a rate limit, got {error:?}");
    };
    assert!(
        matches!(
            *error,
            AppError::RateLimitWithRetryAfter {
                retry_after_secs: 1..=60
            }
        ),
        "the shorter of the two waits: {error:?}"
    );
    assert_eq!(
        attempts(&explanation),
        pairs(&[("a", "backoff"), ("b", "backoff")])
    );
}

#[tokio::test]
async fn models_the_strategy_cannot_use_are_skipped_before_dispatch() {
    // `ghost` is prioritized but no such provider exists; `b` is configured
    // but the strategy does not allow it.
    let h = harness_with(vec![ok("a"), ok("b"), ok("c")], |strategy| {
        let auto = strategy.auto_config.as_mut().unwrap();
        auto.prioritized_models
            .insert(0, ("ghost".into(), "m".into()));
        strategy
            .model_permissions
            .providers
            .insert("b".into(), lr_config::PermissionState::Off);
    })
    .await;
    h.script("a").set(Behavior::Fail(Fail::Unavailable));

    let (response, metadata) = h.complete(AUTO).await.unwrap();

    assert_eq!(response.provider, "c");
    assert_eq!(h.order(), ["a", "c"]);
    assert_eq!(
        attempts(&metadata.unwrap()),
        pairs(&[
            ("ghost", "provider_not_found"),
            ("a", "unreachable"),
            ("b", "model_not_allowed"),
            ("c", "success"),
        ])
    );
}

#[tokio::test]
async fn a_request_for_one_model_is_not_failed_over() {
    let h = harness(vec![failing("a", Fail::Unavailable), ok("b")]).await;

    let error = h.complete("a/m").await.unwrap_err();

    assert!(
        matches!(error, AppError::ProviderUnavailable { status: 503, .. }),
        "the provider's error is returned as is: {error:?}"
    );
    assert_eq!(h.order(), ["a"]);
}

#[tokio::test]
async fn failing_health_check_does_not_keep_a_working_provider_from_serving() {
    let h = harness(vec![Instance {
        name: "a",
        behavior: Behavior::Succeed,
        healthy: false,
    }])
    .await;

    let (response, _) = h.complete(AUTO).await.unwrap();

    assert_eq!(response.provider, "a");
    assert_eq!(h.script("a").calls(), 1);
}

#[tokio::test]
async fn unreachable_provider_is_reported_unhealthy_and_others_are_not() {
    let h = harness(vec![
        failing("a", Fail::Unavailable),
        failing("b", Fail::RateLimited(30)),
        ok("c"),
    ])
    .await;

    h.complete(AUTO).await.unwrap();

    let health = h.health.get();
    assert_eq!(
        health.providers.get("a").map(|item| item.status),
        Some(lr_providers::health_cache::ItemHealthStatus::Unhealthy)
    );
    assert!(
        !health.providers.contains_key("b"),
        "a rate limit is not an outage"
    );
    assert!(!health.providers.contains_key("c"));
}

// ============================================================================
// Streaming failover
// ============================================================================

async fn collect(
    stream: Pin<Box<dyn Stream<Item = AppResult<CompletionChunk>> + Send>>,
) -> Vec<AppResult<CompletionChunk>> {
    stream.collect().await
}

fn text(chunk: &CompletionChunk) -> &str {
    chunk.choices[0].delta.content.as_deref().unwrap_or("")
}

#[tokio::test]
async fn stream_fails_over_when_dispatch_fails_before_the_first_chunk() {
    let mut request = request(AUTO);
    request.stream = true;
    let h = harness(vec![failing("a", Fail::Unavailable), ok("b"), ok("c")]).await;

    let (stream, metadata) = h
        .router
        .stream_complete(&h.client_id, request)
        .await
        .unwrap();
    let chunks = collect(stream).await;

    assert_eq!(h.order(), ["a", "b"]);
    assert_eq!(h.script("c").calls(), 0);
    let mut chunks: Vec<CompletionChunk> = chunks.into_iter().map(Result::unwrap).collect();
    // Auto-routing closes the stream with a routing-metadata chunk.
    let trailer = chunks.pop().expect("a routing trailer");
    assert!(trailer.choices.is_empty());
    assert!(trailer
        .extensions
        .as_ref()
        .is_some_and(|extensions| extensions.contains_key("localrouter.routing")));
    assert_eq!(
        chunks.iter().map(text).collect::<Vec<_>>(),
        ["first from b", "last from b"]
    );
    for chunk in &chunks {
        assert_eq!(chunk.provider.as_deref(), Some("b"));
        assert_eq!(chunk.model, "b/m");
    }
    assert_eq!(
        attempts(&metadata.unwrap()),
        pairs(&[("a", "unreachable"), ("b", "success")])
    );
}

#[tokio::test]
async fn stream_is_not_failed_over_once_chunks_were_produced() {
    let mut request = request(AUTO);
    request.stream = true;
    let h = harness(vec![ok("a"), ok("b")]).await;
    h.script("a").set(Behavior::BreakAfterFirstChunk);

    let (stream, _) = h
        .router
        .stream_complete(&h.client_id, request)
        .await
        .unwrap();
    let chunks = collect(stream).await;

    // The client already holds `a`'s first chunk: splicing `b`'s answer onto
    // it would corrupt the response, so the failure is passed on.
    assert_eq!(h.order(), ["a"], "no second dispatch after output began");
    assert_eq!(
        chunks.len(),
        3,
        "first chunk, the failure, the routing trailer"
    );
    assert_eq!(text(chunks[0].as_ref().unwrap()), "first from a");
    let Err(AppError::RoutingFailure { error, explanation }) = &chunks[1] else {
        panic!("the mid-stream failure reaches the client: {:?}", chunks[1]);
    };
    assert!(
        matches!(**error, AppError::ProviderUnavailable { status: 503, .. }),
        "the provider's own error is kept: {error:?}"
    );
    assert_eq!(attempts(explanation), pairs(&[("a", "success")]));
    assert!(chunks[2].as_ref().unwrap().choices.is_empty());
}

#[tokio::test]
async fn stream_non_retryable_dispatch_error_stops_failover() {
    let mut request = request(AUTO);
    request.stream = true;
    let h = harness(vec![failing("a", Fail::BadRequest), ok("b")]).await;

    let error = h
        .router
        .stream_complete(&h.client_id, request)
        .await
        .err()
        .expect("dispatch must fail");

    assert_eq!(h.order(), ["a"]);
    let AppError::RoutingFailure { error, .. } = error else {
        panic!("expected RoutingFailure, got {error:?}");
    };
    assert!(matches!(
        *error,
        AppError::ProviderStatus { status: 400, .. }
    ));
}

#[tokio::test]
async fn stream_every_model_failing_returns_routing_exhausted() {
    let mut request = request(AUTO);
    request.stream = true;
    let h = harness(vec![
        failing("a", Fail::Unavailable),
        failing("b", Fail::Unavailable),
    ])
    .await;

    let error = h
        .router
        .stream_complete(&h.client_id, request)
        .await
        .err()
        .expect("dispatch must fail");

    assert_eq!(h.order(), ["a", "b"]);
    let AppError::RoutingExhausted {
        message,
        explanation,
    } = error
    else {
        panic!("expected RoutingExhausted, got {error:?}");
    };
    assert_eq!(
        message,
        "All auto-routing streaming models failed. Last error: unreachable"
    );
    assert_eq!(
        attempts(&explanation),
        pairs(&[("a", "unreachable"), ("b", "unreachable")])
    );
}

#[tokio::test]
async fn a_rate_limit_is_passed_on_when_no_model_is_left() {
    // The error, as a whole answer and as a stream, when `a` and `b` fail.
    let errors = |a: Fail, b: Fail, max_attempts: Option<usize>| async move {
        let mut errors = Vec::new();
        for stream in [false, true] {
            let h = harness_with(vec![failing("a", a), failing("b", b)], |strategy| {
                let auto = strategy.auto_config.as_mut().unwrap();
                auto.adaptive_routing.max_attempts = max_attempts;
            })
            .await;
            errors.push(if stream {
                let mut request = request(AUTO);
                request.stream = true;
                let result = h.router.stream_complete(&h.client_id, request).await;
                result.err().expect("dispatch must fail")
            } else {
                h.complete(AUTO).await.unwrap_err()
            });
        }
        errors
    };

    for (a, b) in [
        (Fail::RateLimited(90), Fail::RateLimited(30)),
        (Fail::Unavailable, Fail::RateLimited(30)),
        (Fail::RateLimited(30), Fail::Unavailable),
        (Fail::PromptTooLong, Fail::RateLimited(30)),
    ] {
        for error in errors(a, b, None).await {
            assert!(
                matches!(&error, AppError::RoutingFailure { error, .. }
                    if matches!(**error, AppError::RateLimitWithRetryAfter { retry_after_secs: 30 })),
                "{error:?}"
            );
        }
    }
    // The answer about the request itself is the more useful one.
    for error in errors(Fail::RateLimited(30), Fail::PromptTooLong, None).await {
        assert!(
            matches!(&error, AppError::RoutingFailure { error, .. }
                if matches!(**error, AppError::ProviderStatus { status: 400, .. })),
            "{error:?}"
        );
    }
    // `b` was not asked, so there is nothing to wait for.
    for error in errors(Fail::RateLimited(30), Fail::Unavailable, Some(1)).await {
        assert!(
            matches!(error, AppError::RoutingExhausted { .. }),
            "{error:?}"
        );
    }
}

// ============================================================================
// Admission: in-flight reservations
// ============================================================================

fn requests_per_minute(limit: f64) -> Vec<RateLimiter> {
    vec![RateLimiter::new(RateLimitType::Requests, limit, 60)]
}

/// Run `total` concurrent requests against a provider that holds every call,
/// and return how many were admitted (reached the provider) and how many
/// were turned away, before any of them finished.
async fn race(h: &Harness, total: usize) -> (usize, usize) {
    let gate = h.script("a").hold();
    let rejected = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..total {
        let router = h.router.clone();
        let client_id = h.client_id.clone();
        let rejected = rejected.clone();
        tasks.push(tokio::spawn(async move {
            let result = router.complete(&client_id, request("a/m")).await;
            if matches!(
                result,
                Err(AppError::RateLimitExceeded
                    | AppError::RateLimitWithRetryAfter { .. }
                    | AppError::StrategyRateLimited { .. })
            ) {
                rejected.fetch_add(1, Ordering::SeqCst);
            }
            result.map(|_| ())
        }));
    }
    let script = h.script("a").clone();
    let seen = rejected.clone();
    eventually("every request to be admitted or rejected", move || {
        script.entered.load(Ordering::SeqCst) + seen.load(Ordering::SeqCst) == total
    })
    .await;
    let admitted = h.script("a").entered.load(Ordering::SeqCst);
    let turned_away = rejected.load(Ordering::SeqCst);

    gate.add_permits(total);
    let mut succeeded = 0;
    for task in tasks {
        if task.await.unwrap().is_ok() {
            succeeded += 1;
        }
    }
    assert_eq!(succeeded, admitted, "every admitted request completes");
    (admitted, turned_away)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_admit_exactly_the_client_request_limit() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(requests_per_minute(3.0));

    let (admitted, rejected) = race(&h, 10).await;

    assert_eq!(admitted, 3, "exactly the limit is admitted while in flight");
    assert_eq!(rejected, 7);
    assert_eq!(
        h.script("a").calls(),
        3,
        "a rejected request never reaches a provider"
    );
    assert_eq!(h.recorded(RateLimitType::Requests).await, 3.0);
    assert_eq!(h.in_flight_requests(), 0, "finished requests hold nothing");
    // The window is now full of completed requests.
    assert!(matches!(
        h.complete("a/m").await,
        Err(AppError::RateLimitExceeded
            | AppError::RateLimitWithRetryAfter { .. }
            | AppError::StrategyRateLimited { .. })
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_admit_exactly_the_strategy_request_limit() {
    let h = harness_with(vec![ok("a")], |strategy| {
        strategy.rate_limits = vec![StrategyRateLimit {
            limit_type: lr_config::RateLimitType::Requests,
            value: 2.0,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
    })
    .await;

    let (admitted, rejected) = race(&h, 8).await;

    assert_eq!(
        admitted, 2,
        "metrics show no in-flight request; reservations do"
    );
    assert_eq!(rejected, 6);
    assert_eq!(
        h.limiter().strategy_in_flight(&h.strategy_id).requests,
        0,
        "finished requests hold nothing"
    );
}

#[tokio::test]
async fn failed_request_releases_its_reservation() {
    let h = harness(vec![failing("a", Fail::Unavailable)]).await;
    h.limit_client(requests_per_minute(1.0));
    let limiter = h.limiter().clone();
    let client_id = h.client_id.clone();
    let held_during_call = Arc::new(AtomicUsize::new(0));
    let seen = held_during_call.clone();
    h.script("a").probe(move || {
        seen.store(
            limiter.api_key_in_flight(&client_id).requests as usize,
            Ordering::SeqCst,
        );
    });

    assert!(h.complete("a/m").await.is_err());

    assert_eq!(held_during_call.load(Ordering::SeqCst), 1);
    assert_eq!(h.in_flight_requests(), 0, "the failure gave the slot back");
    assert_eq!(h.recorded(RateLimitType::Requests).await, 0.0);
    // The only slot is free again for a request that succeeds.
    h.script("a").set(Behavior::Succeed);
    h.complete("a/m").await.unwrap();
    assert_eq!(h.recorded(RateLimitType::Requests).await, 1.0);
}

#[tokio::test]
async fn request_rejected_by_every_model_releases_its_reservation() {
    let h = harness(vec![
        failing("a", Fail::Unavailable),
        failing("b", Fail::Unavailable),
    ])
    .await;
    h.limit_client(requests_per_minute(1.0));

    assert!(matches!(
        h.complete(AUTO).await,
        Err(AppError::RoutingExhausted { .. })
    ));

    assert_eq!(h.in_flight_requests(), 0);
    assert_eq!(h.recorded(RateLimitType::Requests).await, 0.0);
}

#[tokio::test]
async fn cancelled_request_releases_its_reservation() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(requests_per_minute(1.0));
    let gate = h.script("a").hold();

    let router = h.router.clone();
    let client_id = h.client_id.clone();
    let task = tokio::spawn(async move { router.complete(&client_id, request("a/m")).await });
    let script = h.script("a").clone();
    eventually("the request to reach the provider", move || {
        script.entered.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(h.in_flight_requests(), 1);

    // The client goes away while the upstream is still working.
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    assert_eq!(h.in_flight_requests(), 0, "cancellation gave the slot back");
    assert_eq!(h.recorded(RateLimitType::Requests).await, 0.0);
    drop(gate);
}

#[tokio::test]
async fn failover_attempts_share_one_reservation() {
    let h = harness_with(
        vec![
            failing("a", Fail::Unavailable),
            failing("b", Fail::RateLimited(30)),
            ok("c"),
        ],
        |strategy| {
            strategy.rate_limits = vec![StrategyRateLimit {
                limit_type: lr_config::RateLimitType::Requests,
                value: 1.0,
                time_window: RateLimitTimeWindow::Minute,
                enabled: true,
            }];
        },
    )
    .await;
    h.limit_client(requests_per_minute(1.0));
    // Every attempt looks at what the request holds at that moment.
    let held: Arc<parking_lot::Mutex<Vec<(u64, u64)>>> = Default::default();
    for name in ["a", "b", "c"] {
        let limiter = h.limiter().clone();
        let client_id = h.client_id.clone();
        let strategy_id = h.strategy_id.clone();
        let held = held.clone();
        h.script(name).probe(move || {
            held.lock().push((
                limiter.api_key_in_flight(&client_id).requests,
                limiter.strategy_in_flight(&strategy_id).requests,
            ));
        });
    }

    // With a limit of one request, a second reservation for the same request
    // would turn its own failover attempts away.
    let (response, _) = h.complete(AUTO).await.unwrap();

    assert_eq!(response.provider, "c");
    assert_eq!(h.order(), ["a", "b", "c"]);
    assert_eq!(
        *held.lock(),
        [(1, 1), (1, 1), (1, 1)],
        "one request holds one slot on every attempt"
    );
    assert_eq!(
        h.recorded(RateLimitType::Requests).await,
        1.0,
        "three attempts are one request"
    );
    assert_eq!(h.in_flight_requests(), 0);
    assert_eq!(h.limiter().strategy_in_flight(&h.strategy_id).requests, 0);
}

#[tokio::test]
async fn reservation_is_reconciled_to_actual_usage() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(vec![
        RateLimiter::new(RateLimitType::InputTokens, 100_000.0, 60),
        RateLimiter::new(RateLimitType::OutputTokens, 100_000.0, 60),
        RateLimiter::new(RateLimitType::TotalTokens, 100_000.0, 60),
    ]);
    let mut request = request("a/m");
    request.max_tokens = Some(5_000);
    let prompt_estimate =
        lr_providers::usage_estimate::prompt_tokens(&request.messages, request.tools.as_deref());
    let limiter = h.limiter().clone();
    let client_id = h.client_id.clone();
    let held: Arc<parking_lot::Mutex<Option<rate_limit::ReservedUsage>>> = Default::default();
    let seen = held.clone();
    h.script("a").probe(move || {
        *seen.lock() = Some(limiter.api_key_in_flight(&client_id));
    });

    h.router.complete(&h.client_id, request).await.unwrap();

    // In flight: the estimate (the prompt, and the output the request caps
    // itself at).
    let held = held.lock().clone().unwrap();
    assert_eq!(held.requests, 1);
    assert_eq!(held.input_tokens, prompt_estimate);
    assert_eq!(held.output_tokens, 5_000);
    // Afterwards: what the provider reported, and nothing held.
    assert_eq!(
        h.recorded(RateLimitType::InputTokens).await,
        PROMPT_TOKENS as f64
    );
    assert_eq!(
        h.recorded(RateLimitType::OutputTokens).await,
        COMPLETION_TOKENS as f64
    );
    assert_eq!(
        h.recorded(RateLimitType::TotalTokens).await,
        (PROMPT_TOKENS + COMPLETION_TOKENS) as f64
    );
    let after = h.limiter().api_key_in_flight(&h.client_id);
    assert_eq!(
        (after.requests, after.input_tokens, after.output_tokens),
        (0, 0, 0)
    );
}

#[tokio::test]
async fn in_flight_token_estimates_count_against_the_limit() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(vec![RateLimiter::new(
        RateLimitType::OutputTokens,
        1_000.0,
        60,
    )]);
    let gate = h.script("a").hold();

    // Two requests in flight, each capped at 600 output tokens.
    let mut tasks = Vec::new();
    for expected in 1..=2 {
        let router = h.router.clone();
        let client_id = h.client_id.clone();
        tasks.push(tokio::spawn(async move {
            let mut request = request("a/m");
            request.max_tokens = Some(600);
            router.complete(&client_id, request).await
        }));
        let script = h.script("a").clone();
        eventually("the request to reach the provider", move || {
            script.entered.load(Ordering::SeqCst) == expected
        })
        .await;
    }
    assert_eq!(
        h.limiter().api_key_in_flight(&h.client_id).output_tokens,
        1_200
    );
    // Nothing has completed, but the budget is spoken for.
    assert!(matches!(
        h.complete("a/m").await,
        Err(AppError::RateLimitExceeded
            | AppError::RateLimitWithRetryAfter { .. }
            | AppError::StrategyRateLimited { .. })
    ));

    gate.add_permits(2);
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    // Each used 10 output tokens: the estimates are gone and there is room.
    assert_eq!(
        h.recorded(RateLimitType::OutputTokens).await,
        2.0 * COMPLETION_TOKENS as f64
    );
    gate.add_permits(1);
    h.complete("a/m").await.unwrap();
}

#[tokio::test]
async fn completed_stream_holds_its_reservation_until_usage_is_recorded() {
    let mut request = request(AUTO);
    request.stream = true;
    let h = harness(vec![failing("a", Fail::Unavailable), ok("b")]).await;
    h.limit_client(requests_per_minute(1.0));

    let (mut stream, _) = h
        .router
        .stream_complete(&h.client_id, request)
        .await
        .unwrap();

    // The dispatch returned, but the request is still in flight.
    assert_eq!(h.in_flight_requests(), 1, "failover reserved once");
    assert!(matches!(
        h.complete("b/m").await,
        Err(AppError::RateLimitExceeded
            | AppError::RateLimitWithRetryAfter { .. }
            | AppError::StrategyRateLimited { .. })
    ));
    while let Some(chunk) = stream.next().await {
        chunk.unwrap();
    }
    drop(stream);

    let limiter = h.limiter().clone();
    let client_id = h.client_id.clone();
    eventually("the stream's reservation to be released", move || {
        limiter.api_key_in_flight(&client_id).requests == 0
    })
    .await;
    assert_eq!(h.recorded(RateLimitType::Requests).await, 1.0);
}

#[tokio::test]
async fn stream_cancelled_mid_flight_releases_its_reservation() {
    let mut request = request("a/m");
    request.stream = true;
    let h = harness(vec![ok("a")]).await;
    h.limit_client(vec![
        RateLimiter::new(RateLimitType::Requests, 5.0, 60),
        RateLimiter::new(RateLimitType::OutputTokens, 100_000.0, 60),
    ]);

    let (mut stream, _) = h
        .router
        .stream_complete(&h.client_id, request)
        .await
        .unwrap();
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(text(&first), "first from a");
    assert_eq!(h.in_flight_requests(), 1);

    // The client disconnects after the first chunk.
    drop(stream);

    let limiter = h.limiter().clone();
    let client_id = h.client_id.clone();
    eventually(
        "the cancelled stream's reservation to be released",
        move || limiter.api_key_in_flight(&client_id).requests == 0,
    )
    .await;
    // The request happened and what it produced is charged; only the
    // estimate is gone.
    assert_eq!(h.recorded(RateLimitType::Requests).await, 1.0);
    assert!(h.recorded(RateLimitType::OutputTokens).await > 0.0);
}

#[tokio::test]
async fn stream_failing_before_the_first_chunk_releases_its_reservation() {
    let mut request = request(AUTO);
    request.stream = true;
    let h = harness(vec![failing("a", Fail::Unavailable)]).await;
    h.limit_client(requests_per_minute(1.0));

    assert!(h
        .router
        .stream_complete(&h.client_id, request)
        .await
        .is_err());

    assert_eq!(h.in_flight_requests(), 0);
    assert_eq!(h.recorded(RateLimitType::Requests).await, 0.0);
}

#[tokio::test]
async fn paid_fallback_retries_are_admitted_like_any_request() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(requests_per_minute(2.0));

    h.router
        .complete_with_paid_fallback(&h.client_id, request("a/m"))
        .await
        .unwrap();
    let mut streaming = request(AUTO);
    streaming.stream = true;
    let (stream, _) = h
        .router
        .stream_complete_with_paid_fallback(&h.client_id, streaming)
        .await
        .unwrap();
    assert_eq!(h.in_flight_requests(), 1, "the stream holds its admission");
    collect(stream).await;

    let limiter = h.limiter().clone();
    let client_id = h.client_id.clone();
    eventually("the paid stream's reservation to be released", move || {
        limiter.api_key_in_flight(&client_id).requests == 0
    })
    .await;
    assert_eq!(h.recorded(RateLimitType::Requests).await, 2.0);
    assert!(matches!(
        h.router
            .complete_with_paid_fallback(&h.client_id, request("a/m"))
            .await,
        Err(AppError::RateLimitExceeded
            | AppError::RateLimitWithRetryAfter { .. }
            | AppError::StrategyRateLimited { .. })
    ));
}

// ============================================================================
// Strategy reservations handed to the caller (the server writes the metrics
// row the strategy check reads after the router call returns)
// ============================================================================

async fn strategy_limited(requests: f64) -> Harness {
    harness_with(vec![ok("a"), ok("b")], |strategy| {
        strategy.rate_limits = vec![StrategyRateLimit {
            limit_type: lr_config::RateLimitType::Requests,
            value: requests,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
    })
    .await
}

impl Harness {
    fn strategy_in_flight(&self) -> u64 {
        self.limiter()
            .strategy_in_flight(&self.strategy_id)
            .requests
    }
}

fn embedding(input: lr_providers::EmbeddingInput) -> lr_providers::EmbeddingRequest {
    lr_providers::EmbeddingRequest {
        model: "a/m".into(),
        input,
        encoding_format: None,
        dimensions: None,
        user: None,
    }
}

#[tokio::test]
async fn completed_request_hands_its_strategy_share_to_the_request_handoff() {
    let h = strategy_limited(5.0).await;
    for model in ["a/m", AUTO] {
        let handoff = AdmissionHandoff::new();
        handoff
            .clone()
            .scope(h.complete(model))
            .await
            .expect("completes");
        assert_eq!(
            h.strategy_in_flight(),
            1,
            "{model}: held until the caller has recorded the request"
        );
        assert_eq!(h.in_flight_requests(), 0, "the client share is charged");
        drop(handoff);
        assert_eq!(h.strategy_in_flight(), 0, "{model}");
    }
}

/// A full daily strategy limit answers every entry point with a 429 that
/// says when the window has room again (hours away, not a fixed minute).
/// Auto-routing answers it at once: the limit is the strategy's, so no other
/// model could be tried, and no provider is called.
#[tokio::test]
async fn a_full_daily_strategy_limit_answers_when_it_frees() {
    let h = harness_with(vec![ok("a"), ok("b")], |strategy| {
        strategy.rate_limits = vec![StrategyRateLimit {
            limit_type: lr_config::RateLimitType::Requests,
            value: 1.0,
            time_window: RateLimitTimeWindow::Day,
            enabled: true,
        }];
    })
    .await;
    // One request recorded five hours ago fills the day.
    h.router.metrics_collector.record_success_at(
        &lr_monitoring::metrics::RequestMetrics {
            api_key_name: "client",
            provider: "a",
            model: "m",
            strategy_id: &h.strategy_id,
            input_tokens: 10,
            output_tokens: 10,
            cost_usd: 0.0,
            latency_ms: 1,
        },
        chrono::Utc::now() - chrono::Duration::hours(5),
    );
    let expected = 19 * 3_600;
    let frees = |error: AppError| match error {
        AppError::StrategyRateLimited {
            limit,
            window,
            retry_after_secs,
        } => {
            assert_eq!((limit.as_str(), window.as_str()), ("requests", "day"));
            assert!(
                (expected..=expected + 60).contains(&retry_after_secs),
                "{retry_after_secs}"
            );
        }
        other => panic!("expected a strategy limit, got {other:?}"),
    };
    for model in ["a/m", AUTO] {
        frees(h.complete(model).await.map(|_| ()).unwrap_err());
    }
    frees(
        h.router
            .embed(
                &h.client_id,
                embedding(lr_providers::EmbeddingInput::Single("text".into())),
            )
            .await
            .map(|_| ())
            .unwrap_err(),
    );
    frees(
        h.router
            .admit_direct_request(&h.client_id)
            .await
            .map(|_| ())
            .unwrap_err(),
    );
    assert_eq!(h.script("a").calls() + h.script("b").calls(), 0);
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn a_spawned_task_carrying_the_handoff_hands_its_shares_to_the_request() {
    let h = strategy_limited(5.0).await;
    let handoff = AdmissionHandoff::new();
    let router = h.router.clone();
    let client_id = h.client_id.clone();
    handoff
        .clone()
        .scope(async move {
            tokio::spawn(AdmissionHandoff::carry_current(async move {
                router.complete(&client_id, request("a/m")).await
            }))
            .await
            .unwrap()
            .expect("completes");
        })
        .await;
    assert_eq!(handoff.len(), 1);
    assert_eq!(h.strategy_in_flight(), 1);
    drop(handoff);
    assert_eq!(h.strategy_in_flight(), 0);

    // Without a handoff to carry, the share ends with the call as before.
    let router = h.router.clone();
    let client_id = h.client_id.clone();
    tokio::spawn(AdmissionHandoff::carry_current(async move {
        router.complete(&client_id, request("a/m")).await
    }))
    .await
    .unwrap()
    .expect("completes");
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn several_calls_of_one_request_count_as_one_strategy_request() {
    // An MCP-via-LLM tool loop calls the router once per iteration within
    // one HTTP request, which the server records as one metrics row.
    let h = strategy_limited(2.0).await;
    let handoff = AdmissionHandoff::new();
    handoff
        .clone()
        .scope(async {
            for _ in 0..4 {
                h.complete("a/m")
                    .await
                    .expect("a loop iteration is admitted");
            }
        })
        .await;
    assert_eq!(handoff.len(), 4);
    assert_eq!(h.strategy_in_flight(), 1, "one request in flight");

    // Another request still sees that one.
    let other = AdmissionHandoff::new();
    other
        .clone()
        .scope(h.complete("a/m"))
        .await
        .expect("room for a second request");
    assert_eq!(h.strategy_in_flight(), 2);
    assert!(
        other.clone().scope(h.complete("a/m")).await.is_err(),
        "the third request is over the limit"
    );
    drop(handoff);
    drop(other);
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn failed_request_releases_its_strategy_share_at_once() {
    let h = harness_with(vec![failing("a", Fail::Unavailable)], |strategy| {
        strategy.rate_limits = vec![StrategyRateLimit {
            limit_type: lr_config::RateLimitType::Requests,
            value: 5.0,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
    })
    .await;
    let handoff = AdmissionHandoff::new();
    for model in ["a/m", AUTO] {
        assert!(handoff.clone().scope(h.complete(model)).await.is_err());
        assert_eq!(h.strategy_in_flight(), 0, "{model}");
    }
    assert!(handoff.is_empty());
}

#[tokio::test]
async fn without_a_handoff_the_strategy_share_ends_with_the_call() {
    let h = strategy_limited(5.0).await;
    h.complete("a/m").await.unwrap();
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn stream_hands_its_strategy_share_off_when_it_ends() {
    let h = strategy_limited(5.0).await;
    for model in ["a/m", AUTO] {
        let mut streaming = request(model);
        streaming.stream = true;
        let handoff = AdmissionHandoff::new();
        let (stream, _) = handoff
            .clone()
            .scope(h.router.stream_complete(&h.client_id, streaming))
            .await
            .unwrap();
        assert_eq!(h.strategy_in_flight(), 1, "{model}: the stream holds it");
        // Polled outside the handler's scope, like a response body.
        collect(stream).await;
        assert_eq!(handoff.len(), 1, "{model}: handed to the request");
        assert_eq!(h.strategy_in_flight(), 1);
        assert_eq!(h.in_flight_requests(), 0);
        drop(handoff);
        assert_eq!(h.strategy_in_flight(), 0, "{model}");
    }
}

#[tokio::test]
async fn dropped_stream_still_hands_its_strategy_share_to_the_request() {
    let h = strategy_limited(5.0).await;
    let mut streaming = request("a/m");
    streaming.stream = true;
    let handoff = AdmissionHandoff::new();
    let (stream, _) = handoff
        .clone()
        .scope(h.router.stream_complete(&h.client_id, streaming))
        .await
        .unwrap();
    drop(stream);
    assert_eq!(handoff.len(), 1);
    drop(handoff);
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn paid_fallback_for_one_model_is_admitted_against_strategy_limits() {
    let h = strategy_limited(1.0).await;
    let gate = h.script("a").hold();
    let router = h.router.clone();
    let client_id = h.client_id.clone();
    let first = tokio::spawn(async move {
        router
            .complete_with_paid_fallback(&client_id, request("a/m"))
            .await
    });
    let script = h.script("a").clone();
    eventually("the paid retry to reach the provider", move || {
        script.entered.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(h.strategy_in_flight(), 1);
    assert!(matches!(
        h.router
            .complete_with_paid_fallback(&h.client_id, request("a/m"))
            .await,
        Err(AppError::StrategyRateLimited { .. })
    ));
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn embeddings_pass_a_rate_limit_on_when_no_model_is_left() {
    let h = harness(vec![ok("a")]).await;
    // Auto asks only models that are listed as embedding models.
    h.router.provider_registry.list_all_models().await.unwrap();
    h.router
        .free_tier_manager
        .record_rate_limit_error("a", "m", 429, Some(30), None, false);
    let mut request = embedding(lr_providers::EmbeddingInput::Single("text".into()));
    request.model = AUTO.into();

    let error = h.router.embed(&h.client_id, request).await.unwrap_err();

    assert!(
        matches!(
            error,
            AppError::RateLimitWithRetryAfter {
                retry_after_secs: 1..=30
            }
        ),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_embeddings_admit_exactly_the_strategy_request_limit() {
    let h = strategy_limited(2.0).await;
    let gate = h.script("a").hold();
    let rejected = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let router = h.router.clone();
        let client_id = h.client_id.clone();
        let rejected = rejected.clone();
        tasks.push(tokio::spawn(async move {
            let result = router
                .embed(
                    &client_id,
                    embedding(lr_providers::EmbeddingInput::Single("text".into())),
                )
                .await;
            if matches!(result, Err(AppError::StrategyRateLimited { .. })) {
                rejected.fetch_add(1, Ordering::SeqCst);
            }
            result.map(|_| ())
        }));
    }
    let script = h.script("a").clone();
    let seen = rejected.clone();
    eventually("every embedding to be admitted or rejected", move || {
        script.entered.load(Ordering::SeqCst) + seen.load(Ordering::SeqCst) == 6
    })
    .await;
    assert_eq!(h.script("a").entered.load(Ordering::SeqCst), 2);
    assert_eq!(rejected.load(Ordering::SeqCst), 4);
    gate.add_permits(6);
    for task in tasks {
        let _ = task.await.unwrap();
    }
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn embedding_strategy_share_carries_its_input_estimate_and_is_handed_off() {
    let h = strategy_limited(5.0).await;
    let gate = h.script("a").hold();
    let router = h.router.clone();
    let client_id = h.client_id.clone();
    let handoff = AdmissionHandoff::new();
    let call = tokio::spawn(handoff.clone().scope(async move {
        router
            .embed(
                &client_id,
                embedding(lr_providers::EmbeddingInput::Multiple(vec![
                    "x".repeat(400),
                    "y".repeat(40),
                ])),
            )
            .await
    }));
    let script = h.script("a").clone();
    eventually("the embedding to reach the provider", move || {
        script.entered.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(
        h.limiter().strategy_in_flight(&h.strategy_id).input_tokens,
        110,
        "the request's own estimate, not the strategy's chat average"
    );
    gate.add_permits(1);
    call.await.unwrap().unwrap();
    assert_eq!(handoff.len(), 1);
    drop(handoff);
    assert_eq!(h.strategy_in_flight(), 0);
}

#[tokio::test]
async fn direct_requests_reserve_client_and_strategy_limits() {
    let h = strategy_limited(1.0).await;
    h.limit_client(requests_per_minute(5.0));

    let first = h.router.admit_direct_request(&h.client_id).await.unwrap();
    assert!(first.is_reserved());
    assert_eq!(h.in_flight_requests(), 1);
    assert_eq!(h.strategy_in_flight(), 1);
    assert!(matches!(
        h.router.admit_direct_request(&h.client_id).await,
        Err(AppError::StrategyRateLimited { .. })
    ));
    assert_eq!(
        h.in_flight_requests(),
        1,
        "the denied admission holds nothing"
    );

    // Failure: both shares come back, nothing is charged.
    drop(first);
    assert_eq!(h.in_flight_requests(), 0);
    assert_eq!(h.strategy_in_flight(), 0);
    assert_eq!(h.recorded(RateLimitType::Requests).await, 0.0);

    // Success: the request is charged, the strategy share handed off.
    let handoff = AdmissionHandoff::new();
    let admitted = h.router.admit_direct_request(&h.client_id).await.unwrap();
    admitted.complete(Some(&handoff));
    assert_eq!(h.recorded(RateLimitType::Requests).await, 1.0);
    assert_eq!(h.in_flight_requests(), 0);
    assert_eq!(h.strategy_in_flight(), 1);
    drop(handoff);
    assert_eq!(h.strategy_in_flight(), 0);

    // Internal callers have no client and no strategy.
    assert!(!h
        .router
        .admit_direct_request("internal-test")
        .await
        .unwrap()
        .is_reserved());
}

#[tokio::test]
async fn client_denial_by_in_flight_requests_says_when_the_window_frees_up() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(requests_per_minute(1.0));
    let gate = h.script("a").hold();
    let router = h.router.clone();
    let client_id = h.client_id.clone();
    let first = tokio::spawn(async move { router.complete(&client_id, request("a/m")).await });
    let script = h.script("a").clone();
    eventually("the first request to reach the provider", move || {
        script.entered.load(Ordering::SeqCst) == 1
    })
    .await;
    // The in-flight request becomes recorded usage for a whole window once
    // it finishes, so room returns a window from now at the earliest.
    match h.complete("a/m").await {
        Err(AppError::RateLimitWithRetryAfter { retry_after_secs }) => {
            assert_eq!(retry_after_secs, 60)
        }
        other => panic!("expected a Retry-After denial, got {other:?}"),
    }
    gate.add_permits(1);
    first.await.unwrap().unwrap();
}

// ============================================================================
// n > 1 on providers that answer one choice
// ============================================================================

fn n_request(model: &str, n: u32) -> CompletionRequest {
    let mut request = request(model);
    request.n = Some(n);
    request
}

#[tokio::test]
async fn n_choices_are_topped_up_from_a_single_choice_provider() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(vec![RateLimiter::new(
        RateLimitType::InputTokens,
        1_000_000.0,
        60,
    )]);

    let (response, _) = h
        .router
        .complete(&h.client_id, n_request("a/m", 3))
        .await
        .unwrap();

    assert_eq!(h.script("a").calls(), 3);
    let indexes: Vec<u32> = response.choices.iter().map(|c| c.index).collect();
    assert_eq!(indexes, vec![0, 1, 2]);
    assert_eq!(response.usage.prompt_tokens, 3 * PROMPT_TOKENS);
    assert_eq!(response.usage.completion_tokens, 3 * COMPLETION_TOKENS);
    // Every call's usage is charged.
    assert_eq!(
        h.recorded(RateLimitType::InputTokens).await,
        (3 * PROMPT_TOKENS) as f64
    );
}

#[tokio::test]
async fn n_of_one_or_unset_makes_a_single_call() {
    let h = harness(vec![ok("a")]).await;
    h.router
        .complete(&h.client_id, n_request("a/m", 1))
        .await
        .unwrap();
    h.complete("a/m").await.unwrap();
    assert_eq!(h.script("a").calls(), 2);
}

#[tokio::test]
async fn each_n_choice_call_is_a_free_tier_request() {
    let h = harness_with(vec![ok("a")], |strategy| strategy.free_tier_only = true).await;
    h.router
        .config_manager
        .update(|config| {
            config.providers.push(lr_config::ProviderConfig {
                name: "a".into(),
                free_tier: Some(lr_config::FreeTierKind::RateLimitedFree {
                    max_rpm: 2,
                    max_rpd: 0,
                    max_tpm: 0,
                    max_tpd: 0,
                    max_monthly_calls: 0,
                    max_monthly_tokens: 0,
                }),
                ..lr_config::ProviderConfig::default_ollama()
            })
        })
        .unwrap();

    let error = h
        .router
        .complete(&h.client_id, n_request("a/m", 4))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("no room"), "{error}");
    // Two calls fit the free tier's 2 requests per minute; no third.
    assert_eq!(h.script("a").calls(), 2);
    let tracker = h.router.free_tier_manager.get_rate_tracker("a").unwrap();
    assert_eq!(tracker.minute_requests, 2);
}

#[test]
fn the_admission_estimate_covers_every_choice() {
    let mut request = request("a/m");
    request.max_tokens = Some(50);
    let one = Router::chat_usage_estimate(&request);
    request.n = Some(3);
    let three = Router::chat_usage_estimate(&request);
    assert_eq!(three.input_tokens, 3 * one.input_tokens);
    assert_eq!(three.output_tokens, 150);
}

#[tokio::test]
async fn a_failed_top_up_fails_the_request_but_charges_what_ran() {
    let h = harness(vec![ok("a")]).await;
    h.limit_client(vec![RateLimiter::new(
        RateLimitType::InputTokens,
        1_000_000.0,
        60,
    )]);
    let script = h.script("a").clone();
    let probed = script.clone();
    script.probe(move || {
        if probed.calls() == 3 {
            probed.set(Behavior::Fail(Fail::Unavailable));
        }
    });

    let error = h
        .router
        .complete(&h.client_id, n_request("a/m", 4))
        .await
        .unwrap_err();

    assert!(
        matches!(error, AppError::ProviderUnavailable { .. }),
        "{error:?}"
    );
    // Stopped at the failure, no further calls.
    assert_eq!(h.script("a").calls(), 3);
    // The two calls that answered are still charged.
    assert_eq!(
        h.recorded(RateLimitType::InputTokens).await,
        (2 * PROMPT_TOKENS) as f64
    );
}

// ============================================================================
// Local refusals versus upstream failures
// ============================================================================

/// What a server route does with a router error: record a failed request
/// (skipped by the metrics collector for a local refusal).
async fn complete_like_a_route(h: &Harness, model: &str) -> AppResult<()> {
    lr_types::with_upstream_probe(async {
        let result = h.complete(model).await.map(|_| ());
        if result.is_err() {
            h.router.metrics_collector.record_failure(
                &h.client_id,
                "unknown",
                "unknown",
                &h.strategy_id,
                1,
            );
        }
        result
    })
    .await
}

fn strategy_requests(h: &Harness) -> u64 {
    h.router
        .metrics_collector
        .get_recent_usage_for_strategy(&h.strategy_id, 60)
        .0
}

#[tokio::test]
async fn rate_limit_refusals_are_not_written_as_failed_requests() {
    let h = strategy_limited(1.0).await;
    // One request already counted fills the window.
    h.router
        .metrics_collector
        .record_success(&lr_monitoring::metrics::RequestMetrics {
            api_key_name: &h.client_id,
            provider: "a",
            model: "m",
            strategy_id: &h.strategy_id,
            input_tokens: 1,
            output_tokens: 1,
            cost_usd: 0.0,
            latency_ms: 1,
        });
    for model in ["a/m", AUTO, "a/m", AUTO] {
        assert!(complete_like_a_route(&h, model).await.is_err(), "{model}");
    }
    // The retries never reached a provider and do not keep the window full.
    assert_eq!(h.script("a").calls(), 0);
    assert_eq!(strategy_requests(&h), 1);

    // A client limit refusal is local too.
    let h = harness(vec![ok("a")]).await;
    h.limit_client(vec![RateLimiter::new(RateLimitType::Requests, 0.0, 60)]);
    assert!(complete_like_a_route(&h, "a/m").await.is_err());
    assert_eq!(h.script("a").calls(), 0);
    assert_eq!(strategy_requests(&h), 0);
}

#[tokio::test]
async fn upstream_failures_are_still_written_as_failed_requests() {
    // A provider 429 is the same error variant as a local refusal: what
    // counts is that the request reached the provider.
    for fail in [Fail::RateLimited(5), Fail::Unavailable, Fail::BadRequest] {
        let h = harness(vec![failing("a", fail)]).await;
        assert!(complete_like_a_route(&h, "a/m").await.is_err());
        assert_eq!(h.script("a").calls(), 1);
        assert_eq!(strategy_requests(&h), 1);
    }
}

// ============================================================================
// Free tiers only
// ============================================================================

fn rate_limited_free() -> lr_config::FreeTierKind {
    lr_config::FreeTierKind::RateLimitedFree {
        max_rpm: 100,
        max_rpd: 0,
        max_tpm: 0,
        max_tpd: 0,
        max_monthly_calls: 0,
        max_monthly_tokens: 0,
    }
}

/// A harness of one provider `a` with the given free tier, whose client may
/// use free tiers only.
async fn free_only(
    free_tier: lr_config::FreeTierKind,
    fallback: lr_config::FreeTierFallback,
) -> Harness {
    let h = harness_with(vec![ok("a")], |strategy| {
        strategy.free_tier_only = true;
        strategy.free_tier_fallback = fallback;
    })
    .await;
    h.router
        .config_manager
        .update(|config| {
            config.providers.push(lr_config::ProviderConfig {
                name: "a".into(),
                free_tier: Some(free_tier),
                ..lr_config::ProviderConfig::default_ollama()
            })
        })
        .unwrap();
    // Auto asks only models that are listed as embedding models.
    h.router.provider_registry.list_all_models().await.unwrap();
    h
}

async fn stream_to_end(h: &Harness, model: &str) -> AppResult<()> {
    let (stream, _) = h
        .router
        .stream_complete(&h.client_id, request(model))
        .await?;
    stream.collect::<Vec<_>>().await;
    Ok(())
}

/// The mock's model has a list price. Its provider never says it charged
/// anything, so the free tier stays in use.
#[tokio::test]
async fn a_list_price_does_not_put_a_free_tier_into_cost_backoff() {
    let h = free_only(rate_limited_free(), FreeTierFallback::Off).await;
    for _ in 0..2 {
        h.complete(AUTO).await.unwrap();
        stream_to_end(&h, AUTO).await.unwrap();
    }
    assert_eq!(h.script("a").calls(), 4);
    assert_eq!(h.router.free_tier_manager.check_cost_backoff("a"), None);
}

#[tokio::test]
async fn a_charge_the_provider_reports_does() {
    for streaming in [false, true] {
        let h = free_only(rate_limited_free(), FreeTierFallback::Off).await;
        *h.script("a").reported_cost.lock() = Some(0.01);
        if streaming {
            stream_to_end(&h, AUTO).await.unwrap();
        } else {
            h.complete(AUTO).await.unwrap();
        }
        assert!(h.router.free_tier_manager.check_cost_backoff("a").is_some());
        // Also for a model asked for by name, and on every endpoint.
        for model in [AUTO, "a/m"] {
            assert!(matches!(
                h.complete(model).await,
                Err(AppError::FreeTierExhausted { .. })
            ));
            assert!(matches!(
                stream_to_end(&h, model).await,
                Err(AppError::FreeTierExhausted { .. })
            ));
            for endpoint in [Endpoint::Embedding].into_iter().chain(AUDIO) {
                assert!(
                    matches!(
                        h.call(endpoint, model, false).await,
                        Err(AppError::FreeTierExhausted { .. })
                    ),
                    "{endpoint:?} {model}"
                );
            }
        }
        assert_eq!(h.script("a").calls(), 1);
    }
}

/// Spending a credit budget is what it is for.
#[tokio::test]
async fn a_reported_charge_on_credits_only_reduces_them() {
    let credits = lr_config::FreeTierKind::CreditBased {
        budget_usd: 5.0,
        reset_period: lr_config::FreeTierResetPeriod::Never,
        detection: lr_config::CreditDetection::LocalOnly,
    };
    let h = free_only(credits, FreeTierFallback::Off).await;
    *h.script("a").reported_cost.lock() = Some(0.01);
    for _ in 0..2 {
        h.complete(AUTO).await.unwrap();
    }
    let manager = &h.router.free_tier_manager;
    assert_eq!(manager.check_cost_backoff("a"), None);
    let used = manager.get_credit_tracker("a").unwrap().current_cost_usd;
    assert!((used - 0.02).abs() < 1e-9);
}

/// The endpoints next to chat that go through the router.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Endpoint {
    Embedding,
    Transcription,
    Translation,
    Speech,
}

const AUDIO: [Endpoint; 3] = [
    Endpoint::Transcription,
    Endpoint::Translation,
    Endpoint::Speech,
];

impl Harness {
    /// Send a request to `endpoint`; `paid`: after the user agreed to pay.
    async fn call(&self, endpoint: Endpoint, model: &str, paid: bool) -> AppResult<()> {
        let (router, client) = (&self.router, &self.client_id);
        match endpoint {
            Endpoint::Embedding => {
                let mut request = embedding(EmbeddingInput::Single("text".into()));
                request.model = model.into();
                if paid {
                    router.embed_with_paid_fallback(client, request).await
                } else {
                    router.embed(client, request).await
                }
                .map(|_| ())
            }
            Endpoint::Transcription => {
                let request = AudioTranscriptionRequest {
                    file: vec![0; 16_000],
                    file_name: "a.wav".into(),
                    model: model.into(),
                    language: None,
                    prompt: None,
                    response_format: None,
                    temperature: None,
                    timestamp_granularities: None,
                };
                if paid {
                    router.transcribe_with_paid_fallback(client, request).await
                } else {
                    router.transcribe(client, request).await
                }
                .map(|_| ())
            }
            Endpoint::Translation => {
                let request = AudioTranslationRequest {
                    file: vec![0; 16_000],
                    file_name: "a.wav".into(),
                    model: model.into(),
                    prompt: None,
                    response_format: None,
                    temperature: None,
                };
                if paid {
                    router
                        .translate_audio_with_paid_fallback(client, request)
                        .await
                } else {
                    router.translate_audio(client, request).await
                }
                .map(|_| ())
            }
            Endpoint::Speech => {
                let request = SpeechRequest {
                    model: model.into(),
                    input: "hello".into(),
                    voice: "alloy".into(),
                    response_format: None,
                    speed: None,
                };
                if paid {
                    router.speech_with_paid_fallback(client, request).await
                } else {
                    router.speech(client, request).await
                }
                .map(|_| ())
            }
        }
    }
}

#[tokio::test]
async fn free_tiers_only_holds_for_every_endpoint() {
    let endpoints = [Endpoint::Embedding].into_iter().chain(AUDIO);
    for (endpoint, model) in endpoints.flat_map(|e| [(e, "a/m"), (e, AUTO)]) {
        let h = free_only(lr_config::FreeTierKind::None, FreeTierFallback::Off).await;
        let result = h.call(endpoint, model, false).await;
        assert!(
            matches!(result, Err(AppError::FreeTierExhausted { .. })),
            "{endpoint:?} {model}: {result:?}"
        );
        assert_eq!(h.script("a").calls(), 0, "{endpoint:?} {model}");

        // With a paid fallback the caller is told, and may retry.
        let h = free_only(lr_config::FreeTierKind::None, FreeTierFallback::Allow).await;
        let result = h.call(endpoint, model, false).await;
        assert!(
            matches!(result, Err(AppError::FreeTierFallbackAvailable { .. })),
            "{endpoint:?} {model}: {result:?}"
        );
        h.call(endpoint, model, true).await.unwrap();
        assert_eq!(h.script("a").calls(), 1, "{endpoint:?} {model}");

        // A free tier with room answers, and counts the request.
        let h = free_only(rate_limited_free(), FreeTierFallback::Off).await;
        h.call(endpoint, model, false).await.unwrap();
        let tracker = h.router.free_tier_manager.get_rate_tracker("a").unwrap();
        assert_eq!(tracker.minute_requests, 1, "{endpoint:?} {model}");
    }
}

#[tokio::test]
async fn free_tiers_only_holds_for_requests_sent_past_the_router() {
    let h = free_only(lr_config::FreeTierKind::None, FreeTierFallback::Ask).await;
    let admit = |h: &Harness, paid| {
        let (router, client) = (h.router.clone(), h.client_id.clone());
        async move {
            router
                .admit_direct_model_request(&client, "a", "m", paid)
                .await
        }
    };
    assert!(matches!(
        admit(&h, false).await,
        Err(AppError::FreeTierFallbackAvailable { .. })
    ));
    assert!(admit(&h, true).await.is_ok());

    let h = free_only(rate_limited_free(), FreeTierFallback::Off).await;
    let counted = || {
        let tracker = h.router.free_tier_manager.get_rate_tracker("a");
        tracker.map_or(0, |tracker| tracker.minute_requests)
    };
    let admission = admit(&h, false).await.unwrap();
    assert_eq!(counted(), 0, "only a request that succeeded counts");
    admission.complete(None);
    assert_eq!(counted(), 1);
    // The app's own requests use the same free tier.
    h.router
        .admit_direct_model_request("internal-test", "a", "m", false)
        .await
        .unwrap()
        .complete(None);
    assert_eq!(counted(), 2);
}

/// A request the provider refused for what it is stays that error: paying
/// for another model would not help it.
#[tokio::test]
async fn auto_routed_audio_on_free_tiers_keeps_the_error_of_a_bad_request() {
    for endpoint in AUDIO {
        let h = free_only(rate_limited_free(), FreeTierFallback::Allow).await;
        h.script("a").set(Behavior::Fail(Fail::BadRequest));
        assert!(matches!(
            h.call(endpoint, AUTO, false).await,
            Err(AppError::ProviderStatus { status: 400, .. })
        ));
        h.script("a").set(Behavior::Fail(Fail::Unavailable));
        assert!(matches!(
            h.call(endpoint, AUTO, false).await,
            Err(AppError::FreeTierFallbackAvailable { .. })
        ));
    }
}

// ============================================================================
// Audio auto-routing
// ============================================================================

#[tokio::test]
async fn auto_routed_audio_answers_a_full_strategy_limit_with_its_wait() {
    for endpoint in AUDIO {
        let h = strategy_limited(1.0).await;
        h.router
            .metrics_collector
            .record_success(&lr_monitoring::metrics::RequestMetrics {
                api_key_name: "client",
                provider: "a",
                model: "m",
                strategy_id: &h.strategy_id,
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: 0.0,
                latency_ms: 1,
            });
        match h.call(endpoint, AUTO, false).await {
            Err(AppError::StrategyRateLimited {
                retry_after_secs, ..
            }) => assert!(retry_after_secs >= 1),
            other => panic!("{endpoint:?}: {other:?}"),
        }
        assert!(h.order().is_empty());
    }
}

#[tokio::test]
async fn auto_routed_audio_passes_the_shortest_backoff_on() {
    for endpoint in AUDIO {
        let h = harness(vec![ok("a"), ok("b")]).await;
        for (provider, wait) in [("a", 90), ("b", 30)] {
            h.router.free_tier_manager.record_rate_limit_error(
                provider,
                "m",
                429,
                Some(wait),
                None,
                false,
            );
        }
        match h.call(endpoint, AUTO, false).await {
            Err(AppError::RateLimitWithRetryAfter { retry_after_secs }) => {
                assert!((29..=30).contains(&retry_after_secs), "{retry_after_secs}")
            }
            other => panic!("{endpoint:?}: {other:?}"),
        }
        assert!(h.order().is_empty());

        // An error a provider answered with is not replaced by a wait.
        h.router.free_tier_manager.clear_backoff("a", "m");
        h.script("a").set(Behavior::Fail(Fail::Unavailable));
        assert!(matches!(
            h.call(endpoint, AUTO, false).await,
            Err(AppError::ProviderUnavailable { .. })
        ));
    }
}

#[tokio::test]
async fn auto_routed_audio_leaves_out_models_the_client_may_not_use() {
    for endpoint in AUDIO {
        let h = harness_with(vec![ok("a"), ok("b")], |strategy| {
            strategy
                .model_permissions
                .providers
                .insert("a".into(), lr_config::PermissionState::Off);
        })
        .await;
        h.call(endpoint, AUTO, false).await.unwrap();
        assert_eq!(h.order(), ["b"], "{endpoint:?}");
    }
}

// ============================================================================
// Cost of assessing candidates
// ============================================================================

/// The strategy's limits are the same for every candidate: how often they
/// are read does not depend on how many models there are.
#[tokio::test]
async fn strategy_limits_are_not_read_once_per_candidate() {
    let mut checks = Vec::new();
    for names in [
        vec!["a"],
        vec!["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"],
    ] {
        let h = harness_with(names.into_iter().map(ok).collect(), |strategy| {
            strategy.rate_limits = vec![StrategyRateLimit {
                limit_type: lr_config::RateLimitType::Requests,
                value: 100.0,
                time_window: RateLimitTimeWindow::Day,
                enabled: true,
            }];
        })
        .await;
        let before = strategy_limits::CHECKS.with(|checks| checks.get());
        h.complete(AUTO).await.unwrap();
        checks.push(strategy_limits::CHECKS.with(|checks| checks.get()) - before);
    }
    assert!(checks[0] > 0);
    assert_eq!(checks[0], checks[1]);
}

/// A full limit still shows for every candidate in the routing preview.
#[tokio::test]
async fn the_routing_preview_lists_a_full_strategy_limit() {
    let h = strategy_limited(0.0).await;
    let (_, strategy) = h.router.validate_client_and_strategy(&h.client_id).unwrap();
    let preview =
        h.router
            .routing_explanation(&strategy, &Default::default(), &request(AUTO), None);
    let candidates = &preview.routes[0].candidates;
    assert_eq!(candidates.len(), 2);
    for candidate in candidates {
        assert_eq!(candidate.exclusions, ["strategy_rate_limit"]);
        assert!(candidate.retry_after_secs.is_some_and(|secs| secs >= 1));
    }
}

/// Custom tools exist only in the Responses API: auto routing passes over the
/// models behind any other API, and one named explicitly is refused.
#[tokio::test]
async fn custom_tools_go_only_to_responses_upstreams() {
    let h = harness(vec![ok("a"), ok("responses")]).await;
    let with_tool = |model: &str| {
        let mut request = request(model);
        request.tools = Some(vec![lr_providers::Tool {
            tool_type: "custom".into(),
            function: lr_providers::FunctionDefinition {
                name: "apply_patch".into(),
                description: None,
                parameters: serde_json::Value::Null,
                strict: None,
            },
        }]);
        request
    };

    let (response, metadata) = h
        .router
        .complete(&h.client_id, with_tool(AUTO))
        .await
        .unwrap();
    assert_eq!(response.provider, "responses");
    assert_eq!(
        attempts(&metadata.unwrap()),
        pairs(&[("a", "custom_tools_unsupported"), ("responses", "success")])
    );
    let (stream, _) = h
        .router
        .stream_complete(&h.client_id, with_tool(AUTO))
        .await
        .unwrap();
    assert!(!collect(stream).await.is_empty());

    let refused = h.router.complete(&h.client_id, with_tool("a/m")).await;
    assert!(matches!(refused, Err(AppError::InvalidParams(_))));
    assert_eq!(h.order(), ["responses", "responses"]);
}

/// Auto routing passes over the models that cannot embed token ids; when none
/// can, their refusal is the answer.
#[tokio::test]
async fn token_ids_are_embedded_by_the_first_model_that_takes_them() {
    let h = harness(vec![failing("a", Fail::InvalidParams), ok("b")]).await;
    // Listed, so that their capabilities are the ones the mock reports.
    h.router.provider_registry.list_all_models().await.unwrap();
    let auto = |input| lr_providers::EmbeddingRequest {
        model: AUTO.into(),
        ..embedding(input)
    };
    let tokens = || auto(lr_providers::EmbeddingInput::Tokens(vec![vec![1, 2]]));
    h.router.embed(&h.client_id, tokens()).await.unwrap();
    assert_eq!(h.order(), ["a", "b"]);

    h.script("b").set(Behavior::Fail(Fail::InvalidParams));
    let refused = h.router.embed(&h.client_id, tokens()).await;
    assert!(matches!(refused, Err(AppError::InvalidParams(_))));

    // Text that one model refuses is refused.
    let text = auto(lr_providers::EmbeddingInput::Single("text".into()));
    let refused = h.router.embed(&h.client_id, text).await;
    assert!(matches!(refused, Err(AppError::InvalidParams(_))));
    assert_eq!(h.order(), ["a", "b", "a", "b", "a"]);
}
