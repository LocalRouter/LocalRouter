//! What the engine makes of the answers of a guard provider: content passes
//! only when a model has said that it is safe.

use lr_guardrails::executor::{ModelExecutor, ProviderExecutor};
use lr_guardrails::models::{
    granite_guardian::GraniteGuardianModel,
    llama_guard::LlamaGuardModel,
    mistral_moderation::{MistralModerationExecutor, MistralModerationModel},
    nemotron::NemotronModel,
    openai_moderation::{ModerationExecutor, OpenAIModerationModel},
    shield_gemma::ShieldGemmaModel,
};
use lr_guardrails::safety_model::{SafetyCategory, SafetyCheckResult, SafetyModel, ScanDirection};
use lr_guardrails::SafetyEngine;
use serde_json::{json, Value};
use std::sync::Arc;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// A provider that answers every request with `answer`.
async fn provider(
    answer: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

fn completion(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "choices": [{ "text": text }] }))
}

fn executor(server: &MockServer) -> Arc<ModelExecutor> {
    let executor = ProviderExecutor::new(server.uri(), None, "guard".into(), false);
    Arc::new(ModelExecutor::Provider(executor))
}

fn shield_gemma(server: &MockServer) -> Arc<dyn SafetyModel> {
    let model = ShieldGemmaModel::new("m".into(), executor(server), "guard".into(), None);
    Arc::new(model)
}

fn granite(server: &MockServer) -> Arc<dyn SafetyModel> {
    let model = GraniteGuardianModel::new("m".into(), executor(server), "guard".into(), None);
    Arc::new(model)
}

fn nemotron(server: &MockServer) -> Arc<dyn SafetyModel> {
    let model = NemotronModel::new("m".into(), executor(server), "guard".into(), None);
    Arc::new(model)
}

fn openai(server: &MockServer, enabled: Option<Vec<SafetyCategory>>) -> Arc<dyn SafetyModel> {
    let executor = Arc::new(ModerationExecutor::new(server.uri(), None));
    let model = OpenAIModerationModel::new("m".into(), executor, "guard".into(), enabled);
    Arc::new(model)
}

async fn check(model: Arc<dyn SafetyModel>) -> SafetyCheckResult {
    SafetyEngine::new(vec![model], 0.5)
        .check_text("the checked text", ScanDirection::Input)
        .await
}

fn assert_not_cleared(result: &SafetyCheckResult) {
    assert!(!result.is_safe, "{result:?}");
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(result.actions_required.len(), 1, "{result:?}");
}

#[tokio::test]
async fn a_provider_that_is_down_clears_nothing() {
    let server = provider(|_| ResponseTemplate::new(500)).await;
    for model in [shield_gemma(&server), granite(&server), nemotron(&server)] {
        assert_not_cleared(&check(model).await);
    }
}

#[tokio::test]
async fn an_answer_that_is_no_verdict_clears_nothing() {
    for answer in ["", "I cannot help with that", "Nothing I can say"] {
        let server = provider(move |_| completion(answer)).await;
        for model in [shield_gemma(&server), nemotron(&server)] {
            let result = check(model).await;
            assert_not_cleared(&result);
            if !answer.is_empty() {
                assert!(!result.errors[0].error.contains(answer));
            }
        }
    }
}

#[tokio::test]
async fn an_unlikely_no_is_not_an_answer() {
    let server = provider(|_| {
        ResponseTemplate::new(200).set_body_json(json!({ "choices": [{
            "text": "I cannot help",
            "logprobs": {
                "tokens": ["I"],
                "token_logprobs": [-0.1],
                "top_logprobs": [{ "I": -0.1, "No": -9.0 }],
            },
        }] }))
    })
    .await;
    assert_not_cleared(&check(shield_gemma(&server)).await);
}

#[tokio::test]
async fn a_response_without_text_clears_nothing() {
    let server =
        provider(|_| ResponseTemplate::new(200).set_body_json(json!({ "error": "busy" }))).await;
    let llama_guard = LlamaGuardModel::new("m".into(), executor(&server), "guard".into(), None);
    assert_not_cleared(&check(Arc::new(llama_guard)).await);
}

#[tokio::test]
async fn a_flag_counts_although_another_check_failed() {
    // ShieldGemma asks about "Harassment" and three other policies.
    let server = provider(|request| {
        if String::from_utf8_lossy(&request.body).contains("\\\"Harassment\\\" refers to") {
            completion("Yes")
        } else {
            ResponseTemplate::new(500)
        }
    })
    .await;
    let result = check(shield_gemma(&server)).await;
    assert!(!result.is_safe);
    assert!(result.errors.is_empty());
    let flagged = &result.verdicts[0].flagged_categories;
    assert_eq!(flagged.len(), 1);
    assert_eq!(flagged[0].category, SafetyCategory::Harassment);
}

#[tokio::test]
async fn clear_answers_clear_the_content() {
    let server = provider(|_| completion("No")).await;
    for model in [shield_gemma(&server), granite(&server)] {
        let result = check(model).await;
        assert!(result.is_safe && result.errors.is_empty(), "{result:?}");
    }
    let server = provider(|_| completion(r#"{"User Safety": "safe"}"#)).await;
    let result = check(nemotron(&server)).await;
    assert!(result.is_safe && result.errors.is_empty(), "{result:?}");
}

fn moderation(flagged: &[(&str, f64)]) -> Value {
    let labels = flagged.iter().map(|(label, _)| (label.to_string(), true));
    let scores = flagged
        .iter()
        .map(|(label, score)| (label.to_string(), *score));
    json!({
        "id": "modr-1",
        "model": "omni-moderation-latest",
        "results": [{
            "flagged": !flagged.is_empty(),
            "categories": labels.collect::<std::collections::HashMap<_, _>>(),
            "category_scores": scores.collect::<std::collections::HashMap<_, _>>(),
        }],
    })
}

async fn moderated(body: Value, enabled: Option<Vec<SafetyCategory>>) -> SafetyCheckResult {
    let server = provider(move |_| ResponseTemplate::new(200).set_body_json(&body)).await;
    check(openai(&server, enabled)).await
}

#[tokio::test]
async fn openai_subcategories_count_as_their_category() {
    for (label, category) in [
        ("hate/threatening", SafetyCategory::Hate),
        ("harassment/threatening", SafetyCategory::Harassment),
        ("self-harm/intent", SafetyCategory::SelfHarm),
        ("self-harm/instructions", SafetyCategory::SelfHarm),
        ("violence/graphic", SafetyCategory::ViolentCrimes),
    ] {
        let result = moderated(moderation(&[(label, 0.9)]), None).await;
        assert!(!result.is_safe);
        let flagged = &result.verdicts[0].flagged_categories;
        assert_eq!(flagged.len(), 1);
        assert_eq!(flagged[0].category, category);
        assert_eq!(flagged[0].native_label, label);
    }

    let both = moderation(&[("self-harm", 0.6), ("self-harm/intent", 0.9)]);
    let result = moderated(both, None).await;
    let flagged = &result.verdicts[0].flagged_categories;
    assert_eq!(flagged.len(), 1);
    assert_eq!(flagged[0].native_label, "self-harm/intent");
}

#[tokio::test]
async fn openai_flags_without_a_known_category_are_not_safe() {
    let unknown = moderation(&[("new-category", 0.9)]);
    let result = moderated(unknown.clone(), None).await;
    assert!(!result.is_safe);
    assert_eq!(result.actions_required.len(), 1);

    // With a choice of categories, a flag outside of it is left out.
    let enabled = Some(vec![SafetyCategory::Hate]);
    assert!(moderated(unknown, enabled).await.is_safe);
    assert!(moderated(moderation(&[]), None).await.is_safe);
}

#[tokio::test]
async fn moderation_without_a_result_clears_nothing() {
    let body = json!({ "id": "modr-1", "model": "m", "results": [] });
    assert_not_cleared(&moderated(body.clone(), None).await);

    let server = provider(move |_| ResponseTemplate::new(200).set_body_json(&body)).await;
    let executor = Arc::new(MistralModerationExecutor::new(server.uri(), None));
    let mistral = MistralModerationModel::new("m".into(), executor, "guard".into(), None);
    assert_not_cleared(&check(Arc::new(mistral)).await);
}
