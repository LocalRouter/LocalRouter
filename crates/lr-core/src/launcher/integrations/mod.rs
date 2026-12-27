//! App integration implementations
//!
//! Each integration knows how to detect, configure, and launch a specific app
//! to connect to LocalRouter.

pub mod aider;
pub mod claude_code;
pub mod codex;
mod config_parse;
pub mod continue_dev;
mod cursor;
pub mod dotenv;
mod droid;
pub mod goose;
mod json_edits;
pub mod jsonc;
pub mod openclaw;
pub mod opencode;
pub mod pi;
pub mod vscode;
pub mod zed;

use super::AppIntegration;
use std::path::PathBuf;

/// Locate a binary by name the way the user's terminal would.
///
/// Thin alias over [`lr_utils::binary::find_binary`], kept so the many
/// integration modules can keep calling `find_binary(..)` unqualified.
pub(crate) fn find_binary(name: &str) -> Option<PathBuf> {
    lr_utils::binary::find_binary(name)
}

/// `value` as one word of a shell command.
fn shell_word(value: &str) -> std::borrow::Cow<'_, str> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_./:@%+,=-".contains(c);
    if !value.is_empty() && value.chars().all(is_plain) {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', r"'\''")).into()
    }
}

/// Whether the one OpenAI key an app has was issued by LocalRouter. Any other
/// is the user's own, and is not removed with a client.
pub(super) fn is_client_key(key: &str) -> bool {
    key.starts_with("lr-")
}

/// All known template IDs that have backend integrations
#[cfg(test)]
pub const KNOWN_TEMPLATE_IDS: &[&str] = &[
    "claude-code",
    "codex",
    "opencode",
    "droid",
    "aider",
    "cursor",
    "openclaw",
    "goose",
    "pi",
];

/// Get an integration by template ID
pub fn get_integration(template_id: &str) -> Option<Box<dyn AppIntegration>> {
    match template_id {
        "claude-code" => Some(Box::new(claude_code::ClaudeCodeIntegration)),
        "codex" => Some(Box::new(codex::CodexIntegration)),
        "opencode" => Some(Box::new(opencode::OpenCodeIntegration)),
        "droid" => Some(Box::new(droid::DroidIntegration)),
        "aider" => Some(Box::new(aider::AiderIntegration)),
        "cursor" => Some(Box::new(cursor::CursorIntegration)),
        "openclaw" => Some(Box::new(openclaw::OpenClawIntegration)),
        "goose" => Some(Box::new(goose::GooseIntegration)),
        "pi" => Some(Box::new(pi::PiIntegration)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_known_templates_resolve() {
        for id in KNOWN_TEMPLATE_IDS {
            let integration = get_integration(id);
            assert!(
                integration.is_some(),
                "template '{}' should resolve to an integration",
                id
            );
        }
    }

    #[test]
    fn shell_words_are_quoted_when_needed() {
        let url = "http://cid:lr-secret@127.0.0.1:3626";
        assert_eq!(shell_word(url), url);
        assert_eq!(shell_word("/home/a b/ca.pem"), "'/home/a b/ca.pem'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(shell_word(""), "''");
    }

    #[test]
    fn test_unknown_template_returns_none() {
        assert!(get_integration("nonexistent").is_none());
        assert!(get_integration("").is_none());
        assert!(get_integration("custom").is_none());
    }

    #[test]
    fn test_integration_names() {
        let expected: Vec<(&str, &str)> = vec![
            ("claude-code", "Claude Code"),
            ("codex", "Codex"),
            ("opencode", "OpenCode"),
            ("droid", "Droid"),
            ("aider", "Aider"),
            ("cursor", "Cursor"),
            ("openclaw", "OpenClaw"),
            ("goose", "Goose"),
            ("pi", "Pi"),
        ];

        for (id, name) in expected {
            let integration = get_integration(id).unwrap();
            assert_eq!(integration.name(), name, "name mismatch for '{}'", id);
        }
    }

    #[test]
    fn test_capability_flags() {
        // Apps that support both try_it_out and permanent_config
        for id in &["claude-code", "codex", "aider", "goose"] {
            let integration = get_integration(id).unwrap();
            assert!(
                integration.supports_try_it_out(),
                "'{}' should support try_it_out",
                id
            );
            assert!(
                integration.supports_permanent_config(),
                "'{}' should support permanent_config",
                id
            );
        }

        // Apps that are permanent-config only
        for id in &["opencode", "droid", "openclaw", "cursor", "pi"] {
            let integration = get_integration(id).unwrap();
            assert!(
                !integration.supports_try_it_out(),
                "'{}' should NOT support try_it_out",
                id
            );
            assert!(
                integration.supports_permanent_config(),
                "'{}' should support permanent_config",
                id
            );
        }
    }

    #[test]
    fn test_try_it_out_returns_terminal_command() {
        for id in &["claude-code", "codex", "aider"] {
            let integration = get_integration(id).unwrap();
            let result = integration
                .try_it_out("http://localhost:3625", "test-secret", "test-client")
                .unwrap();
            assert!(result.success, "try_it_out should succeed for '{}'", id);
            assert!(
                result.terminal_command.is_some(),
                "'{}' try_it_out should return a terminal command",
                id
            );
            assert!(
                result.modified_files.is_empty(),
                "'{}' try_it_out should not modify files",
                id
            );
        }
    }

    #[test]
    fn test_try_it_out_not_supported_returns_error() {
        for id in &["opencode", "droid", "openclaw", "cursor", "pi"] {
            let integration = get_integration(id).unwrap();
            let result =
                integration.try_it_out("http://localhost:3625", "test-secret", "test-client");
            assert!(
                result.is_err(),
                "'{}' try_it_out should return an error",
                id
            );
        }
    }

    #[test]
    #[ignore = "writes test credentials into the real home directory's client configs"]
    fn test_config_file_integrations_configure_permanent() {
        // Pi is tested through its injectable-path writer in pi.rs. Calling
        // configure_permanent here would write test credentials to the
        // developer's real ~/.pi/agent directory.
        for id in &[
            "claude-code",
            "codex",
            "opencode",
            "droid",
            "openclaw",
            "cursor",
        ] {
            let integration = get_integration(id).unwrap();
            let result = integration.configure_permanent(
                "http://localhost:3625",
                "test-secret",
                "test-client",
            );
            assert!(
                result.is_ok(),
                "{} configure_permanent should not panic",
                id
            );
            if let Ok(ref launch_result) = result {
                assert!(
                    launch_result.success,
                    "{} configure_permanent should succeed",
                    id
                );
            }
        }
    }

    #[test]
    #[ignore = "writes test credentials into the real home directory's client configs"]
    fn test_cursor_config_path_is_platform_specific() {
        let integration = get_integration("cursor").unwrap();
        let result =
            integration.configure_permanent("http://localhost:3625", "test-secret", "test-client");
        assert!(
            result.is_ok(),
            "cursor configure_permanent should not panic"
        );

        if let Ok(ref launch_result) = result {
            assert!(launch_result.success);
            if !launch_result.modified_files.is_empty() {
                assert!(
                    launch_result.modified_files[0].contains("Cursor"),
                    "cursor config path should contain 'Cursor'"
                );
            }
        }
    }
}
