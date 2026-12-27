//! Optional defaults and limits for provider-executed retrieval.
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpstreamToolsPolicy {
    /// Explicit qualified provider/model for ranked searches that omit model.
    #[serde(default)]
    pub default_search_model: Option<String>,
    /// A verified per-upstream-request step cap. None deliberately delegates
    /// limits to the provider; it is never represented as a local guarantee.
    pub max_tool_calls: Option<u32>,
}
impl UpstreamToolsPolicy {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.default_search_model.as_ref().is_some_and(|model| {
            model.len() > 512
                || !model.contains('/')
                || model.starts_with('/')
                || model.ends_with('/')
                || model.trim() != model
                || model.chars().any(char::is_control)
        }) {
            return Err(
                "Default search model must be a qualified provider/model up to 512 bytes".into(),
            );
        }
        if self
            .max_tool_calls
            .is_some_and(|count| !(1..=30).contains(&count))
        {
            return Err("Upstream tool step cap must be between 1 and 30".into());
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_delegate_tool_limits_and_accept_legacy_grants() {
        let policy: UpstreamToolsPolicy = serde_json::from_str("{}").unwrap();
        assert!(policy.is_default());
        assert_eq!(policy.max_tool_calls, None);
        let legacy: UpstreamToolsPolicy = serde_json::from_str(
            r#"{"allowed_tools":["web_search"],"max_tool_calls":8,"default_search_model":"gw/search"}"#,
        ).unwrap();
        assert_eq!(legacy.max_tool_calls, Some(8));
        assert_eq!(legacy.default_search_model.as_deref(), Some("gw/search"));
        for (model, valid) in [
            ("Clone of gw/search", true),
            ("search", false),
            (" gw/search", false),
            ("gw/sea\nrch", false),
        ] {
            let policy = UpstreamToolsPolicy {
                default_search_model: Some(model.into()),
                ..Default::default()
            };
            assert_eq!(policy.validate().is_ok(), valid, "{model:?}");
        }
        for count in [0, 31, u32::MAX] {
            assert!(UpstreamToolsPolicy {
                max_tool_calls: Some(count),
                ..Default::default()
            }
            .validate()
            .is_err());
        }
        assert!(UpstreamToolsPolicy {
            max_tool_calls: None,
            ..Default::default()
        }
        .validate()
        .is_ok());
    }
}
