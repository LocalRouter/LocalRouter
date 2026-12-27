//! Reading the answer of an OpenAI-style transcription or translation.

use crate::AudioTranscriptionResponse;
use lr_types::{AppError, AppResult};
use serde_json::Value;

/// Whether an answer in this `response_format` is the text itself and not a
/// JSON object that holds it.
pub fn is_plain_text(response_format: Option<&str>) -> bool {
    matches!(response_format, Some("text" | "srt" | "vtt"))
}

/// The transcript in a successful answer to a request for `response_format`.
pub(crate) async fn read(
    response: reqwest::Response,
    response_format: Option<&str>,
) -> AppResult<AudioTranscriptionResponse> {
    let unreadable = |e: reqwest::Error| {
        AppError::Provider(format!(
            "Failed to parse transcription response: {}",
            e.without_url()
        ))
    };
    if !is_plain_text(response_format) {
        return response.json().await.map_err(unreadable);
    }
    let json = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim_start().starts_with("application/json"));
    let body = response.text().await.map_err(unreadable)?;
    // Some servers wrap the text in JSON for every format.
    let wrapped = json
        .then(|| serde_json::from_str::<Value>(&body).ok())
        .flatten()
        .and_then(|value| match value {
            Value::String(text) => Some(text),
            value => value.get("text")?.as_str().map(str::to_string),
        });
    Ok(AudioTranscriptionResponse {
        text: wrapped.unwrap_or(body),
        task: None,
        language: None,
        duration: None,
        words: None,
        segments: None,
    })
}

#[cfg(test)]
mod tests {
    use crate::{AudioTranscriptionRequest, AudioTranslationRequest, ModelProvider};
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const SRT: &str = "1\n00:00:00,000 --> 00:00:01,000\nHello.\n\n";

    fn providers(base: &str) -> Vec<(Box<dyn ModelProvider>, bool)> {
        let key = "test-key".to_string();
        vec![
            (
                Box::new(
                    crate::openai::OpenAIProvider::with_base_url(key.clone(), base.to_string())
                        .unwrap(),
                ),
                true,
            ),
            (
                Box::new(
                    crate::groq::GroqProvider::with_base_url(key.clone(), base.to_string())
                        .unwrap(),
                ),
                true,
            ),
            (
                Box::new(
                    crate::deepinfra::DeepInfraProvider::with_base_url(
                        key.clone(),
                        base.to_string(),
                    )
                    .unwrap(),
                ),
                true,
            ),
            (
                Box::new(
                    crate::togetherai::TogetherAIProvider::with_base_url(key, base.to_string())
                        .unwrap(),
                ),
                false,
            ),
        ]
    }

    async fn texts(answer: ResponseTemplate, format: &str) -> Vec<String> {
        let server = MockServer::start().await;
        for route in ["/audio/transcriptions", "/audio/translations"] {
            Mock::given(path(route))
                .respond_with(answer.clone())
                .mount(&server)
                .await;
        }
        let mut texts = Vec::new();
        for (provider, translates) in providers(&server.uri()) {
            let transcript = provider
                .transcribe(AudioTranscriptionRequest {
                    file: vec![0],
                    file_name: "a.wav".into(),
                    model: "whisper-1".into(),
                    language: None,
                    prompt: None,
                    response_format: Some(format.into()),
                    temperature: None,
                    timestamp_granularities: None,
                })
                .await
                .unwrap();
            texts.push(transcript.text);
            if translates {
                let translation = provider
                    .translate_audio(AudioTranslationRequest {
                        file: vec![0],
                        file_name: "a.wav".into(),
                        model: "whisper-1".into(),
                        prompt: None,
                        response_format: Some(format.into()),
                        temperature: None,
                    })
                    .await
                    .unwrap();
                texts.push(translation.text);
            }
        }
        assert_eq!(texts.len(), 7);
        texts
    }

    #[tokio::test]
    async fn subtitles_and_plain_text_are_taken_as_they_are() {
        for format in ["srt", "vtt", "text"] {
            let answer = ResponseTemplate::new(200).set_body_raw(SRT, "text/plain; charset=utf-8");
            for text in texts(answer, format).await {
                assert_eq!(text, SRT, "{format}");
            }
        }
    }

    #[tokio::test]
    async fn text_wrapped_in_json_is_unwrapped() {
        for format in ["srt", "json", "verbose_json"] {
            let answer = ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": SRT}));
            for text in texts(answer, format).await {
                assert_eq!(text, SRT, "{format}");
            }
        }
        let answer = ResponseTemplate::new(200).set_body_json("Hello.");
        for text in texts(answer, "text").await {
            assert_eq!(text, "Hello.");
        }
    }
}
