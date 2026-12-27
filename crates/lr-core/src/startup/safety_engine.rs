//! The guardrails safety engine as configured.

use std::sync::Arc;

use lr_config::{AppConfig, ConfigManager, ProviderConfig, ProviderType};
use lr_guardrails::SafetyEngine;
use lr_server::state::AppState;

use crate::host::AppHandle;

/// Use the engine for the current configuration from now on, and tell UIs
/// about models that cannot be used. Reads the keychain, so it may block.
pub(crate) fn rebuild(app: &AppHandle, config_manager: &ConfigManager, state: &AppState) {
    // The configuration is read inside, so the newest one is used last.
    static ONE_AT_A_TIME: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock();

    let config = config_manager.get();
    let engine = build(&config);
    for (model_id, error) in engine.load_errors() {
        let _ = app.emit(
            "safety-model-load-failed",
            serde_json::json!({ "model_id": model_id, "error": error }),
        );
        tracing::warn!("Safety model '{}' failed to load: {}", model_id, error);
    }
    let models = &config.guardrails.safety_models;
    tracing::info!(
        "Safety engine rebuilt: {} models loaded, {} disabled, {} failed",
        engine.model_count(),
        models.iter().filter(|m| !m.enabled).count(),
        engine.load_errors().len(),
    );
    state.replace_safety_engine(Arc::new(engine));
}

/// Where requests to a provider go: as configured, or the default of its type.
/// Empty for a type that has none.
fn address(provider: &ProviderConfig) -> String {
    let configured = |key: &str| {
        let value = provider.provider_config.as_ref()?.get(key)?.as_str()?;
        Some(value.trim())
            .filter(|url| !url.is_empty())
            .map(String::from)
    };
    // `endpoint` only occurs in configurations written by hand.
    configured("base_url")
        .or_else(|| configured("endpoint"))
        .unwrap_or_else(|| {
            match provider.provider_type {
                ProviderType::Ollama => "http://localhost:11434",
                ProviderType::LMStudio => "http://localhost:1234",
                ProviderType::Jan => "http://localhost:1337",
                ProviderType::GPT4All => "http://localhost:4891",
                ProviderType::LocalAI => "http://localhost:8080",
                ProviderType::LlamaCpp => "http://localhost:8080",
                ProviderType::OpenAI => "https://api.openai.com/v1",
                ProviderType::Groq => "https://api.groq.com/openai/v1",
                ProviderType::DeepInfra => "https://api.deepinfra.com/v1/openai",
                ProviderType::TogetherAI => "https://api.together.xyz/v1",
                ProviderType::Mistral => "https://api.mistral.ai/v1",
                ProviderType::Anthropic => "https://api.anthropic.com/v1",
                ProviderType::Cohere => "https://api.cohere.com/v1",
                ProviderType::OpenRouter => "https://openrouter.ai/api/v1",
                ProviderType::Gemini => "https://generativelanguage.googleapis.com/v1beta",
                ProviderType::Perplexity => "https://api.perplexity.ai",
                ProviderType::Cerebras => "https://api.cerebras.ai/v1",
                ProviderType::XAI => "https://api.x.ai/v1",
                _ => "",
            }
            .to_string()
        })
}

/// Build the engine from the enabled safety models; without any an empty one,
/// so commands work.
pub(super) fn build(config: &AppConfig) -> SafetyEngine {
    let guardrails_config = &config.guardrails;
    if guardrails_config.safety_models.is_empty() {
        return SafetyEngine::empty();
    }

    // Build provider lookup from configured providers
    let mut provider_lookup = std::collections::HashMap::new();
    for p in &config.providers {
        if !p.enabled {
            continue;
        }
        let provider_type_str = match p.provider_type {
            ProviderType::Ollama => "ollama",
            ProviderType::LMStudio => "lmstudio",
            ProviderType::OpenAI => "openai",
            ProviderType::Groq => "groq",
            ProviderType::DeepInfra => "deepinfra",
            ProviderType::TogetherAI => "togetherai",
            ProviderType::Mistral => "mistral",
            ProviderType::Anthropic => "anthropic",
            ProviderType::Cohere => "cohere",
            ProviderType::OpenRouter => "openrouter",
            ProviderType::Gemini => "gemini",
            ProviderType::Perplexity => "perplexity",
            ProviderType::Cerebras => "cerebras",
            ProviderType::XAI => "xai",
            ProviderType::Jan => "jan",
            ProviderType::GPT4All => "gpt4all",
            ProviderType::LocalAI => "localai",
            ProviderType::LlamaCpp => "llamacpp",
            _ => "openai_compatible",
        };

        // Try provider_config first, then fall back to keychain for cloud providers
        let api_key = p
            .provider_config
            .as_ref()
            .and_then(|cfg| cfg.get("api_key"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                lr_providers::key_storage::get_provider_key(&p.name)
                    .ok()
                    .flatten()
            });

        provider_lookup.insert(
            p.name.clone(),
            lr_guardrails::ProviderInfo {
                name: p.name.clone(),
                base_url: address(p),
                api_key,
                provider_type: provider_type_str.to_string(),
            },
        );
    }

    // Convert safety model configs
    let model_inputs: Vec<lr_guardrails::SafetyModelConfigInput> = guardrails_config
        .safety_models
        .iter()
        .filter(|m| m.enabled)
        .map(|m| lr_guardrails::SafetyModelConfigInput {
            id: m.id.clone(),
            model_type: m.model_type.clone(),
            provider_id: m.provider_id.clone(),
            model_name: m.model_name.clone(),
            enabled_categories: None,
        })
        .collect();

    SafetyEngine::from_config(
        &model_inputs,
        guardrails_config.default_confidence_threshold,
        &provider_lookup,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The key keeps the test away from the keychain.
    fn config(
        provider: ProviderType,
        provider_config: serde_json::Value,
        models: serde_json::Value,
    ) -> AppConfig {
        let provider_type = serde_json::to_value(provider).unwrap();
        serde_json::from_value(json!({
            "providers": [{
                "name": "guard",
                "provider_type": provider_type,
                "enabled": true,
                "provider_config": provider_config,
            }],
            "guardrails": { "safety_models": models },
        }))
        .unwrap()
    }

    fn model(id: &str, model_type: &str, enabled: bool) -> serde_json::Value {
        json!({
            "id": id,
            "label": id,
            "model_type": model_type,
            "provider_id": "guard",
            "model_name": "m",
            "enabled": enabled,
        })
    }

    #[test]
    fn disabled_models_are_not_loaded() {
        let engine = |on: &[bool]| {
            let models = on
                .iter()
                .enumerate()
                .map(|(i, on)| model(&i.to_string(), "llama_guard", *on))
                .collect();
            build(&config(
                ProviderType::Ollama,
                json!({"api_key": "k"}),
                models,
            ))
        };
        let one = engine(&[true, false]);
        assert_eq!(one.model_count(), 1);
        assert!(one.load_errors().is_empty());
        assert!(!engine(&[false]).has_models());
    }

    #[test]
    fn the_configured_address_is_used() {
        let address = |provider_type, provider_config| {
            address(&config(provider_type, provider_config, json!([])).providers[0])
        };
        let remote = "http://10.0.0.5:11434";
        for (provider_config, expected) in [
            (json!({"base_url": remote}), remote),
            (json!({"base_url": format!(" {remote} ")}), remote),
            (json!({"endpoint": remote}), remote),
            (
                json!({"endpoint": "http://old", "base_url": remote}),
                remote,
            ),
            (json!({"base_url": " "}), "http://localhost:11434"),
            (json!(null), "http://localhost:11434"),
        ] {
            assert_eq!(address(ProviderType::Ollama, provider_config), expected);
        }
        // Its key must not go to whatever listens on a guessed port.
        assert_eq!(address(ProviderType::Custom, json!({})), "");
    }

    #[tokio::test]
    async fn without_an_address_checks_fail_instead_of_passing() {
        for model_type in ["llama_guard", "openai_moderation"] {
            let engine = build(&config(
                ProviderType::Custom,
                json!({"api_key": "k"}),
                json!([model("a", model_type, true)]),
            ));
            assert_eq!(engine.load_errors().len(), 1);
            let request = json!({"messages": [{"role": "user", "content": "hello"}]});
            let result = engine.check_input(&request).await;
            assert_eq!(result.actions_required.len(), 1, "{result:?}");
            assert_eq!(result.errors.len(), 1, "{result:?}");
        }
    }

    #[tokio::test]
    async fn checks_reach_the_configured_provider() {
        for (provider, base, model_type, at) in [
            (ProviderType::Ollama, "", "llama_guard", "/v1/completions"),
            (
                ProviderType::LocalAI,
                "/v1",
                "llama_guard",
                "/v1/completions",
            ),
            (
                ProviderType::LocalAI,
                "/v1/",
                "llama_guard",
                "/v1/completions",
            ),
            (
                ProviderType::Mistral,
                "/proxy/v1",
                "mistral_moderation",
                "/proxy/v1/moderations",
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(at))
                .and(header("authorization", "Bearer k"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{ "text": "safe" }],
                    "id": "1", "model": "m",
                    "results": [{ "categories": {}, "category_scores": {} }],
                })))
                .expect(1)
                .mount(&server)
                .await;
            let engine = build(&config(
                provider,
                json!({"base_url": format!("{}{base}", server.uri()), "api_key": "k"}),
                json!([model("a", model_type, true)]),
            ));
            let request = json!({"messages": [{"role": "user", "content": "hello"}]});
            let result = engine.check_input(&request).await;
            assert!(
                result.actions_required.is_empty(),
                "{model_type} {base}: {result:?}"
            );
        }
    }
}
