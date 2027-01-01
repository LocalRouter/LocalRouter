//! Known secrets (`lr_secret_scanner::known`) at the native request boundary:
//! masked in every scanning mode, without a label a rule could find them by.
use super::content_tests::{app, post_json, text, with_action, Seen};
use super::*;
use lr_config::SecretScanAction as Action;
use lr_secret_scanner::known::{KnownSecrets, Origin};
use serde_json::json;
use tower::ServiceExt;

const PASSWORD: &str = "Blauwal-trinkt7Tee";
const ALL: [Action; 4] = [Action::Redact, Action::Ask, Action::Notify, Action::Off];

/// A state in which [`PASSWORD`] is known, and storage for its references.
fn state(
    action: Action,
) -> (
    tempfile::TempDir,
    AppState,
    Arc<dyn lr_api_keys::KeychainStorage>,
) {
    let (root, mut state) = with_action(action);
    let known = KnownSecrets::open(
        root.path().join("known-secrets.db"),
        Arc::new(lr_api_keys::MockKeychain::new()),
    );
    let origin = Origin {
        source: "bitwarden".into(),
        item: "item".into(),
        field: "password".into(),
    };
    known.add(&[(PASSWORD, origin)]).unwrap();
    state.known_secrets = Arc::new(known);
    (root, state, Arc::new(lr_api_keys::MockKeychain::new()))
}

/// The routes of the boundary, and the inference route.
async fn send(
    state: &AppState,
    storage: &Arc<dyn lr_api_keys::KeychainStorage>,
    path: &str,
    body: &Value,
) -> (String, String) {
    let seen = Seen::default();
    let owner = state.config_manager.get().clients[0].id.clone();
    let response = if path == "/v1/chat/completions" {
        let (seen, storage) = (seen.clone(), storage.clone());
        axum::Router::new()
            .route(
                path,
                axum::routing::post(move |axum::Json(body): axum::Json<Value>| async move {
                    seen.lock().unwrap().push(body.to_string());
                    let said = body["messages"][0]["content"].clone();
                    axum::Json(json!({"choices":[{"message":{"role":"assistant","content":said}}]}))
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                move |State(state): State<AppState>, request: Request, next: Next| {
                    let storage = storage.clone();
                    async move {
                        run(state, request, next, storage)
                            .await
                            .unwrap_or_else(|error| error.into_response())
                    }
                },
            ))
            .layer(axum::Extension(AuthContext {
                api_key_id: owner,
                credential_scope: None,
                model_selection: None,
            }))
            .oneshot(post_json(path, body))
            .await
            .unwrap()
    } else {
        app(state.clone(), storage.clone(), seen.clone())
            .oneshot(post_json(path, body))
            .await
            .unwrap()
    };
    let (status, response) = text(response).await;
    assert_eq!(status, 200, "{path}: {response}");
    let forwarded = seen.lock().unwrap().clone();
    assert_eq!(forwarded.len(), 1, "{path}");
    (forwarded[0].clone(), response)
}

fn cases() -> Vec<(&'static str, Value)> {
    let said = format!("please log in with {PASSWORD} now");
    vec![
        (
            "/v1/chat/completions",
            json!({"model":"m","messages":[{"role":"user","content":said}]}),
        ),
        (
            "/v1/messages/count_tokens",
            json!({"model":"p/m","messages":[{"role":"user","content":said}]}),
        ),
        ("/v1/embeddings", json!({"model":"m","input":["a", said]})),
        ("/v1/images/generations", json!({"model":"m","prompt":said})),
        (
            "/v1/rerank",
            json!({"model":"m","query":"q","documents":[said]}),
        ),
    ]
}

#[tokio::test]
async fn a_known_password_is_masked_in_every_mode_without_asking_or_notifying() {
    for action in ALL {
        let (_root, state, storage) = state(action.clone());
        for (path, body) in cases() {
            let (forwarded, response) = send(&state, &storage, path, &body).await;
            assert!(
                !forwarded.contains(PASSWORD) && forwarded.contains("localrouter-redacted"),
                "{action:?} {path}: {forwarded}"
            );
            assert!(response.contains(PASSWORD), "{action:?} {path}: {response}");
        }
        let pending = state.mcp_gateway.firewall_manager.list_pending();
        assert!(pending.is_empty(), "{action:?}");
        let events = state.monitor_store.list(0, 100, None).events;
        for event in events {
            let event = state.monitor_store.get(&event.id).unwrap();
            let shown = serde_json::to_string(&event).unwrap();
            assert!(!shown.contains(PASSWORD), "{action:?}: {shown}");
        }
    }
}

/// A rule finds it too, next to a label: Ask and Notify stay quiet, since the
/// answer is given.
#[tokio::test]
async fn a_labelled_known_password_asks_nobody() {
    for action in ALL {
        let (_root, state, storage) = state(action.clone());
        let body = json!({"model":"m","messages":[
            {"role":"user","content":format!("password={PASSWORD}")}]});
        let sent = send(&state, &storage, "/v1/chat/completions", &body);
        let (forwarded, _) = tokio::time::timeout(std::time::Duration::from_secs(20), sent)
            .await
            .expect("no question");
        assert!(!forwarded.contains(PASSWORD), "{action:?}: {forwarded}");
        let pending = state.mcp_gateway.firewall_manager.list_pending();
        assert!(pending.is_empty(), "{action:?}");
    }
}

#[tokio::test]
async fn a_form_field_is_masked_with_scanning_off_too() {
    for action in ALL {
        let (_root, state, storage) = state(action.clone());
        let owner = state.config_manager.get().clients[0].id.clone();
        let vault = Arc::new(Vault::for_client(storage.clone(), &owner));
        attach_monitor(&state, &vault, &owner, None);
        if !crate::content_scan::masks(&action) {
            vault.set_restore_only();
        }
        let mut prompt = format!("say {PASSWORD}");
        crate::content_scan::with_form_vault(
            vault,
            crate::content_scan::scan_form_fields(&state, &owner, "m", &mut [&mut prompt]),
        )
        .await
        .unwrap();
        assert!(!prompt.contains(PASSWORD), "{action:?}: {prompt}");
        assert!(prompt.contains("localrouter-redacted"), "{action:?}");
    }
}

/// Batches have no vault to restore from: the value is taken out.
#[tokio::test]
async fn without_a_vault_the_value_is_removed() {
    use crate::routes::pipeline::{scan_request_for_secrets, SecretScanOutcome};
    for action in [Action::Off, Action::Notify, Action::Redact] {
        let (_root, state, _storage) = state(action.clone());
        let owner = state.config_manager.get().clients[0].id.clone();
        let mut body = json!({"messages":[{"role":"user","content":format!("use {PASSWORD}")}]});
        let SecretScanOutcome::Redact(redaction) =
            scan_request_for_secrets(&state, &owner, "m", &body).await
        else {
            panic!("{action:?}");
        };
        redaction.apply(&mut body);
        assert!(!body.to_string().contains(PASSWORD), "{action:?}");
    }
}

#[tokio::test]
async fn a_marked_value_is_recognised_until_its_decision_is_gone() {
    let (_root, state, storage) = state(Action::Off);
    let owner = state.config_manager.get().clients[0].id.clone();
    let marked = "Zebra-isst4Birnen";
    let value = crate::secret_policies::RememberedValue::new(
        marked.to_owned(),
        "rule".into(),
        "Rule".into(),
        "hint".into(),
    );
    let decision = crate::secret_policies::remember(
        &state.config_manager,
        &state.secret_dismissal_cache,
        &owner,
        value,
        true,
    )
    .await
    .unwrap();
    crate::secret_policies::add_known(&state, decision, marked.to_owned().into())
        .await
        .unwrap();
    crate::secret_policies::forget_removed_decisions(&state).await;
    let body =
        json!({"model":"m","messages":[{"role":"user","content":format!("{marked} {PASSWORD}")}]});
    let (forwarded, _) = send(&state, &storage, "/v1/chat/completions", &body).await;
    assert!(!forwarded.contains(marked), "{forwarded}");

    state
        .config_manager
        .update(|config| {
            config.clients[0].secret_scanning.dismissed_secrets.clear();
        })
        .unwrap();
    crate::secret_policies::forget_removed_decisions(&state).await;
    let (forwarded, _) = send(&state, &storage, "/v1/chat/completions", &body).await;
    assert!(forwarded.contains(marked), "{forwarded}");
    // What came from a password manager stays.
    assert!(!forwarded.contains(PASSWORD), "{forwarded}");
}

/// A response is restored even when the request had no known secret: a tool
/// of a password manager can hand out a reference at any time.
#[tokio::test]
async fn references_are_restored_while_a_password_manager_is_connected() {
    let (root, mut state, storage) = state(Action::Off);
    let known = KnownSecrets::open(
        root.path().join("empty.db"),
        Arc::new(lr_api_keys::MockKeychain::new()),
    );
    known.set_expected(true);
    state.known_secrets = Arc::new(known);
    let owner = state.config_manager.get().clients[0].id.clone();
    let vault = Vault::for_client(storage.clone(), &owner);
    vault.register(PASSWORD).unwrap();
    let mut reference = json!(PASSWORD);
    vault.protect(&mut reference).unwrap();
    let body = json!({"model":"m","messages":[{"role":"user","content":reference}]});
    let (forwarded, response) = send(&state, &storage, "/v1/chat/completions", &body).await;
    assert!(!forwarded.contains(PASSWORD));
    assert!(response.contains(PASSWORD), "{response}");
}

/// MCP servers also write to clients by themselves.
#[tokio::test]
async fn notifications_have_no_known_secret() {
    let (_root, state, _) = state(Action::Off);
    let owner = state.config_manager.get().clients[0].id.clone();
    let notification = lr_mcp::protocol::JsonRpcNotification {
        jsonrpc: "2.0".into(),
        method: "notifications/message".into(),
        params: Some(json!({ "level": "info", "data": { "line": format!("pw={PASSWORD};") } })),
    };
    let outgoing = crate::secret_policies::Outgoing::new(&state, &owner);
    let sent = outgoing.json(&notification).unwrap();
    assert!(!sent.contains(PASSWORD), "{sent}");
    let sent: Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["method"], "notifications/message");
    assert_eq!(sent["params"]["level"], "info");

    // Unless the client may see it.
    let value = crate::secret_policies::RememberedValue::new(
        PASSWORD.into(),
        "rule".into(),
        "Rule".into(),
        "hint".into(),
    );
    let (config, cache) = (&state.config_manager, &state.secret_dismissal_cache);
    crate::secret_policies::remember(config, cache, &owner, value, false)
        .await
        .unwrap();
    assert!(outgoing.json(&notification).unwrap().contains(PASSWORD));
    let other = crate::secret_policies::Outgoing::new(&state, "other");
    assert!(!other.json(&notification).unwrap().contains(PASSWORD));
}
