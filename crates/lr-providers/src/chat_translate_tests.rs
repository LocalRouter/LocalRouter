//! What each provider with a request format of its own puts on the wire for
//! JSON output and for images.

use crate::openai_compatible::stream_usage::test_support::stream_request;
use crate::{ChatMessageContent, CompletionRequest, ModelProvider, ResponseFormat};
use lr_types::{AppError, AppResult};
use serde_json::{json, Value};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const PIXEL: &str = "data:image/png;base64,AAAA";

fn provider(name: &str, base: String) -> Box<dyn ModelProvider> {
    let key = "test-key".to_string();
    match name {
        "cohere" => Box::new(crate::cohere::CohereProvider::with_base_url(key, base).unwrap()),
        "gpt4all" => Box::new(crate::gpt4all::GPT4AllProvider::with_base_url(base)),
        "jan" => Box::new(crate::jan::JanProvider::with_base_url(base)),
        "llamacpp" => Box::new(crate::llamacpp::LlamaCppProvider::with_base_url(base)),
        "lmstudio" => Box::new(crate::lmstudio::LMStudioProvider::with_base_url(base)),
        "localai" => Box::new(crate::localai::LocalAIProvider::with_base_url(base)),
        "ollama" => Box::new(crate::ollama::OllamaProvider::with_base_url(base)),
        other => panic!("no provider {other}"),
    }
}

async fn send(provider: &dyn ModelProvider, request: CompletionRequest) -> AppResult<()> {
    if request.stream {
        provider.stream_complete(request).await.map(|_| ())
    } else {
        provider.complete(request).await.map(|_| ())
    }
}

/// The bodies `name` sends for `request`, as a whole answer and as a stream.
/// The server fails both, which does not matter here.
async fn bodies(name: &str, request: &CompletionRequest) -> Vec<Value> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let provider = provider(name, server.uri());
    for stream in [false, true] {
        let mut request = request.clone();
        request.stream = stream;
        send(provider.as_ref(), request).await.unwrap_err();
    }
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2, "{name}");
    received
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect()
}

fn schema() -> Value {
    json!({"type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"]})
}

fn json_object() -> ResponseFormat {
    ResponseFormat::JsonObject {
        format_type: "json_object".into(),
    }
}

fn json_schema() -> ResponseFormat {
    ResponseFormat::JsonSchema {
        format_type: "json_schema".into(),
        schema: schema(),
    }
}

fn setting(body: &Value) -> Option<&Value> {
    body.get("format").or_else(|| body.get("response_format"))
}

#[tokio::test]
async fn json_output_is_sent_in_each_providers_form() {
    let openai_schema = |schema: Value| {
        json!({"type": "json_schema",
               "json_schema": {"name": "response", "strict": true, "schema": schema}})
    };
    let object = json!({"type": "json_object"});
    for (name, for_object, for_schema) in [
        ("ollama", json!("json"), schema()),
        (
            "cohere",
            object.clone(),
            json!({"type": "json_object", "json_schema": schema()}),
        ),
        (
            "lmstudio",
            openai_schema(json!({"type": "object"})),
            openai_schema(schema()),
        ),
        ("localai", object.clone(), openai_schema(schema())),
        ("jan", object.clone(), openai_schema(schema())),
        ("llamacpp", object, openai_schema(schema())),
    ] {
        for (format, expected) in [(json_object(), for_object), (json_schema(), for_schema)] {
            let mut request = stream_request("m");
            request.response_format = Some(format);
            for body in bodies(name, &request).await {
                assert_eq!(setting(&body), Some(&expected), "{name}");
                assert_eq!(body["messages"].as_array().unwrap().len(), 1, "{name}");
            }
        }
        let mut text = stream_request("m");
        text.response_format = Some(ResponseFormat::JsonObject {
            format_type: "text".into(),
        });
        for body in bodies(name, &text).await {
            assert_eq!(setting(&body), None, "{name}");
        }
    }
}

#[tokio::test]
async fn json_output_with_tools_is_asked_for_in_words() {
    for name in [
        "ollama", "cohere", "lmstudio", "localai", "jan", "llamacpp", "gpt4all",
    ] {
        let mut request = stream_request("m");
        request.response_format = Some(json_schema());
        request.tools = Some(vec![serde_json::from_value(json!({
            "type": "function",
            "function": {"name": "lookup", "parameters": {"type": "object"}},
        }))
        .unwrap()]);
        for body in bodies(name, &request).await {
            assert_eq!(setting(&body), None, "{name}");
            assert!(body.get("tools").is_some(), "{name}");
            let system = &body["messages"][0];
            assert_eq!(system["role"], "system", "{name}");
            let text = system["content"].as_str().unwrap();
            assert!(text.contains(&schema().to_string()), "{name}: {text}");
        }
    }
}

#[tokio::test]
async fn tools_cohere_may_not_call_give_way_to_json_output() {
    let mut request = stream_request("m");
    request.response_format = Some(json_object());
    request.tools = Some(vec![serde_json::from_value(json!({
        "type": "function",
        "function": {"name": "lookup", "parameters": {"type": "object"}},
    }))
    .unwrap()]);
    request.tool_choice = Some(crate::ToolChoice::Auto("none".into()));
    for body in bodies("cohere", &request).await {
        assert_eq!(setting(&body), Some(&json!({"type": "json_object"})));
        assert!(body.get("tools").is_none() && body.get("tool_choice").is_none());
    }
}

#[tokio::test]
async fn gpt4all_is_asked_in_words() {
    let mut request = stream_request("m");
    request.response_format = Some(json_object());
    for body in bodies("gpt4all", &request).await {
        assert_eq!(setting(&body), None);
        let text = body["messages"][0]["content"].as_str().unwrap();
        assert!(text.contains("JSON object"));
    }
}

fn with_picture(url: &str) -> CompletionRequest {
    let mut request = stream_request("m");
    request.messages[0].content = serde_json::from_value(json!([
        {"type": "text", "text": "What is this?"},
        {"type": "image_url", "image_url": {"url": url}},
    ]))
    .unwrap();
    assert!(matches!(
        request.messages[0].content,
        ChatMessageContent::Parts(_)
    ));
    request
}

#[tokio::test]
async fn images_reach_ollama_and_cohere() {
    for body in bodies("ollama", &with_picture(PIXEL)).await {
        assert_eq!(
            body["messages"][0],
            json!({"role": "user", "content": "What is this?", "images": ["AAAA"]})
        );
    }
    for url in [PIXEL, "https://example.com/a.png"] {
        for body in bodies("cohere", &with_picture(url)).await {
            assert_eq!(
                body["messages"][0]["content"],
                json!([
                    {"type": "text", "text": "What is this?"},
                    {"type": "image_url", "image_url": {"url": url}},
                ])
            );
        }
    }
}

/// An image that cannot be sent is an error, and nothing is sent.
#[tokio::test]
async fn an_image_a_provider_cannot_take_is_refused() {
    let server = MockServer::start().await;
    let remote = with_picture("https://example.com/a.png");
    let mut in_system = with_picture(PIXEL);
    in_system.messages[0].role = "system".into();
    for (name, request) in [("ollama", remote), ("cohere", in_system)] {
        let provider = provider(name, server.uri());
        for stream in [false, true] {
            let mut request = request.clone();
            request.stream = stream;
            let error = send(provider.as_ref(), request).await.unwrap_err();
            assert!(
                matches!(error, AppError::UnsupportedInput(_)),
                "{name}: {error:?}"
            );
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}
