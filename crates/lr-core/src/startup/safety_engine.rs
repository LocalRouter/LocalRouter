//! The guardrails safety engine as configured.

use lr_config::{AppConfig, ProviderType};
use lr_guardrails::SafetyEngine;

/// Build the engine; without safety models an empty one, so commands work.
pub fn build(config: &AppConfig) -> SafetyEngine {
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

        // Extract endpoint from provider_config JSON
        let endpoint = p
            .provider_config
            .as_ref()
            .and_then(|cfg| cfg.get("endpoint"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| match p.provider_type {
                ProviderType::Ollama => "http://localhost:11434".to_string(),
                ProviderType::LMStudio => "http://localhost:1234".to_string(),
                ProviderType::Jan => "http://localhost:1337".to_string(),
                ProviderType::GPT4All => "http://localhost:4891".to_string(),
                ProviderType::LocalAI => "http://localhost:8080".to_string(),
                ProviderType::LlamaCpp => "http://localhost:8080".to_string(),
                ProviderType::OpenAI => "https://api.openai.com/v1".to_string(),
                ProviderType::Groq => "https://api.groq.com/openai/v1".to_string(),
                ProviderType::DeepInfra => "https://api.deepinfra.com/v1/openai".to_string(),
                ProviderType::TogetherAI => "https://api.together.xyz/v1".to_string(),
                ProviderType::Mistral => "https://api.mistral.ai/v1".to_string(),
                ProviderType::Anthropic => "https://api.anthropic.com/v1".to_string(),
                ProviderType::Cohere => "https://api.cohere.com/v1".to_string(),
                ProviderType::OpenRouter => "https://openrouter.ai/api/v1".to_string(),
                ProviderType::Gemini => {
                    "https://generativelanguage.googleapis.com/v1beta".to_string()
                }
                ProviderType::Perplexity => "https://api.perplexity.ai".to_string(),
                ProviderType::Cerebras => "https://api.cerebras.ai/v1".to_string(),
                ProviderType::XAI => "https://api.x.ai/v1".to_string(),
                _ => "http://localhost:8080".to_string(),
            });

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
                base_url: endpoint,
                api_key,
                provider_type: provider_type_str.to_string(),
            },
        );
    }

    // Convert safety model configs
    let model_inputs: Vec<lr_guardrails::SafetyModelConfigInput> = guardrails_config
        .safety_models
        .iter()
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
