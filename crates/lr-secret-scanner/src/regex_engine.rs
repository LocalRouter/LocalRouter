//! Regex-based secret detection engine with keyword pre-filtering

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock},
};

use aho_corasick::AhoCorasick;
use tracing::warn;

use crate::entropy::shannon_entropy;
use crate::filters::is_placeholder;
use crate::patterns::builtin::{builtin_patterns, PatternDef};
use crate::types::{ExtractedText, SecretFinding, SecretRule};

/// Findings of many texts, deduplicated by value as one scan over all of them
/// deduplicates: the first location of a value is kept, reported under the
/// most specific rule that matched it anywhere.
#[derive(Debug, Default)]
pub struct FindingAccumulator {
    findings: Vec<SecretFinding>,
    /// Priority (rule index) of the rule behind each finding.
    ranks: Vec<usize>,
    by_value: HashMap<String, usize>,
}

impl FindingAccumulator {
    /// Add ranked findings, in text order. Returns the positions of findings
    /// whose value was not seen before.
    pub fn add(&mut self, ranked: impl IntoIterator<Item = (usize, SecretFinding)>) -> Vec<usize> {
        let mut added = Vec::new();
        for (rank, finding) in ranked {
            match self.by_value.get(&finding.raw_text) {
                Some(&i) => {
                    // Same value seen before: keep the first location,
                    // but report it under the more specific rule.
                    if rank < self.ranks[i] {
                        let message_index = self.findings[i].message_index;
                        self.findings[i] = SecretFinding {
                            message_index,
                            ..finding
                        };
                        self.ranks[i] = rank;
                    }
                }
                None => {
                    self.by_value
                        .insert(finding.raw_text.clone(), self.findings.len());
                    added.push(self.findings.len());
                    self.findings.push(finding);
                    self.ranks.push(rank);
                }
            }
        }
        added
    }

    pub fn findings(&self) -> &[SecretFinding] {
        &self.findings
    }

    pub fn into_findings(self) -> Vec<SecretFinding> {
        self.findings
    }
}

/// Metadata about a compiled rule (for UI display)
#[derive(Debug, Clone, serde::Serialize)]
pub struct RuleMetadata {
    pub id: String,
    pub description: String,
    pub regex: String,
    pub category: String,
    pub entropy_threshold: Option<f32>,
    pub keywords: Vec<String>,
    pub source: String,
    pub source_version: Option<String>,
}

/// Compiled regex engine with keyword pre-filtering
pub struct RegexEngine {
    /// All compiled rules
    rules: Arc<Vec<SecretRule>>,
    /// Aho-Corasick automaton for keyword pre-filtering
    /// Maps keyword index -> list of rule indices that use that keyword
    keyword_automaton: Option<Arc<AhoCorasick>>,
    keyword_to_rules: Arc<Vec<Vec<usize>>>,
    /// Global entropy threshold
    entropy_threshold: f32,
    /// Compiled allowlist patterns
    allowlist: Vec<regex::Regex>,
}

struct CompiledRules {
    rules: Arc<Vec<SecretRule>>,
    automaton: Option<Arc<AhoCorasick>>,
    keyword_to_rules: Arc<Vec<Vec<usize>>>,
}
static COMPILED: OnceLock<Result<CompiledRules, String>> = OnceLock::new();

impl RegexEngine {
    /// Build a scanner using shared compiled local and upstream patterns.
    pub fn new(entropy_threshold: f32, allowlist: &[String]) -> Result<Self, String> {
        let catalog = COMPILED
            .get_or_init(|| {
                let mut specific = Vec::new();
                let mut generic = Vec::new();
                for pattern in builtin_patterns() {
                    let rule = Self::compile_pattern_def(&pattern)?;
                    if rule.id.starts_with("generic-")
                        || rule.id.ends_with("-uri")
                        || rule.id == "uri-credentials"
                    {
                        generic.push(rule);
                    } else {
                        specific.push(rule);
                    }
                }
                specific.extend(crate::patterns::gitleaks::rules()?);
                specific.extend(generic);
                let mut all_keywords: Vec<String> = Vec::new();
                let mut keyword_to_rules: Vec<Vec<usize>> = Vec::new();
                for (index, rule) in specific.iter().enumerate() {
                    for kw in &rule.keywords {
                        let kw = kw.to_ascii_lowercase();
                        if let Some(at) = all_keywords.iter().position(|k| k == &kw) {
                            keyword_to_rules[at].push(index);
                        } else {
                            all_keywords.push(kw);
                            keyword_to_rules.push(vec![index]);
                        }
                    }
                }
                let automaton = if all_keywords.is_empty() {
                    None
                } else {
                    match AhoCorasick::builder()
                        .ascii_case_insensitive(true)
                        .build(&all_keywords)
                    {
                        Ok(ac) => Some(Arc::new(ac)),
                        Err(error) => {
                            warn!("Keyword acceleration unavailable: {error}");
                            None
                        }
                    }
                };
                Ok(CompiledRules {
                    rules: Arc::new(specific),
                    automaton,
                    keyword_to_rules: Arc::new(keyword_to_rules),
                })
            })
            .as_ref()
            .map_err(Clone::clone)?;

        // Compile allowlist patterns
        let mut compiled_allowlist = Vec::new();
        for pattern in allowlist {
            match regex::Regex::new(pattern) {
                Ok(r) => compiled_allowlist.push(r),
                Err(_) => {
                    warn!("An invalid Secret Scan allowlist pattern was ignored");
                }
            }
        }

        Ok(Self {
            rules: catalog.rules.clone(),
            keyword_automaton: catalog.automaton.clone(),
            keyword_to_rules: catalog.keyword_to_rules.clone(),
            entropy_threshold,
            allowlist: compiled_allowlist,
        })
    }

    fn compile_pattern_def(pattern: &PatternDef) -> Result<SecretRule, String> {
        let compiled = regex::Regex::new(pattern.regex)
            .map_err(|e| format!("Regex compile error for '{}': {}", pattern.id, e))?;

        Ok(SecretRule {
            id: pattern.id.to_string(),
            description: pattern.description.to_string(),
            compiled_regex: compiled,
            secret_group: pattern.secret_group,
            entropy_group: pattern.entropy_group,
            entropy_threshold: pattern.entropy,
            keywords: pattern.keywords.iter().map(|s| s.to_string()).collect(),
            category: pattern.category.clone(),
            placeholder: pattern.placeholder,
            validate: pattern.validate,
            upstream: None,
        })
    }

    /// Number of compiled rules
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Get metadata about all compiled rules (for display in UI)
    pub fn rule_metadata(&self) -> Vec<RuleMetadata> {
        self.rules
            .iter()
            .map(|r| RuleMetadata {
                id: r.id.clone(),
                description: r.description.clone(),
                regex: r.compiled_regex.as_str().to_string(),
                category: r.category.to_string(),
                entropy_threshold: r.entropy_threshold,
                keywords: r.keywords.clone(),
                source: if r.upstream.is_some() {
                    "Gitleaks"
                } else {
                    "LocalRouter"
                }
                .into(),
                source_version: r.upstream.as_ref().map(|u| u.version.clone()),
            })
            .collect()
    }

    /// Scan extracted texts for secrets.
    /// If `force_entropy_threshold` is Some, it overrides both the global and per-rule thresholds.
    ///
    /// Each secret value is reported once, however many times it occurs:
    /// agents resend the whole conversation on every turn, so one value
    /// routinely appears in several places of a request (a tool call, its
    /// output, a transcript). Within one text, the first rule in priority
    /// order to match a span claims it, so a vendor token inside a generic
    /// `token = "..."` assignment is reported once, under the vendor rule.
    pub fn scan(
        &self,
        texts: &[ExtractedText],
        force_entropy_threshold: Option<f32>,
    ) -> Vec<SecretFinding> {
        self.scan_refs(texts.iter(), force_entropy_threshold)
    }
    pub(crate) fn scan_refs<'a>(
        &self,
        texts: impl IntoIterator<Item = &'a ExtractedText>,
        force_entropy_threshold: Option<f32>,
    ) -> Vec<SecretFinding> {
        let mut findings = FindingAccumulator::default();
        for text in texts {
            findings.add(self.scan_text(text, force_entropy_threshold));
        }
        findings.into_findings()
    }

    /// [`scan_refs`](Self::scan_refs) for texts scanned in separate calls:
    /// each finding paired with its rule's priority, for a
    /// [`FindingAccumulator`].
    pub(crate) fn scan_ranked<'a>(
        &self,
        texts: impl IntoIterator<Item = &'a ExtractedText>,
    ) -> Vec<(usize, SecretFinding)> {
        texts
            .into_iter()
            .flat_map(|text| self.scan_text(text, None))
            .collect()
    }

    /// Findings in one text, in text order, each paired with its rule's
    /// priority.
    fn scan_text(
        &self,
        text: &ExtractedText,
        force_entropy_threshold: Option<f32>,
    ) -> Vec<(usize, SecretFinding)> {
        // Determine which rules are candidates via keyword pre-filter. The
        // automaton is ASCII case-insensitive, so no lowercased copy is needed.
        let mut candidate_rules: Vec<usize> = if let Some(ref ac) = self.keyword_automaton {
            let mut candidates = HashSet::new();
            // Prefixes overlap (e.g. sk-, sk-proj-, sk-ant-api03-).
            // Non-overlapping matching would suppress the more specific rule.
            for mat in ac.find_overlapping_iter(&text.text) {
                if let Some(rule_indices) = self.keyword_to_rules.get(mat.pattern().as_usize()) {
                    candidates.extend(rule_indices.iter().copied());
                }
            }
            // Also include rules with no keywords (they always run)
            for (idx, rule) in self.rules.iter().enumerate() {
                if rule.keywords.is_empty() {
                    candidates.insert(idx);
                }
            }
            candidates.into_iter().collect()
        } else {
            // No keyword automaton: all rules are candidates
            (0..self.rules.len()).collect()
        };
        // Rule order is priority order: specific rules claim spans first.
        candidate_rules.sort_unstable();

        let mut claimed: Vec<(usize, usize)> = Vec::new();
        let mut accepted: Vec<(usize, usize, SecretFinding)> = Vec::new();

        for rule_idx in candidate_rules {
            let rule = &self.rules[rule_idx];
            // Resume after the captured value, not the full match: a rule's
            // trailing delimiter can also begin the next assignment.
            let mut offset = 0;
            while let Some(captures) = rule.compiled_regex.captures_at(&text.text, offset) {
                let selected = if rule.upstream.as_ref().is_some_and(|u| u.first_capture) {
                    captures
                        .iter()
                        .skip(1)
                        .flatten()
                        .find(|m| !m.as_str().is_empty())
                        .or_else(|| captures.get(0))
                } else {
                    captures.get(rule.secret_group)
                };
                let Some(secret) = selected else {
                    break;
                };
                if secret.as_str().is_empty() {
                    break;
                }
                offset = secret.end();
                let (start, end) = (secret.start(), secret.end());
                if claimed.iter().any(|&(s, e)| start < e && s < end) {
                    continue;
                }
                // Claimed even when the checks below reject it: the specific
                // rule's verdict (e.g. "documentation placeholder") stands, and
                // a looser generic rule must not report the same span.
                claimed.push((start, end));

                if let Some(finding) = self.evaluate(
                    rule,
                    &captures,
                    secret.as_str(),
                    text,
                    force_entropy_threshold,
                ) {
                    accepted.push((start, rule_idx, finding));
                }
            }
        }

        accepted.sort_by_key(|(start, ..)| *start);
        accepted
            .into_iter()
            .map(|(_, rank, finding)| (rank, finding))
            .collect()
    }

    /// Apply a rule's entropy gate, placeholder filter, validator and the
    /// allowlist to one match.
    fn evaluate(
        &self,
        rule: &SecretRule,
        captures: &regex::Captures<'_>,
        secret: &str,
        text: &ExtractedText,
        force_entropy_threshold: Option<f32>,
    ) -> Option<SecretFinding> {
        // Entropy of the secret part only — never of surrounding text.
        let entropy_source = rule
            .entropy_group
            .and_then(|g| captures.get(g))
            .map_or(secret, |m| m.as_str());
        let entropy = shannon_entropy(entropy_source);
        let threshold = force_entropy_threshold
            .unwrap_or_else(|| rule.entropy_threshold.unwrap_or(self.entropy_threshold));
        if entropy < threshold {
            return None;
        }

        // Public identifiers remain public even in api_key/token assignments.
        // Authentication secrets are detected separately from their IDs.
        if crate::filters::is_public_credential_identifier(secret)
            || is_placeholder(secret, rule.placeholder)
        {
            return None;
        }
        if rule.validate.is_some_and(|validate| !validate(captures)) {
            return None;
        }

        if rule
            .upstream
            .as_ref()
            .is_some_and(|upstream| upstream.is_allowed(secret, captures, &text.text))
            || self.is_allowlisted(secret)
        {
            return None;
        }

        Some(SecretFinding {
            rule_id: rule.id.clone(),
            rule_description: rule.description.clone(),
            category: rule.category.to_string(),
            regex_pattern: rule.compiled_regex.as_str().to_string(),
            keywords: rule.keywords.clone(),
            rule_entropy_threshold: rule.entropy_threshold,
            message_index: text.message_index,
            matched_text: truncate_matched_text(secret, 40),
            raw_text: secret.to_string(),
            entropy,
        })
    }

    /// Check if a matched text is excluded by the allowlist
    fn is_allowlisted(&self, text: &str) -> bool {
        self.allowlist.iter().any(|r| r.is_match(text))
    }
}

/// Values of up to this many characters are shown as nothing but stars.
pub(crate) const FULLY_MASKED_CHARS: usize = 16;

/// Truncate matched text for safe display, masking the middle
pub(crate) fn truncate_matched_text(text: &str, max_len: usize) -> String {
    let count = text.chars().count();
    // Slice at character boundaries: generic password rules can match Unicode.
    if count <= FULLY_MASKED_CHARS {
        return "*".repeat(count);
    }
    let prefix: String = text.chars().take(6).collect();
    let suffix: String = text.chars().skip(count - 4).collect();
    if count <= max_len {
        format!("{}{}{}", prefix, "*".repeat((count - 10).min(20)), suffix)
    } else {
        format!("{}...({} chars)...{}", prefix, count, suffix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Random material for realistic fixtures. Counting sequences like
    /// `abcdef...` or `A1b2C3...` are treated as documentation placeholders.
    const RANDOM_120: &str = "6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQrewR7prNzl2bcS0875ZaICBk4aPNQCFdhUe2mIc9CJ4WnEbD86JlLrT00pyi78T0igtccyGw2pANSDDUa";

    fn make_text(text: &str) -> Vec<ExtractedText> {
        vec![ExtractedText {
            label: "test".to_string(),
            text: text.to_string(),
            message_index: 0,
        }]
    }

    #[test]
    fn test_empty_engine() {
        let engine = RegexEngine::new(3.5, &[]).unwrap();
        assert!(engine.rule_count() > 0); // builtin rules
    }

    #[test]
    fn test_aws_key_detection() {
        let engine = RegexEngine::new(3.0, &[]).unwrap();
        let texts = make_text("aws_secret_access_key = 6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr");
        let findings = engine.scan(&texts, None);
        assert!(
            findings
                .iter()
                .any(|f| f.rule_id == "aws-secret-access-key"),
            "Should detect AWS key. Findings: {:?}",
            findings
        );
    }

    #[test]
    fn test_github_pat_detection() {
        let engine = RegexEngine::new(3.0, &[]).unwrap();
        let texts = make_text("token: ghp_q8Zr2LmX7vKp4NwT9sYb3HdJ6fGc1eRa0uVi");
        let findings = engine.scan(&texts, None);
        assert!(
            findings.iter().any(|f| f.rule_id == "github-pat"),
            "Should detect GitHub PAT. Findings: {:?}",
            findings
        );
    }

    #[test]
    fn test_allowlist_excludes() {
        let allowlist = vec!["6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr".to_string()];
        let engine = RegexEngine::new(3.0, &allowlist).unwrap();
        let texts = make_text("aws_secret_access_key = 6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr");
        let findings = engine.scan(&texts, None);
        assert!(
            !findings
                .iter()
                .any(|f| f.rule_id == "aws-secret-access-key"),
            "Allowlisted key should not be detected"
        );
    }

    /// Findings carry the plaintext for the popup's reveal button, but it must
    /// never serialize — findings are persisted into monitor events.
    #[test]
    fn test_raw_text_captured_but_not_serialized() {
        let engine = RegexEngine::new(3.0, &[]).unwrap();
        let texts = make_text("aws_secret_access_key = 6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr");
        let findings = engine.scan(&texts, None);
        let finding = findings
            .iter()
            .find(|f| f.rule_id == "aws-secret-access-key")
            .expect("AWS key detected");

        assert_eq!(finding.raw_text, "6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr");
        assert_ne!(finding.matched_text, finding.raw_text, "preview is masked");

        let json = serde_json::to_string(finding).unwrap();
        assert!(
            !json.contains("6nmCEa00cbNmH0B4zKPSYOPP5z1oYFR26doJldQr"),
            "serialized finding leaked the plaintext secret: {json}"
        );
    }

    #[test]
    fn overlapping_ai_key_prefixes_do_not_suppress_detection() {
        let engine = RegexEngine::new(3.0, &[]).unwrap();
        for (prefix, rule) in [
            ("sk-proj-", "openai-api-key-v2"),
            ("sk-ant-", "anthropic-api-key-v2"),
            ("sk-ant-api03-", "anthropic-api-key"),
        ] {
            let text = format!("{prefix}{RANDOM_120}");
            let findings = engine.scan(&make_text(&text), None);
            assert!(
                findings.iter().any(|finding| finding.rule_id == rule),
                "missed {rule}"
            );
        }
    }

    #[test]
    fn unicode_secret_previews_are_masked_at_character_boundaries() {
        assert_eq!(truncate_matched_text("🔑密码测试", 40), "*****");
        assert_eq!(truncate_matched_text("🔑abcdefghi🔑j", 40), "************");
        let text = "🔑".repeat(50);
        assert_eq!(
            truncate_matched_text(&text, 40),
            format!("{}...(50 chars)...{}", "🔑".repeat(6), "🔑".repeat(4))
        );
    }

    #[test]
    fn test_truncate_matched_text() {
        assert_eq!(truncate_matched_text("short", 40), "*****");
        let long = "AKIAIOSFODNN7EXAMPLEKEY";
        let truncated = truncate_matched_text(long, 40);
        assert!(truncated.contains("AKIAIO"));
        assert!(truncated.contains("EKEY"));
    }
}
