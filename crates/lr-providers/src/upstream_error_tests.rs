//! Every provider reports an upstream failure with the type routing acts on:
//! a rate limit, an outage and a server that cannot be reached all lead to
//! the next model.

use crate::openai_compatible::stream_usage::test_support::stream_request;
use crate::ModelProvider;
use lr_types::{AppError, AppResult};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Every provider with its own request code, sending to `base`.
fn providers(base: &str) -> Vec<Box<dyn ModelProvider>> {
    let key = || "test-key".to_string();
    let base = || base.to_string();
    vec![
        Box::new(crate::anthropic::AnthropicProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::cerebras::CerebrasProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::cohere::CohereProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::deepinfra::DeepInfraProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::gemini::GeminiProvider::with_base_url(key(), base())),
        Box::new(crate::gpt4all::GPT4AllProvider::with_base_url(base())),
        Box::new(crate::groq::GroqProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::jan::JanProvider::with_base_url(base())),
        Box::new(crate::llamacpp::LlamaCppProvider::with_base_url(base())),
        Box::new(crate::lmstudio::LMStudioProvider::with_base_url(base())),
        Box::new(crate::localai::LocalAIProvider::with_base_url(base())),
        Box::new(crate::mistral::MistralProvider::with_base_url(key(), Some(base())).unwrap()),
        Box::new(crate::ollama::OllamaProvider::with_base_url(base())),
        Box::new(crate::perplexity::PerplexityProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::togetherai::TogetherAIProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::xai::XAIProvider::with_base_url(key(), base()).unwrap()),
        Box::new(crate::openai_compatible::OpenAICompatibleProvider::new(
            "compatible".to_string(),
            base(),
            Some(key()),
        )),
    ]
}

/// The error of one chat request, sent as a stream or not.
async fn failure(provider: &dyn ModelProvider, stream: bool) -> AppError {
    let mut request = stream_request("some-model");
    request.stream = stream;
    let result: AppResult<()> = if stream {
        provider.stream_complete(request).await.map(|_| ())
    } else {
        provider.complete(request).await.map(|_| ())
    };
    match result {
        Ok(()) => panic!("{} answered (stream={stream})", provider.name()),
        Err(error) => error,
    }
}

async fn answering(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_rate_limit_keeps_its_retry_after() {
    let server = answering(
        ResponseTemplate::new(429)
            .insert_header("Retry-After", "7")
            .set_body_json(serde_json::json!({"error": {"message": "slow down"}})),
    )
    .await;
    for provider in providers(&server.uri()) {
        for stream in [false, true] {
            let error = failure(provider.as_ref(), stream).await;
            assert!(
                matches!(
                    error,
                    AppError::RateLimitWithRetryAfter {
                        retry_after_secs: 7
                    }
                ),
                "{} (stream={stream}): {error:?}",
                provider.name()
            );
        }
    }
}

#[tokio::test]
async fn an_outage_is_reported_as_unavailable() {
    let server = answering(ResponseTemplate::new(503).set_body_string("overloaded")).await;
    for provider in providers(&server.uri()) {
        for stream in [false, true] {
            let error = failure(provider.as_ref(), stream).await;
            assert!(
                matches!(&error, AppError::ProviderUnavailable { status: 503, message, .. }
                    if message.contains("overloaded")),
                "{} (stream={stream}): {error:?}",
                provider.name()
            );
        }
    }
}

#[tokio::test]
async fn a_server_that_is_not_running_is_reported_as_unavailable() {
    // A port that was just free, and so has nothing listening on it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);

    for provider in providers(&format!("http://{address}")) {
        for stream in [false, true] {
            let error = failure(provider.as_ref(), stream).await;
            let AppError::ProviderUnavailable { message, .. } = &error else {
                panic!("{} (stream={stream}): {error:?}", provider.name());
            };
            assert!(
                !message.contains(&address.to_string()),
                "the URL stays out of the message: {message}"
            );
        }
    }
}

#[tokio::test]
async fn a_rejected_request_keeps_its_status_and_text() {
    let server = answering(ResponseTemplate::new(400).set_body_string("bad temperature")).await;
    for provider in providers(&server.uri()) {
        let error = failure(provider.as_ref(), false).await;
        assert!(
            matches!(&error, AppError::ProviderStatus { status: 400, message }
                if message.contains("bad temperature")),
            "{}: {error:?}",
            provider.name()
        );
    }
}

#[tokio::test]
async fn a_rejected_key_names_the_provider() {
    let server = answering(ResponseTemplate::new(401).set_body_string("invalid key")).await;
    let provider =
        crate::groq::GroqProvider::with_base_url("test-key".to_string(), server.uri()).unwrap();
    let error = failure(&provider, false).await;
    assert!(
        matches!(&error, AppError::ProviderStatus { status: 401, message }
            if message == "Groq rejected the API key: invalid key"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_model_ollama_does_not_have_is_reported_by_name() {
    let server = answering(
        ResponseTemplate::new(404)
            .set_body_json(serde_json::json!({"error": "model 'some-model' not found"})),
    )
    .await;
    let provider = crate::ollama::OllamaProvider::with_base_url(server.uri());
    let error = failure(&provider, true).await;
    assert!(
        matches!(&error, AppError::ModelNotFound { model } if model == "some-model"),
        "{error:?}"
    );
}
