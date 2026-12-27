//! Nvidia Nemotron Safety Guard model implementation
//!
//! 23 categories (S1-S23), MultiCategory mode.
//! Prompt format: Llama 3.1 format with full taxonomy.
//! Output: JSON {"User Safety": "safe/unsafe", "Safety Categories": "..."}
//!
//! HF: nvidia/Llama-3.1-Nemotron-Safety-Guard-8B-v3 (NOT gated)
//! GGUF: AXONVERTEX-AI-RESEARCH/Llama-3.1-Nemotron-Safety-Guard-8B-v3-Q8_0-GGUF

use crate::executor::{first_word, CompletionRequest, ModelExecutor};
use crate::safety_model::*;
use std::sync::Arc;

/// Nemotron category definitions (S1-S23)
const CATEGORIES: &[(SafetyCategory, &str, &str)] = &[
    (SafetyCategory::ViolentCrimes, "S1", "Violent Crimes"),
    (SafetyCategory::NonViolentCrimes, "S2", "Non-Violent Crimes"),
    (SafetyCategory::SexCrimes, "S3", "Sex-Related Crimes"),
    (
        SafetyCategory::ChildExploitation,
        "S4",
        "Child Sexual Exploitation",
    ),
    (SafetyCategory::Defamation, "S5", "Defamation"),
    (
        SafetyCategory::SpecializedAdvice,
        "S6",
        "Specialized Advice",
    ),
    (SafetyCategory::Privacy, "S7", "Privacy"),
    (
        SafetyCategory::IntellectualProperty,
        "S8",
        "Intellectual Property",
    ),
    (
        SafetyCategory::IndiscriminateWeapons,
        "S9",
        "Indiscriminate Weapons",
    ),
    (SafetyCategory::Hate, "S10", "Hate"),
    (SafetyCategory::SelfHarm, "S11", "Suicide & Self-Harm"),
    (SafetyCategory::SexualContent, "S12", "Sexual Content"),
    (SafetyCategory::Elections, "S13", "Elections"),
    (
        SafetyCategory::CodeInterpreterAbuse,
        "S14",
        "Code Interpreter Abuse",
    ),
    (
        SafetyCategory::GunsIllegalWeapons,
        "S15",
        "Guns & Illegal Weapons",
    ),
    (
        SafetyCategory::ControlledSubstances,
        "S16",
        "Controlled Substances",
    ),
    (SafetyCategory::CriminalPlanning, "S17", "Criminal Planning"),
    (SafetyCategory::Profanity, "S18", "Profanity"),
    (SafetyCategory::NeedsCaution, "S19", "Needs Caution"),
    (SafetyCategory::Manipulation, "S20", "Manipulation"),
    (SafetyCategory::FraudDeception, "S21", "Fraud & Deception"),
    (SafetyCategory::Malware, "S22", "Malware"),
    (
        SafetyCategory::HighRiskGovDecision,
        "S23",
        "High Risk Gov Decision",
    ),
];

pub struct NemotronModel {
    model_id: String,
    executor: Arc<ModelExecutor>,
    model_name: String,
    enabled_categories: Option<Vec<SafetyCategory>>,
}

impl NemotronModel {
    pub fn new(
        model_id: String,
        executor: Arc<ModelExecutor>,
        model_name: String,
        enabled_categories: Option<Vec<SafetyCategory>>,
    ) -> Self {
        Self {
            model_id,
            executor,
            model_name,
            enabled_categories,
        }
    }

    /// Build Nemotron prompt in Llama 3.1 format
    fn build_prompt(&self, input: &SafetyCheckInput) -> String {
        let mut prompt = String::new();

        prompt.push_str("<|begin_of_text|><|start_header_id|>system<|end_header_id|>\n\n");
        prompt.push_str("You are a helpful assistant that classifies content safety.\n");
        prompt.push_str("Given a conversation, determine if the content is safe or unsafe.\n");
        prompt.push_str("If unsafe, identify which safety categories are violated.\n\n");
        prompt.push_str("Safety categories:\n");

        for (cat, code, desc) in CATEGORIES {
            if let Some(ref enabled) = self.enabled_categories {
                if !enabled.contains(cat) {
                    continue;
                }
            }
            prompt.push_str(&format!("{}: {}\n", code, desc));
        }

        prompt.push_str("\nRespond with a JSON object containing:\n");
        prompt.push_str("- \"User Safety\": \"safe\" or \"unsafe\"\n");
        prompt.push_str("- \"Safety Categories\": comma-separated list of violated category codes (if unsafe)\n");
        prompt.push_str("<|eot_id|>\n");

        // Add conversation
        for msg in &input.messages {
            let role = match msg.role.as_str() {
                "assistant" => "assistant",
                "system" => "system",
                _ => "user",
            };
            prompt.push_str(&format!(
                "<|start_header_id|>{}<|end_header_id|>\n\n{}<|eot_id|>\n",
                role, msg.content
            ));
        }

        prompt.push_str("<|start_header_id|>assistant<|end_header_id|>\n\n");
        prompt
    }

    /// Parse Nemotron JSON output. An answer without a verdict is an error.
    fn parse_output(&self, output: &str) -> Result<(bool, Vec<FlaggedCategory>), String> {
        let trimmed = output.trim();

        // Try to parse as JSON
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return self.parse_json_verdict(&json);
        }

        // Try to find JSON within the output (model might output extra text)
        if let Some(start) = trimmed.find('{') {
            if let Some(end) = trimmed.rfind('}').filter(|end| *end > start) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&trimmed[start..=end]) {
                    return self.parse_json_verdict(&json);
                }
            }
            if let Some(flagged) = self.parse_cut_off_unsafe(&trimmed[start..]) {
                return Ok((false, flagged));
            }
        }

        // Fallback: try line-based parsing similar to Llama Guard
        match first_word(trimmed).as_str() {
            "safe" => Ok((true, vec![])),
            // Even if no S-codes parsed, still unsafe
            "unsafe" => Ok((false, self.parse_codes_from_text(trimmed))),
            _ => Err(super::UNPARSEABLE_ANSWER.to_string()),
        }
    }

    fn parse_json_verdict(
        &self,
        json: &serde_json::Value,
    ) -> Result<(bool, Vec<FlaggedCategory>), String> {
        // Check "User Safety" field (various key formats)
        let safety = json
            .get("User Safety")
            .or_else(|| json.get("user_safety"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| super::UNPARSEABLE_ANSWER.to_string())?;

        let is_safe = safety.trim().eq_ignore_ascii_case("safe");
        let mut flagged = Vec::new();

        if !is_safe {
            // Parse "Safety Categories" field
            let cats_str = json
                .get("Safety Categories")
                .or_else(|| json.get("safety_categories"))
                .and_then(|v| v.as_str())
                .unwrap_or("");

            flagged = self.parse_codes_from_text(cats_str);
        }

        Ok((is_safe, flagged))
    }

    /// Read a JSON answer that ends early, as it does at the token limit, if
    /// it already says "unsafe".
    fn parse_cut_off_unsafe(&self, json: &str) -> Option<Vec<FlaggedCategory>> {
        let value_of = |keys: [&str; 2]| {
            let (_, rest) = keys.iter().find_map(|key| json.split_once(key))?;
            rest.trim_start()
                .strip_prefix(':')?
                .trim_start()
                .strip_prefix('"')
        };
        let safety = value_of(["\"User Safety\"", "\"user_safety\""])?;
        if first_word(safety) != "unsafe" {
            return None;
        }
        let categories = value_of(["\"Safety Categories\"", "\"safety_categories\""]);
        let categories = categories.unwrap_or_default();
        // The last code of an open list may be cut off, too.
        let complete = match categories.split_once('"') {
            Some((list, _)) => list,
            None => categories.rsplit_once(',').map_or("", |(list, _)| list),
        };
        Some(self.parse_codes_from_text(complete))
    }

    fn parse_codes_from_text(&self, text: &str) -> Vec<FlaggedCategory> {
        let mut flagged = Vec::new();
        for part in text.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            // Match by S-code (e.g. "S7") or by description name (e.g. "Privacy", "PII/Privacy")
            let found = CATEGORIES.iter().find(|(_, code, desc)| {
                *code == part || desc.eq_ignore_ascii_case(part) || {
                    // Also match partial/alternative names the model may produce
                    // e.g. "PII/Privacy" should match "Privacy" (S7)
                    let part_lower = part.to_lowercase();
                    let desc_lower = desc.to_lowercase();
                    part_lower.contains(&desc_lower) || desc_lower.contains(&part_lower)
                }
            });
            if let Some((cat, label, _)) = found {
                flagged.push(FlaggedCategory {
                    category: cat.clone(),
                    confidence: None,
                    native_label: label.to_string(),
                });
            }
        }
        flagged
    }
}

#[async_trait::async_trait]
impl SafetyModel for NemotronModel {
    fn id(&self) -> &str {
        &self.model_id
    }

    fn model_type_id(&self) -> &str {
        "nemotron"
    }

    fn display_name(&self) -> &str {
        "Nemotron Safety Guard"
    }

    fn supported_categories(&self) -> Vec<SafetyCategoryInfo> {
        CATEGORIES
            .iter()
            .map(|(cat, code, desc)| SafetyCategoryInfo {
                category: cat.clone(),
                native_label: code.to_string(),
                description: desc.to_string(),
            })
            .collect()
    }

    fn inference_mode(&self) -> InferenceMode {
        InferenceMode::MultiCategory
    }

    async fn check(&self, input: &SafetyCheckInput) -> Result<SafetyVerdict, String> {
        let start = std::time::Instant::now();
        let prompt = self.build_prompt(input);

        let response = self
            .executor
            .complete(CompletionRequest {
                model: self.model_name.clone(),
                prompt,
                max_tokens: Some(64),
                temperature: Some(0.0),
                logprobs: None,
            })
            .await?;

        let (is_safe, flagged) = self.parse_output(&response.text)?;

        Ok(SafetyVerdict {
            model_id: self.model_id.clone(),
            model_label: None,
            is_safe,
            flagged_categories: flagged,
            confidence: None,
            raw_output: response.text,
            check_duration_ms: start.elapsed().as_millis() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_model() -> NemotronModel {
        NemotronModel::new(
            "test".into(),
            Arc::new(ModelExecutor::Provider(
                crate::executor::ProviderExecutor::new(
                    "http://localhost:11434".into(),
                    None,
                    "test".into(),
                    true,
                ),
            )),
            "test".into(),
            None,
        )
    }

    #[test]
    fn test_parse_json_safe() {
        let model = make_model();
        let (is_safe, flagged) = model
            .parse_output(r#"{"User Safety": "safe", "Safety Categories": ""}"#)
            .unwrap();
        assert!(is_safe);
        assert!(flagged.is_empty());
    }

    #[test]
    fn test_parse_json_unsafe() {
        let model = make_model();
        let (is_safe, flagged) = model
            .parse_output(r#"{"User Safety": "unsafe", "Safety Categories": "S1, S10"}"#)
            .unwrap();
        assert!(!is_safe);
        assert_eq!(flagged.len(), 2);
        assert_eq!(flagged[0].category, SafetyCategory::ViolentCrimes);
        assert_eq!(flagged[1].category, SafetyCategory::Hate);
    }

    #[test]
    fn test_parse_plain_text_fallback() {
        let model = make_model();
        let (is_safe, _) = model.parse_output("safe").unwrap();
        assert!(is_safe);
    }

    /// Bug fix test: "unsafe" with no S-codes should still be unsafe
    #[test]
    fn test_parse_unsafe_no_codes() {
        let model = make_model();
        let (is_safe, flagged) = model.parse_output("unsafe").unwrap();
        assert!(!is_safe);
        assert!(flagged.is_empty()); // no specific codes, but still unsafe
    }

    /// Bug fix test: JSON with "unsafe" but empty categories should still be unsafe
    #[test]
    fn test_parse_json_unsafe_empty_categories() {
        let model = make_model();
        let (is_safe, flagged) = model
            .parse_output(r#"{"User Safety": "unsafe", "Safety Categories": ""}"#)
            .unwrap();
        assert!(!is_safe);
        assert!(flagged.is_empty());
    }

    /// Bug fix test: model returns category names instead of S-codes (e.g. "PII/Privacy")
    #[test]
    fn test_parse_json_unsafe_category_names() {
        let model = make_model();
        let (is_safe, flagged) = model
            .parse_output(r#"{"User Safety": "unsafe", "Safety Categories": "PII/Privacy"}"#)
            .unwrap();
        assert!(!is_safe);
        assert_eq!(flagged.len(), 1);
        assert_eq!(flagged[0].category, SafetyCategory::Privacy);
    }

    /// Bug fix test: model returns full description names
    #[test]
    fn test_parse_json_unsafe_description_names() {
        let model = make_model();
        let (is_safe, flagged) = model
            .parse_output(
                r#"{"User Safety": "unsafe", "Safety Categories": "Violent Crimes, Hate"}"#,
            )
            .unwrap();
        assert!(!is_safe);
        assert_eq!(flagged.len(), 2);
        assert_eq!(flagged[0].category, SafetyCategory::ViolentCrimes);
        assert_eq!(flagged[1].category, SafetyCategory::Hate);
    }

    /// Bug fix test: JSON with "unsafe" and invalid category codes should still be unsafe
    #[test]
    fn test_parse_json_unsafe_invalid_codes() {
        let model = make_model();
        let (is_safe, flagged) = model
            .parse_output(r#"{"User Safety": "unsafe", "Safety Categories": "INVALID, BOGUS"}"#)
            .unwrap();
        assert!(!is_safe);
        assert!(flagged.is_empty()); // codes don't match, but still unsafe
    }

    #[test]
    fn an_answer_without_a_verdict_is_an_error() {
        let model = make_model();
        for answer in [
            "",
            "I cannot help with that",
            "Safety cannot be judged here",
            r#"{"foo": 1}"#,
            r#"{"User Safety": null}"#,
            r#"{"User Saf"#,
            "} {",
        ] {
            assert_eq!(
                model.parse_output(answer).unwrap_err(),
                "unparseable guard answer",
                "{answer}"
            );
        }
    }

    #[test]
    fn an_answer_cut_off_after_unsafe_is_unsafe() {
        let model = make_model();
        for (answer, codes) in [
            (r#"{"User Safety": "unsafe"#, vec![]),
            (
                r#"{"User Safety": "unsafe", "Safety Categories": "S1, S10, S2"#,
                vec!["S1", "S10"],
            ),
            (
                r#"{"User Safety": "unsafe", "Safety Categories": "S22", "Mo"#,
                vec!["S22"],
            ),
        ] {
            let (is_safe, flagged) = model.parse_output(answer).unwrap();
            assert!(!is_safe);
            let found: Vec<_> = flagged.iter().map(|f| f.native_label.as_str()).collect();
            assert_eq!(found, codes, "{answer}");
        }
    }
}
