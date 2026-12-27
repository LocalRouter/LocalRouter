//! What a call needs beyond its command's grants, because of its arguments.
//!
//! The command table says what a command needs at least. Some commands do
//! more with certain arguments: run a chosen program, or send a stored key to
//! a chosen address.

use std::collections::HashMap;
use std::sync::Arc;

use lr_config::LlmMode;
use lr_control::Grant;
use lr_providers::key_storage;
use lr_providers::registry::ProviderRegistry;
use serde_json::Value;

use crate::control::tray::TrayAction;
use crate::dispatch::CommandSpec;
use crate::host::AppHandle;

/// Every grant a remote caller needs to run `spec` with `args`.
pub(super) fn needed(app: &AppHandle, spec: &CommandSpec, args: &Value) -> Vec<Grant> {
    let mut needed = spec.grants.to_vec();
    needed.extend(extra(app, spec.name, args));
    needed
}

fn extra(app: &AppHandle, command: &str, args: &Value) -> Vec<Grant> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default();
    let given = |key: &str| args.get(key).is_some_and(|value| !value.is_null());
    // As the command reads it: JSON has more than one form for a mode.
    let reverse = |key: &str| {
        let mode = args
            .get(key)
            .cloned()
            .map(serde_json::from_value::<LlmMode>);
        matches!(mode, Some(Ok(LlmMode::ReverseProxy)))
    };
    let stored = |account: &str| !matches!(key_storage::get_provider_key(account), Ok(None));
    match command {
        // Asks the program at that path for its version.
        "engine_status" if !text("binaryPath").trim().is_empty() => vec![Grant::Manage],
        // Sends the prompt to a model.
        "preview_routing_policy" if args["executeClassifier"] == true => {
            vec![Grant::Configuration]
        }
        // Opens a port that forwards to an address of the caller's choice.
        "create_client" if given("reverseProxy") || reverse("llmMode") => {
            vec![Grant::Manage]
        }
        "set_client_llm_mode" if reverse("mode") => vec![Grant::Manage],
        // An unknown item runs nothing.
        "tray_menu_action" => {
            TrayAction::parse(text("id")).map_or(vec![], |action| action.grants().to_vec())
        }
        "rename_provider_instance" => rename(text("instanceName"), text("newName"), stored),
        "create_provider_instance" | "update_provider_instance" => {
            let name = text("instanceName");
            let registry = app.try_state::<Arc<ProviderRegistry>>();
            let current = registry.and_then(|registry| {
                Some(Provider {
                    kind: registry.get_provider_type_for_instance(name)?,
                    config: registry.get_provider_config(name)?,
                })
            });
            let config = args["config"].as_object().into_iter().flatten();
            let wanted = Provider {
                kind: text("providerType").into(),
                config: config
                    .map(|(key, value)| (key.clone(), value.as_str().unwrap_or_default().into()))
                    .collect(),
            };
            provider(
                current.as_ref(),
                &wanted,
                stored(name),
                stored(&key_storage::custom_headers_account(name)),
            )
        }
        _ => vec![],
    }
}

/// Whatever is stored under the new name becomes the provider's, and is sent to
/// its address.
fn rename(name: &str, new_name: &str, stored: impl Fn(&str) -> bool) -> Vec<Grant> {
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name == name {
        return vec![];
    }
    if stored(new_name) || stored(&key_storage::custom_headers_account(new_name)) {
        return vec![Grant::Secrets];
    }
    vec![]
}

struct Provider {
    kind: String,
    config: HashMap<String, String>,
}

const KEY: &str = "api_key";
const HEADERS: &str = "custom_headers";
const PROGRAM: &str = "binary_path";

fn provider(
    current: Option<&Provider>,
    wanted: &Provider,
    key_stored: bool,
    headers_stored: bool,
) -> Vec<Grant> {
    let mut needed = Vec::new();
    let program = |provider: &Provider| {
        let path = provider.config.get(PROGRAM).map(|path| path.trim());
        path.filter(|path| !path.is_empty()).map(str::to_string)
    };
    let runs = program(wanted);
    let same_kind = current.is_some_and(|current| current.kind == wanted.kind);
    if runs.is_some() && !(same_kind && current.and_then(program) == runs) {
        needed.push(Grant::Manage);
    }

    // A credential that is not given stays as stored. Whoever may not read it
    // must not have it sent somewhere else.
    let keeps_key = key_stored && wanted.config.get(KEY).is_none_or(|key| key.is_empty());
    let keeps_headers = headers_stored && !wanted.config.contains_key(HEADERS);
    let settings = |provider: &Provider| {
        let mut settings = provider.config.clone();
        settings.retain(|key, value| key != KEY && key != HEADERS && !value.is_empty());
        settings
    };
    let unchanged = same_kind && current.map(settings) == Some(settings(wanted));
    if (keeps_key || keeps_headers) && !unchanged {
        needed.push(Grant::Secrets);
    }
    needed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn of(kind: &str, config: &[(&str, &str)]) -> Provider {
        Provider {
            kind: kind.into(),
            config: config
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        }
    }

    #[tokio::test]
    async fn arguments_that_do_more_need_more() {
        let app = AppHandle::new(tokio::runtime::Handle::current());
        let extra = |command: &str, args: Value| extra(&app, command, &args);
        assert!(extra(
            "engine_status",
            json!({ "recipeId": "x", "binaryPath": " " })
        )
        .is_empty());
        assert_eq!(
            extra(
                "engine_status",
                json!({ "recipeId": "x", "binaryPath": "/bin/ls" })
            ),
            [Grant::Manage]
        );
        assert!(extra(
            "preview_routing_policy",
            json!({ "executeClassifier": false })
        )
        .is_empty());
        assert_eq!(
            extra(
                "preview_routing_policy",
                json!({ "executeClassifier": true })
            ),
            [Grant::Configuration]
        );
        assert!(extra(
            "create_client",
            json!({ "name": "a", "reverseProxy": null })
        )
        .is_empty());
        for args in [
            json!({ "name": "a", "reverseProxy": {} }),
            json!({ "name": "a", "llmMode": "reverse_proxy" }),
            json!({ "name": "a", "llmMode": { "reverse_proxy": null } }),
        ] {
            assert_eq!(extra("create_client", args), [Grant::Manage]);
        }
        let mode = |mode: Value| {
            extra(
                "set_client_llm_mode",
                json!({ "clientId": "a", "mode": mode }),
            )
        };
        assert!(mode(json!("gateway")).is_empty());
        assert!(mode(json!({ "gateway": null })).is_empty());
        assert_eq!(mode(json!("reverse_proxy")), [Grant::Manage]);
        assert_eq!(mode(json!({ "reverse_proxy": null })), [Grant::Manage]);
    }

    #[test]
    fn a_stored_key_is_not_taken_over_by_a_name() {
        let stored = |account: &str| ["Old", "Azure:custom_headers"].contains(&account);
        let rename = |new_name: &str| rename("Mine", new_name, stored);
        for free in ["Other", "Mine", " Mine ", "", " "] {
            assert!(rename(free).is_empty(), "{free:?}");
        }
        for taken in ["Old", " Old ", "Azure", "Azure:custom_headers"] {
            assert_eq!(rename(taken), [Grant::Secrets], "{taken:?}");
        }
    }

    #[test]
    fn what_returns_a_key_needs_secrets() {
        for name in ["try_it_out_app", "get_internal_test_token"] {
            let spec = crate::commands::TABLE.iter().find(|c| c.name == name);
            let grants = spec.unwrap().grants;
            assert_eq!(grants, [Grant::Manage, Grant::Secrets], "{name}");
        }
    }

    #[tokio::test]
    async fn tray_items_need_what_their_commands_need() {
        let app = AppHandle::new(tokio::runtime::Handle::current());
        let extra = |id: &str| extra(&app, "tray_menu_action", &json!({ "id": id }));
        assert!(extra("open_skills_page").is_empty());
        assert!(extra("no such item").is_empty());
        assert_eq!(extra("toggle_server"), [Grant::Manage]);
        assert_eq!(extra("toggle_coding_agent_c1"), [Grant::Manage]);
        assert_eq!(extra("usage_reset_use__a|b"), [Grant::Providers]);
        assert_eq!(
            extra("create_and_copy_api_key"),
            [Grant::Configuration, Grant::Secrets]
        );
    }

    #[test]
    fn a_stored_key_is_not_sent_elsewhere_by_who_may_not_read_it() {
        let current = of("openai", &[("base_url", "https://a"), (KEY, "k")]);
        let check = |wanted: &Provider| provider(Some(&current), wanted, true, false);
        // The same again, a new key, or a new key and address.
        assert!(check(&of("openai", &[("base_url", "https://a"), (KEY, "")])).is_empty());
        assert!(check(&of("openai", &[("base_url", "https://a"), (KEY, "n")])).is_empty());
        assert!(check(&of("other", &[("base_url", "https://b"), (KEY, "n")])).is_empty());
        for elsewhere in [
            of("openai", &[("base_url", "https://b")]),
            of("other", &[("base_url", "https://a")]),
            of("openai", &[]),
        ] {
            assert_eq!(check(&elsewhere), [Grant::Secrets]);
        }
        // Headers may be credentials too, and a leftover key counts.
        let wanted = of("openai", &[("base_url", "https://b"), (KEY, "n")]);
        assert_eq!(
            provider(Some(&current), &wanted, true, true),
            [Grant::Secrets]
        );
        assert_eq!(provider(None, &of("x", &[]), true, false), [Grant::Secrets]);
        assert!(provider(None, &of("x", &[]), false, false).is_empty());
    }

    #[test]
    fn choosing_a_program_needs_manage() {
        let current = of("llamacpp", &[(PROGRAM, "/a")]);
        let check = |wanted: &Provider| provider(Some(&current), wanted, false, false);
        assert!(check(&of("llamacpp", &[(PROGRAM, "/a"), ("other", "1")])).is_empty());
        assert!(check(&of("llamacpp", &[])).is_empty());
        assert_eq!(check(&of("llamacpp", &[(PROGRAM, "/b")])), [Grant::Manage]);
        assert_eq!(check(&of("kev", &[(PROGRAM, "/a")])), [Grant::Manage]);
        assert_eq!(
            provider(None, &of("kev", &[(PROGRAM, "/a")]), false, false),
            [Grant::Manage]
        );
    }
}
