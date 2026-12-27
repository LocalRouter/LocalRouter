//! Routes driven against a stand-in for OpenAI on this machine, from
//! the request a client sends to the bytes it gets back.

use axum::extract::{FromRequest, Multipart};
use axum::response::Response;
use base64::Engine;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

struct FixedProvider(Arc<dyn ModelProvider>);

#[async_trait]
impl ProviderFactory for FixedProvider {
    fn provider_type(&self) -> &str {
        "fixed"
    }
    fn display_name(&self) -> &str {
        "Fixed"
    }
    fn category(&self) -> ProviderCategory {
        ProviderCategory::Generic
    }
    fn description(&self) -> &str {
        "One provider made by a test"
    }
    fn setup_parameters(&self) -> Vec<SetupParameter> {
        vec![]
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

/// The harness with a second provider, `upstream`: OpenAI's, at `server`.
async fn with_upstream(server: &MockServer) -> Harness {
    let h = harness(false, vec![], |_| {}).await;
    let provider =
        lr_providers::openai::OpenAIProvider::with_base_url("test-key".into(), server.uri())
            .unwrap();
    let providers = &h.state.provider_registry;
    providers.register_factory(Arc::new(FixedProvider(Arc::new(provider))));
    providers
        .create_provider("upstream".into(), "fixed".into(), HashMap::new())
        .await
        .unwrap();
    h
}

fn auth(h: &Harness) -> Extension<AuthContext> {
    Extension(AuthContext {
        api_key_id: h.client_id.clone(),
        credential_scope: None,
        model_selection: None,
    })
}

fn client_auth(h: &Harness) -> Option<Extension<ClientAuthContext>> {
    Some(Extension(ClientAuthContext {
        client_id: h.client_id.clone(),
    }))
}

async fn body(response: Response) -> (Option<String>, String) {
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get("content-type")
        .map(|value| value.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (content_type, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn embeddings_are_encoded_as_the_client_asked() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "model": "embed",
            "data": [{"object": "embedding", "index": 0, "embedding": [0.5, -2.0]}],
            "usage": {"prompt_tokens": 1, "total_tokens": 1},
        })))
        .mount(&server)
        .await;
    let h = with_upstream(&server).await;
    let bytes: Vec<u8> = [0.5f32, -2.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    for (asked, expected, sent) in [
        (None, json!([0.5, -2.0]), None),
        (Some("float"), json!([0.5, -2.0]), Some("float")),
        (Some("base64"), json!(encoded), None),
    ] {
        let mut request = json!({"model": "upstream/embed", "input": "hi"});
        if let Some(asked) = asked {
            request["encoding_format"] = asked.into();
        }
        let response = crate::routes::embeddings(
            State(h.state.clone()),
            auth(&h),
            client_auth(&h),
            crate::routes::gateway_json::TypedJson(serde_json::from_value(request).unwrap()),
        )
        .await
        .unwrap_or_else(IntoResponse::into_response);
        let (_, body) = body(response).await;
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["data"][0]["embedding"], expected, "{asked:?}");
        let upstream: Value = server
            .received_requests()
            .await
            .unwrap()
            .last()
            .unwrap()
            .body_json()
            .unwrap();
        assert_eq!(
            upstream.get("encoding_format").and_then(Value::as_str),
            sent,
            "{asked:?}"
        );
    }
}

async fn audio_form(fields: &[(&str, &str)]) -> Multipart {
    let mut form = String::from(
        "--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\
         Content-Type: audio/wav\r\n\r\nRIFF\r\n",
    );
    for (name, value) in fields {
        form.push_str(&format!(
            "--X\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    form.push_str("--X--\r\n");
    let request = axum::http::Request::builder()
        .method("POST")
        .header("content-type", "multipart/form-data; boundary=X")
        .body(axum::body::Body::from(form))
        .unwrap();
    Multipart::from_request(request, &()).await.unwrap()
}

#[tokio::test]
async fn subtitles_are_returned_as_text_and_details_as_json() {
    let srt = "1\n00:00:00,000 --> 00:00:01,000\nHello\n";
    for route in ["transcriptions", "translations"] {
        for (format, upstream, content_type) in [
            (
                "srt",
                ResponseTemplate::new(200).set_body_string(srt),
                "text/plain; charset=utf-8",
            ),
            (
                "verbose_json",
                ResponseTemplate::new(200)
                    .set_body_json(json!({"text": "Hello", "language": "en", "duration": 1.0})),
                "application/json",
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(format!("/audio/{route}")))
                .respond_with(upstream)
                .mount(&server)
                .await;
            let h = with_upstream(&server).await;
            let form =
                audio_form(&[("model", "upstream/whisper-1"), ("response_format", format)]).await;
            let response = if route == "transcriptions" {
                crate::routes::audio_transcriptions(
                    State(h.state.clone()),
                    auth(&h),
                    client_auth(&h),
                    form,
                )
                .await
            } else {
                crate::routes::audio_translations(
                    State(h.state.clone()),
                    auth(&h),
                    client_auth(&h),
                    form,
                )
                .await
            }
            .unwrap_or_else(IntoResponse::into_response);
            let (sent_type, body) = body(response).await;
            assert_eq!(sent_type.as_deref(), Some(content_type));
            if format == "srt" {
                assert_eq!(body, srt);
            } else {
                let body: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(body["text"], "Hello");
                assert_eq!(body["language"], "en");
            }
        }
    }
}

/// What a Responses API upstream sends for a short answer with reasoning.
fn native_events(last: Value) -> Vec<Value> {
    let mut events = vec![
        json!({"type": "response.created", "response": {"id": "resp_up", "status": "in_progress"}}),
        json!({"type": "response.in_progress", "response": {"id": "resp_up"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
            "item": {"type": "reasoning", "id": "rs_1"}}),
        json!({"type": "response.output_item.done", "output_index": 0,
            "item": {"type": "reasoning", "id": "rs_1", "encrypted_content": "opaque"}}),
        json!({"type": "response.output_item.added", "output_index": 1,
            "item": {"type": "message", "id": "msg_1"}}),
        json!({"type": "response.content_part.added", "item_id": "msg_1", "output_index": 1}),
        json!({"type": "response.output_text.delta", "item_id": "msg_1", "delta": "Half an ans"}),
        last,
    ];
    for (number, event) in events.iter_mut().enumerate() {
        event["sequence_number"] = number.into();
    }
    events
}

#[tokio::test]
async fn native_events_reach_a_responses_client_and_stay_out_of_chat() {
    let usage = json!({"input_tokens": 9, "output_tokens": 4, "total_tokens": 13});
    for (last, finish_reason) in [
        (
            json!({"type": "response.completed", "response": {"id": "resp_up",
                "status": "completed", "output": [], "usage": usage}}),
            "stop",
        ),
        (
            json!({"type": "response.incomplete", "response": {"id": "resp_up",
                "status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"},
                "output": [], "usage": usage}}),
            "length",
        ),
    ] {
        let h = harness(false, vec![], |_| {}).await;
        let events = native_events(last);
        *h.provider.native_events.lock() = events.clone();

        let received = h
            .post_stream(json!({"model": MODEL, "input": "Hi", "store": false}))
            .await;
        assert_eq!(event_types(&received), event_types(&events));
        assert_sequenced(&received);
        let end = &received.last().unwrap()["response"];
        assert_eq!(end["usage"], usage);
        assert!(end["id"].as_str().unwrap().starts_with("resp_"));

        let (status, body) = h
            .post_chat(json!({"model": MODEL, "stream": true,
                "stream_options": {"include_usage": true},
                "messages": [{"role": "user", "content": "Hi"}]}))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("__native"), "{body}");
        let chunks = chat_chunks(&body);
        // The opening, the text, the end, and our own chunk with the usage.
        assert_eq!(chunks.len(), 4, "{body}");
        assert_eq!(chunks[1]["choices"][0]["delta"]["content"], "Half an ans");
        assert_eq!(chunks[2]["choices"][0]["finish_reason"], finish_reason);
        assert_eq!(chunks[3]["usage"]["prompt_tokens"], 9);
    }
}

#[tokio::test]
async fn responses_usage_breaks_out_cached_and_reasoning_tokens() {
    let mut answer = text("Hello there");
    answer.usage.prompt_tokens_details = Some(lr_providers::PromptTokensDetails {
        cached_tokens: Some(8),
        cache_creation_tokens: None,
        cache_read_tokens: None,
        anthropic_cache_creation_1h_tokens: None,
    });
    answer.usage.completion_tokens_details = Some(lr_providers::CompletionTokensDetails {
        reasoning_tokens: Some(3),
        thinking_tokens: None,
        audio_tokens: None,
    });
    let expected = json!({
        "input_tokens": 10, "input_tokens_details": {"cached_tokens": 8},
        "output_tokens": 5, "output_tokens_details": {"reasoning_tokens": 3},
        "total_tokens": 15,
    });
    let h = harness(false, vec![answer.clone(), answer], |_| {}).await;
    h.provider
        .stream_usage
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let request = json!({"model": MODEL, "input": "Hi", "store": false});
    let (_, body) = h.post_json(request.clone()).await;
    assert_eq!(body["usage"], expected);
    let events = h.post_stream(request).await;
    assert_eq!(events.last().unwrap()["response"]["usage"], expected);
}
