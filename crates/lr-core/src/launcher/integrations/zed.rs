//! Zed proxy configuration.
//!
//! Zed is proxy-relevant because two of its three LLM paths hit hosts the
//! inspection proxy already intercepts: BYO-key Anthropic/OpenAI
//! (`api.anthropic.com`, `api.openai.com`) and — the interesting one — its
//! ChatGPT Plus/Pro provider, which posts to a hardcoded
//! `chatgpt.com/backend-api/codex` and therefore cannot be repointed at the
//! gateway. Zed-hosted subscription traffic goes to `cloud.zed.dev` and stays
//! invisible either way.
//!
//! There is no LLM-provider integration here (Zed is configured through its UI);
//! this module only owns the `proxy` setting.

use crate::launcher::proxy_values::{self, Kind, Ours, Replaced};
use std::path::PathBuf;

/// Zed's settings file: `%APPDATA%\Zed` on Windows, `~/.config/zed` on macOS
/// and the XDG path elsewhere.
pub fn settings_path() -> PathBuf {
    let home_config = || dirs::home_dir().unwrap_or_default().join(".config");
    let dir = if cfg!(windows) {
        dirs::config_dir().unwrap_or_default().join("Zed")
    } else if cfg!(target_os = "macos") {
        home_config().join("zed")
    } else {
        dirs::config_dir().unwrap_or_else(home_config).join("zed")
    };
    dir.join("settings.json")
}

/// The settings fragment configuring the proxy.
pub fn proxy_settings_json(proxy_url: &str) -> serde_json::Value {
    serde_json::json!({ "proxy": proxy_url })
}

/// Merge the `proxy` key into an existing settings document.
///
/// Zed's TLS stack is rustls with the **platform verifier**, so there is no CA
/// env var to set — our root CA has to be trusted in the OS store for
/// interception to validate. Callers report this via `requires_system_ca`.
pub fn merge_proxy_settings(
    mut existing: serde_json::Value,
    proxy_url: &str,
    ours: &Ours,
    replaced: &mut Replaced,
) -> serde_json::Value {
    if !existing.is_object() {
        existing = serde_json::json!({});
    }
    if let Some(obj) = existing.as_object_mut() {
        let values = [("proxy", Kind::Proxy, proxy_url.into())];
        proxy_values::put(obj, "", &values, ours, replaced);
    }
    existing
}

/// Remove the `proxy` key if it is ours (undo).
pub fn remove_proxy_settings(
    mut existing: serde_json::Value,
    ours: &Ours,
    replaced: &Replaced,
) -> serde_json::Value {
    if let Some(obj) = existing.as_object_mut() {
        proxy_values::take(obj, "", &[("proxy", Kind::Proxy)], ours, replaced);
    }
    existing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merge(existing: serde_json::Value, url: &str) -> serde_json::Value {
        merge_proxy_settings(existing, url, &Ours::default(), &mut Replaced::new())
    }

    #[test]
    fn the_settings_file_is_where_zed_reads_it() {
        let expected = if cfg!(windows) {
            "Zed/settings.json"
        } else {
            "zed/settings.json"
        };
        assert!(settings_path().ends_with(expected));
        #[cfg(target_os = "macos")]
        assert!(settings_path().ends_with(".config/zed/settings.json"));
    }

    #[test]
    fn sets_proxy_key() {
        let merged = merge(serde_json::json!({}), "http://p");
        assert_eq!(merged["proxy"], "http://p");
    }

    #[test]
    fn preserves_unrelated_settings() {
        let existing = serde_json::json!({
            "theme": "One Dark",
            "buffer_font_size": 15,
            "languages": { "Rust": { "tab_size": 4 } }
        });
        let merged = merge(existing, "http://p");
        assert_eq!(merged["theme"], "One Dark");
        assert_eq!(merged["buffer_font_size"], 15);
        assert_eq!(merged["languages"]["Rust"]["tab_size"], 4);
        assert_eq!(merged["proxy"], "http://p");
    }

    #[test]
    fn replaces_an_existing_proxy_value() {
        let existing = serde_json::json!({ "proxy": "http://old" });
        let merged = merge(existing, "http://new");
        assert_eq!(merged["proxy"], "http://new");
    }

    #[test]
    fn non_object_documents_are_replaced_not_corrupted() {
        let merged = merge(serde_json::json!(null), "http://p");
        assert_eq!(merged["proxy"], "http://p");
    }

    #[test]
    fn remove_clears_only_the_proxy_key() {
        let existing = serde_json::json!({ "theme": "One Dark", "proxy": "http://c:lr-s@h:1" });
        let out = remove_proxy_settings(existing, &Ours::default(), &Replaced::new());
        assert_eq!(out["theme"], "One Dark");
        assert!(out.get("proxy").is_none());
    }
}
