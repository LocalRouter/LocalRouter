//! Known secrets in traffic through the HTTPS proxy, in every scanning mode.
use super::{secret_policy_tests::fixture, AppFirewall};
use lr_config::SecretScanAction as Action;
use lr_proxy::{
    active::{Firewall, FirewallRequest, StreamRequest},
    interceptor::{RequestAction, StreamMasking, StreamOpen, StreamPolicy, DEFAULT_STREAM_LAG},
    request_stream::{RequestPipeline, MAX_HOLD},
};
use lr_secret_scanner::known::{KnownSecrets, Origin};
use lr_types::secret_context::SecretContext;
use serde_json::{json, Value};
use std::sync::Arc;

const PASSWORD: &str = "Blauwal-trinkt7Tee";
const ALL: [(Action, StreamMasking); 4] = [
    (Action::Redact, StreamMasking::Redact),
    (Action::Ask, StreamMasking::Ask),
    (Action::Notify, StreamMasking::Notify),
    (Action::Off, StreamMasking::Off),
];

fn firewall(root: &std::path::Path, action: Action) -> (AppFirewall, FirewallRequest) {
    let (mut firewall, mut request) = fixture(
        root,
        lr_config::LlmMode::Proxy,
        Arc::new(lr_api_keys::MockKeychain::new()),
    );
    let known = KnownSecrets::open(
        root.join("known-secrets.db"),
        Arc::new(lr_api_keys::MockKeychain::new()),
    );
    let origin = Origin {
        source: "bitwarden".into(),
        item: "item".into(),
        field: "password".into(),
    };
    known.add(&[(PASSWORD, origin)]).unwrap();
    firewall.state.known_secrets = Arc::new(known);
    firewall
        .config_manager
        .update(|config| config.secret_scanning.action = action)
        .unwrap();
    request.body = json!({"model":"local-test","input":[
        {"role":"user","content":format!("log in with {PASSWORD}")},
        {"type":"function_call_output","call_id":"c","output":format!("password={PASSWORD}")},
    ]});
    (firewall, request)
}

fn quiet(firewall: &AppFirewall, what: &str) {
    assert!(firewall.firewall.list_pending().is_empty(), "{what}");
}

#[tokio::test]
async fn a_buffered_request_is_masked_and_its_answer_restored() {
    for (action, _) in ALL {
        let root = tempfile::tempdir().unwrap();
        let (firewall, request) = firewall(root.path(), action.clone());
        let evaluated = firewall.evaluate(&request);
        let evaluated = tokio::time::timeout(std::time::Duration::from_secs(20), evaluated)
            .await
            .expect("no question");
        let RequestAction::Protect { body, vault } = evaluated else {
            panic!("{action:?}");
        };
        let sent = String::from_utf8(body).unwrap();
        assert!(!sent.contains(PASSWORD), "{action:?}: {sent}");
        let sent: Value = serde_json::from_str(&sent).unwrap();
        let said = sent["input"][0]["content"].as_str().unwrap();
        assert_eq!(
            vault.restore_text(said, true).unwrap(),
            format!("log in with {PASSWORD}")
        );
        quiet(&firewall, &format!("{action:?}"));
    }
}

#[tokio::test]
async fn a_streamed_request_is_masked() {
    for (action, masking) in ALL {
        let root = tempfile::tempdir().unwrap();
        let (firewall, base) = firewall(root.path(), action.clone());
        let request = StreamRequest {
            client_id: base.client_id.clone(),
            session_id: base.session_id.clone(),
            secret_session: base.secret_session.clone(),
            host: base.host.clone(),
            method: base.method.clone(),
            path: base.path.clone(),
            provider: base.provider.clone(),
            model: Some("local-test".into()),
            format: lr_proxy::wire::WireFormat::OpenAiResponses,
            preview: None,
            trace: None,
            admission: Default::default(),
        };
        let policy = StreamPolicy {
            masking,
            needs_model: false,
            whole_document: false,
            lag: DEFAULT_STREAM_LAG,
            restore_only: false,
            strict: false,
            incremental: false,
        };
        let StreamOpen::Stream {
            mut session,
            vault,
            tee,
        } = firewall.open_stream(&request, &policy).await
        else {
            panic!("{action:?}");
        };
        assert!(!tee, "{action:?}: the original bytes may not be forwarded");
        let bytes = serde_json::to_vec(&base.body).unwrap();
        let mut pipeline = RequestPipeline::new(DEFAULT_STREAM_LAG, MAX_HOLD);
        let mut sent = Vec::new();
        // Cut inside the password.
        for piece in bytes.chunks(11) {
            pipeline.push(piece, None, &mut sent).unwrap();
        }
        pipeline.open();
        pipeline.finish(session.as_mut(), &mut sent).unwrap();
        let sent = String::from_utf8(sent).unwrap();
        assert!(!sent.contains(PASSWORD), "{action:?}: {sent}");
        let mut sent: Value = serde_json::from_str(&sent).unwrap();
        vault.unwrap().restore(&mut sent, true).unwrap();
        assert_eq!(sent["input"][0], base.body["input"][0], "{action:?}");
        quiet(&firewall, &format!("{action:?}"));
    }
}

#[tokio::test]
async fn what_the_monitor_and_popups_show_is_masked() {
    for (action, _) in ALL {
        let root = tempfile::tempdir().unwrap();
        let (firewall, request) = firewall(root.path(), action.clone());
        for content in [
            serde_json::to_vec(&request.body).unwrap(),
            format!("refused: {PASSWORD}").into_bytes(),
        ] {
            let mut content = content;
            assert!(firewall.mask_for_monitor(&request.client_id, &mut content));
            let shown = String::from_utf8(content).unwrap();
            assert!(!shown.contains(PASSWORD), "{action:?}: {shown}");
        }
        let preview = firewall.masked_preview(
            &request.client_id,
            Some(&lr_proxy::active::StreamPreview {
                text: format!("{{\"input\":\"{PASSWORD}"),
                received: 1,
                truncated: true,
            }),
        );
        assert!(!preview.text.contains(PASSWORD), "{action:?}");
    }
}
