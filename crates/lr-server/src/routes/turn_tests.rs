//! How a turn ends on every LLM endpoint: guardrail refusals, the paid
//! fallback, model approvals, and the record of a call that failed, broke off
//! or was abandoned.

use super::*;
use axum::response::Response;
use lr_guardrails::{
    FlaggedCategory, InferenceMode, SafetyCategory, SafetyCategoryInfo, SafetyCheckInput,
    SafetyModel, SafetyVerdict,
};

const CHAT: &str = "/v1/chat/completions";
const COMPLETIONS: &str = "/v1/completions";
const RESPONSES: &str = "/v1/responses";
const MESSAGES: &str = "/v1/messages";
const COUNT_TOKENS: &str = "/v1/messages/count_tokens";

/// A minimal request to `path`.
fn turn_body(path: &str, stream: bool) -> Value {
    let mut body = match path {
        CHAT => json!({"messages": [{"role": "user", "content": "Hi"}]}),
        COMPLETIONS => json!({"prompt": "Hi"}),
        RESPONSES => json!({"input": "Hi", "store": false}),
        MESSAGES => json!({"messages": [{"role": "user", "content": "Hi"}], "max_tokens": 16}),
        COUNT_TOKENS => json!({"messages": [{"role": "user", "content": "Hi"}]}),
        other => panic!("{other}"),
    };
    body["model"] = json!(MODEL);
    if path != COUNT_TOKENS {
        body["stream"] = json!(stream);
    }
    body
}

/// Call the endpoint's handler; the response body is not read yet.
async fn send(state: AppState, client_id: String, path: &str, body: Value) -> Response {
    let auth = Extension(AuthContext {
        api_key_id: client_id.clone(),
        credential_scope: None,
        model_selection: None,
    });
    let client = Some(Extension(ClientAuthContext { client_id }));
    let state = State(state);
    let result = match path {
        CHAT => {
            let body = GatewayJson(serde_json::from_value(body).unwrap());
            crate::routes::chat::chat_completions(state, auth, client, body).await
        }
        COMPLETIONS => {
            let body = GatewayJson(serde_json::from_value(body).unwrap());
            crate::routes::completions::completions(state, auth, client, body).await
        }
        RESPONSES => {
            let body = GatewayJson(serde_json::from_value(body).unwrap());
            create_response(state, auth, client, body).await
        }
        MESSAGES => {
            let body = GatewayJson(serde_json::from_value(body).unwrap());
            let headers = Default::default();
            crate::routes::messages::create_message(state, auth, client, headers, body).await
        }
        COUNT_TOKENS => {
            let body = GatewayJson(serde_json::from_value(body).unwrap());
            let headers = Default::default();
            crate::routes::messages::count_tokens(state, auth, client, headers, body).await
        }
        other => panic!("{other}"),
    };
    result.unwrap_or_else(IntoResponse::into_response)
}

async fn read(response: Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

impl Harness {
    async fn answer(&self, path: &str, stream: bool) -> (StatusCode, String) {
        let body = turn_body(path, stream);
        let turn = send(self.state.clone(), self.client_id.clone(), path, body);
        tokio::time::timeout(Duration::from_secs(10), async { read(turn.await).await })
            .await
            .unwrap_or_else(|_| panic!("{path} stream={stream} answers"))
    }

    fn spawn_turn(
        &self,
        path: &'static str,
        stream: bool,
    ) -> tokio::task::JoinHandle<(StatusCode, String)> {
        let (state, client_id) = (self.state.clone(), self.client_id.clone());
        tokio::spawn(async move {
            read(send(state, client_id, path, turn_body(path, stream)).await).await
        })
    }

    async fn popup(&self) -> PendingApprovalInfo {
        let firewall = self.state.mcp_gateway.firewall_manager.clone();
        wait_for(|| !firewall.list_pending().is_empty()).await;
        firewall.list_pending().remove(0)
    }

    /// Install a safety model that flags every request with `actions`.
    fn flag_everything(&self, actions: &[(SafetyCategory, &str)]) {
        self.state
            .replace_safety_engine(Arc::new(lr_guardrails::SafetyEngine::new(
                vec![Arc::new(StubModel(Ok(actions
                    .iter()
                    .map(|(category, _)| category.clone())
                    .collect())))],
                0.5,
            )));
        self.state
            .config_manager
            .update(|config| {
                config.guardrails.category_actions = actions
                    .iter()
                    .map(|(category, action)| lr_config::CategoryActionEntry {
                        category: lr_guardrails::category_to_serde_name(category),
                        action: action.to_string(),
                    })
                    .collect();
            })
            .unwrap();
    }

    /// The turn's monitor event once it is no longer pending: its status and
    /// error.
    async fn recorded(&self) -> (lr_monitor::EventStatus, Option<String>) {
        wait_for(|| self.state.monitor_store.pending_requests() == 0).await;
        let events = self.llm_call_events();
        assert_eq!(events.len(), 1, "{events:?}");
        let lr_monitor::MonitorEventData::LlmCall { error, .. } = &events[0].data else {
            unreachable!()
        };
        (events[0].status, error.clone())
    }

    /// `(successful, failed, output tokens)` of all turns so far.
    fn counted(&self) -> (u64, u64, u64) {
        let now = chrono::Utc::now();
        self.state
            .metrics_collector
            .get_global_range(
                now - chrono::Duration::hours(1),
                now + chrono::Duration::hours(1),
            )
            .iter()
            .fold((0, 0, 0), |sum, point| {
                (
                    sum.0 + point.successful_requests,
                    sum.1 + point.failed_requests,
                    sum.2 + point.output_tokens,
                )
            })
    }
}

/// Answers every check with these categories, or fails.
struct StubModel(Result<Vec<SafetyCategory>, &'static str>);

#[async_trait]
impl SafetyModel for StubModel {
    fn id(&self) -> &str {
        "stub"
    }
    fn model_type_id(&self) -> &str {
        "stub"
    }
    fn display_name(&self) -> &str {
        "Stub"
    }
    fn supported_categories(&self) -> Vec<SafetyCategoryInfo> {
        Vec::new()
    }
    fn inference_mode(&self) -> InferenceMode {
        InferenceMode::MultiCategory
    }
    async fn check(&self, _input: &SafetyCheckInput) -> Result<SafetyVerdict, String> {
        let flagged = self.0.as_ref().map_err(|e| e.to_string())?;
        Ok(SafetyVerdict {
            model_id: "stub".into(),
            model_label: None,
            is_safe: flagged.is_empty(),
            flagged_categories: flagged
                .iter()
                .map(|category| FlaggedCategory {
                    category: category.clone(),
                    confidence: Some(1.0),
                    native_label: "x".into(),
                })
                .collect(),
            confidence: Some(1.0),
            raw_output: String::new(),
            check_duration_ms: 0,
        })
    }
}

// ── Guardrails ─────────────────────────────────────────────────────────────

/// A blocked category refuses the turn on every endpoint, also beside
/// categories that would only notify or ask; no popup is raised.
#[tokio::test]
async fn a_blocked_category_refuses_the_turn_on_every_endpoint() {
    let cases = [
        vec![(SafetyCategory::Jailbreak, "block")],
        vec![
            (SafetyCategory::Jailbreak, "block"),
            (SafetyCategory::Hate, "notify"),
        ],
        vec![
            (SafetyCategory::Jailbreak, "block"),
            (SafetyCategory::Hate, "ask"),
        ],
    ];
    for actions in &cases {
        for path in [CHAT, COMPLETIONS, RESPONSES, MESSAGES] {
            for stream in [false, true] {
                let case = format!("{path} stream={stream} {actions:?}");
                let h = harness(false, vec![text("Secret answer")], |_| {}).await;
                h.flag_everything(actions);
                let (status, body) = h.answer(path, stream).await;
                assert!(!body.contains("Secret"), "{case}: {body}");
                // Chat and completions answer beside the scan, so their
                // streams have begun when the verdict comes.
                if stream && [CHAT, COMPLETIONS].contains(&path) {
                    assert_eq!(status, StatusCode::OK, "{case}: {body}");
                    let events = chat_chunks(&body);
                    assert_eq!(events.len(), 1, "{case}: {body}");
                    assert_eq!(events[0]["error"]["code"], "guardrails_denied", "{case}");
                } else {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
                }
                assert!(
                    h.state
                        .mcp_gateway
                        .firewall_manager
                        .list_pending()
                        .is_empty(),
                    "{case}"
                );
                let (status, error) = h.recorded().await;
                assert_eq!(status, lr_monitor::EventStatus::Error, "{case}: {error:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_category_that_only_notifies_lets_the_turn_pass() {
    for path in [CHAT, COMPLETIONS] {
        for stream in [false, true] {
            let h = harness(false, vec![text("Fine answer")], |_| {}).await;
            h.flag_everything(&[(SafetyCategory::Hate, "notify")]);
            let (status, body) = h.answer(path, stream).await;
            assert_eq!(status, StatusCode::OK, "{path} {stream}: {body}");
            assert!(body.contains("swer"), "{path} {stream}: {body}");
            assert!(!body.contains("error"), "{path} {stream}: {body}");
        }
    }
}

/// The popup of a category that asks decides on `/v1/completions` too.
#[tokio::test]
async fn a_guardrail_popup_decides_a_completion() {
    for stream in [false, true] {
        for allow in [false, true] {
            let case = format!("stream={stream} allow={allow}");
            let h = harness(false, vec![text("Fine answer")], |_| {}).await;
            h.flag_everything(&[(SafetyCategory::Hate, "ask")]);
            let turn = h.spawn_turn(COMPLETIONS, stream);
            let pending = h.popup().await;
            assert!(!turn.is_finished(), "{case}");
            h.decide(
                &pending,
                if allow {
                    FirewallApprovalAction::AllowOnce
                } else {
                    FirewallApprovalAction::Deny
                },
            );
            let (status, body) = turn.await.unwrap();
            assert_eq!(body.contains("swer"), allow, "{case}: {body}");
            if !allow && !stream {
                assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
            }
            let (status, _) = h.recorded().await;
            let expected = if allow {
                lr_monitor::EventStatus::Complete
            } else {
                lr_monitor::EventStatus::Error
            };
            assert_eq!(status, expected, "{case}");
        }
    }
}

/// An answer the guardrails withhold was still generated: it counts as a
/// failed request with its tokens.
#[tokio::test]
async fn a_withheld_answer_counts_its_tokens() {
    for path in [CHAT, COMPLETIONS] {
        let h = harness(false, vec![text("Secret answer")], |_| {}).await;
        h.flag_everything(&[(SafetyCategory::Hate, "block")]);
        let (status, body) = h.answer(path, false).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        h.recorded().await;
        assert_eq!(h.counted(), (0, 1, 5), "{path}");
    }
}

/// With parallel scanning off, a refused request reaches no provider.
#[tokio::test]
async fn without_parallel_scanning_nothing_is_sent_before_the_verdict() {
    for path in [CHAT, COMPLETIONS] {
        for stream in [false, true] {
            let h = harness(false, vec![text("Secret answer")], |_| {}).await;
            h.flag_everything(&[(SafetyCategory::Hate, "block")]);
            h.state
                .config_manager
                .update(|config| config.guardrails.parallel_guardrails = false)
                .unwrap();
            let (status, body) = h.answer(path, stream).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} {stream}: {body}");
            assert!(h.requests().is_empty(), "{path} {stream}");
            assert_eq!(h.recorded().await.0, lr_monitor::EventStatus::Error);
        }
    }
}

/// With parallel scanning off, the prompt does not reach the decision model
/// of a routing policy before the verdict either.
#[tokio::test]
async fn without_parallel_scanning_the_routing_classifier_waits_for_the_verdict() {
    for path in [CHAT, COMPLETIONS] {
        for parallel in [false, true] {
            let case = format!("{path} parallel={parallel}");
            let h = harness(false, vec![text("Secret answer")], |strategy| {
                let mut policy: lr_config::RoutingPolicy = serde_json::from_value(
                    json!({"enabled": true, "weak_models": [["mock", "test-model"]]}),
                )
                .unwrap();
                policy.decision_model = Some(("mock".into(), "decider".into()));
                strategy.auto_config = Some(lr_config::AutoModelConfig {
                    permission: PermissionState::Allow,
                    routing_policy: Some(policy),
                    ..ask_auto_config()
                });
            })
            .await;
            h.flag_everything(&[(SafetyCategory::Hate, "block")]);
            h.state
                .config_manager
                .update(|config| config.guardrails.parallel_guardrails = parallel)
                .unwrap();
            let mut body = turn_body(path, false);
            body["model"] = json!("localrouter/auto");
            let turn = send(h.state.clone(), h.client_id.clone(), path, body);
            let (status, body) = read(turn.await).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
            let asked = h.provider.decisions.lock().len();
            assert_eq!(asked, usize::from(parallel), "{case}");
        }
    }
}

// ── Paid fallback ──────────────────────────────────────────────────────────

#[tokio::test]
async fn the_paid_fallback_setting_applies_to_every_endpoint() {
    for path in [CHAT, COMPLETIONS, RESPONSES, MESSAGES] {
        for stream in [false, true] {
            for fallback in [
                FreeTierFallback::Off,
                FreeTierFallback::Ask,
                FreeTierFallback::Allow,
            ] {
                let case = format!("{path} stream={stream} {fallback:?}");
                let h = harness(false, vec![text("Paid answer")], |strategy| {
                    strategy.free_tier_only = true;
                    strategy.free_tier_fallback = fallback.clone();
                })
                .await;
                let turn = h.spawn_turn(path, stream);
                if fallback == FreeTierFallback::Ask {
                    let pending = h.popup().await;
                    assert!(pending.is_free_tier_fallback, "{case}");
                    assert!(h.requests().is_empty(), "{case}");
                    h.decide(&pending, FirewallApprovalAction::AllowOnce);
                }
                let (status, body) = turn.await.unwrap();
                if fallback == FreeTierFallback::Off {
                    assert!(status.is_client_error(), "{case}: {status} {body}");
                    assert!(h.requests().is_empty(), "{case}");
                    assert_eq!(h.recorded().await.0, lr_monitor::EventStatus::Error);
                } else {
                    assert_eq!(status, StatusCode::OK, "{case}: {body}");
                    assert!(body.contains("swer"), "{case}: {body}");
                    assert_eq!(h.recorded().await.0, lr_monitor::EventStatus::Complete);
                }
            }
        }
    }
}

// ── Failures and abandoned turns ───────────────────────────────────────────

/// A provider that refuses the call ends the turn's record as an error, on
/// every endpoint, streaming or not.
#[tokio::test]
async fn a_refused_call_is_recorded_as_failed() {
    let refusals: [fn() -> AppError; 2] = [
        || AppError::Provider("the upstream is on fire".into()),
        || AppError::RateLimitExceeded,
    ];
    for refusal in refusals {
        for path in [CHAT, COMPLETIONS, RESPONSES, MESSAGES] {
            for stream in [false, true] {
                let case = format!("{path} stream={stream} {}", refusal());
                let h = harness(false, vec![], |_| {}).await;
                *h.provider.refuses.lock() = Some(refusal);
                let (status, body) = h.answer(path, stream).await;
                assert!(!status.is_success(), "{case}: {body}");
                let (recorded, error) = h.recorded().await;
                assert_eq!(recorded, lr_monitor::EventStatus::Error, "{case}");
                assert!(error.is_some(), "{case}");
                let (ok, failed, _) = h.counted();
                assert_eq!((ok, failed), (0, 1), "{case}");
            }
        }
    }
}

/// A stream that breaks off after some text reports the error to the client
/// and is recorded as failed, with the text and tokens it produced.
#[tokio::test]
async fn a_stream_that_breaks_off_is_recorded_as_failed() {
    for path in [CHAT, COMPLETIONS, RESPONSES, MESSAGES] {
        let h = harness(false, vec![text("Half an answer")], |_| {}).await;
        *h.provider.ending.lock() = Ending::BreaksOff;
        let (status, body) = h.answer(path, true).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert!(body.contains("Half an"), "{path}: {body}");
        assert!(body.contains("connection reset"), "{path}: {body}");

        let (recorded, error) = h.recorded().await;
        assert_eq!(recorded, lr_monitor::EventStatus::Error, "{path}");
        assert!(
            error.is_some_and(|e| e.contains("connection reset")),
            "{path}"
        );
        let events = h.llm_call_events();
        let lr_monitor::MonitorEventData::LlmCall {
            content_preview, ..
        } = &events[0].data
        else {
            unreachable!()
        };
        assert!(
            content_preview
                .as_deref()
                .is_some_and(|p| p.contains("Half")),
            "{path}: {content_preview:?}"
        );
        wait_for(|| h.counted().1 == 1).await;
        let (ok, failed, output) = h.counted();
        assert_eq!((ok, failed), (0, 1), "{path}");
        assert!(output > 0, "{path}: the text counts");
    }
}

/// Clients hang up as soon as they read the error; the stream is recorded as
/// failed all the same.
#[tokio::test]
async fn a_client_that_leaves_on_the_error_does_not_hide_it() {
    for path in [CHAT, COMPLETIONS, RESPONSES, MESSAGES] {
        let h = harness(false, vec![text("Half an answer")], |_| {}).await;
        *h.provider.ending.lock() = Ending::BreaksOff;
        let body = turn_body(path, true);
        let response = send(h.state.clone(), h.client_id.clone(), path, body).await;
        let mut events = response.into_body().into_data_stream();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), events.next()).await;
            let event = event.unwrap().expect("the error event").unwrap();
            if String::from_utf8_lossy(&event).contains("connection reset") {
                break;
            }
        }
        drop(events);
        let (recorded, error) = h.recorded().await;
        assert_eq!(recorded, lr_monitor::EventStatus::Error, "{path}");
        assert!(
            error.is_some_and(|e| e.contains("connection reset")),
            "{path}"
        );
        wait_for(|| h.counted().1 == 1).await;
        assert_eq!(h.counted().0, 0, "{path}");
    }
}

/// A client that goes away while the provider is still working leaves no
/// request pending in the monitor.
#[tokio::test]
async fn an_abandoned_turn_does_not_stay_pending() {
    for (mcp_via_llm, path) in [
        (false, CHAT),
        (false, COMPLETIONS),
        (false, RESPONSES),
        (false, MESSAGES),
        (true, CHAT),
        (true, RESPONSES),
        (true, MESSAGES),
    ] {
        // Before the provider has answered
        for stream in [false, true] {
            let h = harness(mcp_via_llm, vec![], |_| {}).await;
            h.provider
                .stalls_calls
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let turn = h.spawn_turn(path, stream);
            wait_for(|| h.requests().len() == 1).await;
            assert_eq!(
                h.state.monitor_store.pending_requests(),
                1,
                "{path} {stream} mcp={mcp_via_llm}"
            );
            turn.abort();
            h.recorded().await;
        }
        // Mid-stream
        let h = harness(mcp_via_llm, vec![text("Half an answer")], |_| {}).await;
        *h.provider.ending.lock() = Ending::Stalls;
        let body = turn_body(path, true);
        let response = send(h.state.clone(), h.client_id.clone(), path, body).await;
        let mut events = response.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(10), events.next()).await;
        assert!(first.is_ok_and(|e| e.is_some()), "{path} mcp={mcp_via_llm}");
        assert_eq!(
            h.state.monitor_store.pending_requests(),
            1,
            "{path} mcp={mcp_via_llm}"
        );
        drop(events);
        h.recorded().await;
    }
}

/// The same between the LLM calls of a tool loop: each call has an event of
/// its own.
#[tokio::test]
async fn an_abandoned_tool_loop_does_not_stay_pending() {
    for path in [CHAT, RESPONSES, MESSAGES] {
        for stream in [false, true] {
            let read_file = calls(&[("call_1", MCP_TOOL, "{}")]);
            let h = harness(true, vec![read_file], |_| {}).await;
            h.provider
                .stalls_calls
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let turn = h.spawn_turn(path, stream);
            wait_for(|| h.requests().len() == 2).await;
            assert_eq!(h.llm_call_events().len(), 2, "{path} {stream}");
            turn.abort();
            wait_for(|| h.state.monitor_store.pending_requests() == 0).await;
            assert!(
                h.llm_call_events()
                    .iter()
                    .any(|event| event.status == lr_monitor::EventStatus::Error),
                "{path} {stream}"
            );
        }
    }
}

/// An MCP-via-LLM stream that runs no tool loop is recorded like any other.
#[tokio::test]
async fn a_passed_through_stream_does_not_stay_pending() {
    for (path, choice) in [
        (CHAT, json!("none")),
        (RESPONSES, json!("none")),
        (MESSAGES, json!({"type": "none"})),
    ] {
        let h = harness(true, vec![text("An answer")], |_| {}).await;
        let mut body = turn_body(path, true);
        body["tool_choice"] = choice;
        let response = send(h.state.clone(), h.client_id.clone(), path, body).await;
        let (status, body) = read(response).await;
        assert_eq!(status, StatusCode::OK, "{path} {body}");
        assert!(h.requests()[0].tools.is_none(), "{path}");
        let (status, error) = h.recorded().await;
        assert_eq!(
            (status, error),
            (lr_monitor::EventStatus::Complete, None),
            "{path}"
        );
    }
}

/// A client that goes away while the guardrail popup is open withdraws it.
#[tokio::test]
async fn an_abandoned_turn_withdraws_its_guardrail_popup() {
    for stream in [false, true] {
        let h = harness(false, vec![text("Fine answer")], |_| {}).await;
        h.flag_everything(&[(SafetyCategory::Hate, "ask")]);
        let turn = h.spawn_turn(CHAT, stream);
        h.popup().await;
        turn.abort();
        let firewall = h.state.mcp_gateway.firewall_manager.clone();
        wait_for(|| firewall.list_pending().is_empty()).await;
        h.recorded().await;
    }
}

// ── Stream shape ───────────────────────────────────────────────────────────

/// Clients read `choices[0]` of every chunk: only a client that asked for
/// usage gets a chunk without choices, and only the usage chunk is one.
#[tokio::test]
async fn only_the_requested_usage_chunk_has_no_choices() {
    for path in [CHAT, COMPLETIONS] {
        for (mcp_via_llm, include_usage) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let case = format!("{path} mcp={mcp_via_llm} usage={include_usage}");
            let mut answer = text("An answer");
            answer.usage.prompt_tokens_details = Some(lr_providers::PromptTokensDetails {
                anthropic_cache_creation_1h_tokens: None,
                cached_tokens: Some(4),
                cache_creation_tokens: None,
                cache_read_tokens: None,
            });
            let h = harness(mcp_via_llm, vec![answer], |_| {}).await;
            h.provider
                .stream_usage
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let mut body = turn_body(path, true);
            body["stream_options"] = json!({"include_usage": include_usage});
            let (status, body) =
                read(send(h.state.clone(), h.client_id.clone(), path, body).await).await;
            assert_eq!(status, StatusCode::OK, "{case}: {body}");
            assert!(body.trim_end().ends_with("data: [DONE]"), "{case}: {body}");
            let mut chunks = chat_chunks(&body);
            if include_usage {
                let usage = chunks.pop().unwrap();
                assert_eq!(usage["choices"], json!([]), "{case}");
                assert_eq!(usage["usage"]["prompt_tokens"], 10, "{case}");
            }
            assert!(
                chunks
                    .iter()
                    .all(|c| c["choices"].as_array().is_some_and(|c| c.len() == 1)),
                "{case}: {body}"
            );
            assert_eq!(
                chunks.last().unwrap()["choices"][0]["finish_reason"],
                "stop",
                "{case}"
            );
        }
    }
}

// ── Model approval ─────────────────────────────────────────────────────────

/// The per-model approval is raised once per turn: by the endpoint for a
/// plain LLM call, by the orchestrator where MCP runs via the LLM.
#[tokio::test]
async fn a_model_set_to_ask_raises_one_popup_on_every_endpoint() {
    for mcp_via_llm in [false, true] {
        for path in [CHAT, COMPLETIONS, RESPONSES] {
            for allow in [false, true] {
                let case = format!("{path} mcp={mcp_via_llm} allow={allow}");
                let h = harness(mcp_via_llm, vec![text("An answer")], |strategy| {
                    strategy.model_permissions.global = PermissionState::Ask;
                })
                .await;
                let turn = h.spawn_turn(path, false);
                let pending = h.popup().await;
                assert!(pending.is_model_request, "{case}");
                assert!(h.requests().is_empty(), "{case}");
                h.decide(
                    &pending,
                    if allow {
                        FirewallApprovalAction::AllowOnce
                    } else {
                        FirewallApprovalAction::Deny
                    },
                );
                // A second popup would leave the turn waiting.
                let (status, body) = tokio::time::timeout(Duration::from_secs(10), turn)
                    .await
                    .unwrap_or_else(|_| panic!("{case}: one popup"))
                    .unwrap();
                if allow {
                    assert_eq!(status, StatusCode::OK, "{case}: {body}");
                } else {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
                    assert!(h.requests().is_empty(), "{case}");
                }
            }
        }
    }
}

/// Counting tokens is a plain provider call, so a client whose chats run MCP
/// via the LLM is asked for the model there too.
#[tokio::test]
async fn counting_tokens_asks_for_the_model_of_every_client() {
    for mcp_via_llm in [false, true] {
        let h = harness(mcp_via_llm, vec![], |strategy| {
            strategy.model_permissions.global = PermissionState::Ask;
        })
        .await;
        let turn = h.spawn_turn(COUNT_TOKENS, false);
        let pending = h.popup().await;
        assert!(pending.is_model_request, "{mcp_via_llm}");
        h.decide(&pending, FirewallApprovalAction::Deny);
        assert_eq!(turn.await.unwrap().0, StatusCode::FORBIDDEN);
    }
}

const EMBEDDINGS: &str = "/v1/embeddings";
const IMAGES: &str = "/v1/images/generations";
const IMAGE_EDITS: &str = "/v1/images/edits";
const TRANSCRIPTIONS: &str = "/v1/audio/transcriptions";
const TRANSLATIONS: &str = "/v1/audio/translations";
const SPEECH: &str = "/v1/audio/speech";
const NATIVE: [&str; 6] = [
    EMBEDDINGS,
    IMAGES,
    IMAGE_EDITS,
    TRANSCRIPTIONS,
    TRANSLATIONS,
    SPEECH,
];

/// Call an endpoint that takes no chat turn, with the text "Hi" and, for
/// uploads, a file holding "FILEBYTES".
async fn send_native(
    state: AppState,
    client_id: String,
    path: &str,
    model: &str,
) -> (StatusCode, String) {
    use crate::routes::{audio, embeddings, gateway_json::TypedJson, images};
    use axum::extract::{FromRequest, Multipart};

    let auth = Extension(AuthContext {
        api_key_id: client_id.clone(),
        credential_scope: None,
        model_selection: None,
    });
    let client = Some(Extension(ClientAuthContext { client_id }));
    let state = State(state);
    let form = |file: &str| {
        let body = format!(
            "--x\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n\
             --x\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nHi\r\n\
             --x\r\nContent-Disposition: form-data; name=\"{file}\"; filename=\"a.png\"\r\n\
             Content-Type: image/png\r\n\r\nFILEBYTES\r\n--x--\r\n"
        );
        let request = axum::http::Request::post("/")
            .header("content-type", "multipart/form-data; boundary=x")
            .body(axum::body::Body::from(body))
            .unwrap();
        async move { Multipart::from_request(request, &()).await.unwrap() }
    };
    let result = match path {
        EMBEDDINGS => {
            let body = json!({"model": model, "input": "Hi"});
            let body = TypedJson(serde_json::from_value(body).unwrap());
            embeddings::embeddings(state, auth, client, body).await
        }
        IMAGES => {
            let body = json!({"model": model, "prompt": "Hi"});
            let body = TypedJson(serde_json::from_value(body).unwrap());
            images::image_generations(state, auth, client, body).await
        }
        IMAGE_EDITS => images::image_edits(state, auth, client, form("image").await).await,
        TRANSCRIPTIONS => {
            audio::audio_transcriptions(state, auth, client, form("file").await).await
        }
        TRANSLATIONS => audio::audio_translations(state, auth, client, form("file").await).await,
        SPEECH => {
            let body = json!({"model": model, "input": "Hi", "voice": "alloy"});
            let body = TypedJson(serde_json::from_value(body).unwrap());
            audio::audio_speech(state, auth, client, body).await
        }
        other => panic!("{other}"),
    };
    read(result.unwrap_or_else(IntoResponse::into_response)).await
}

impl Harness {
    /// Send the request in the background; how it ends, with a time limit.
    fn spawn_native(
        &self,
        path: &'static str,
        model: &'static str,
    ) -> tokio::task::JoinHandle<(StatusCode, String)> {
        let (state, client_id) = (self.state.clone(), self.client_id.clone());
        tokio::spawn(async move {
            let answer = send_native(state, client_id, path, model);
            tokio::time::timeout(Duration::from_secs(10), answer)
                .await
                .unwrap_or_else(|_| panic!("{path} answers"))
        })
    }

    fn native_calls(&self) -> Vec<(String, String)> {
        self.provider.native_calls.lock().clone()
    }
}

/// Embedding input as token ids, one text or several, reaches the provider.
#[tokio::test]
async fn token_ids_are_embedded() {
    use crate::routes::{embeddings::embeddings, gateway_json::TypedJson};
    use axum::extract::FromRequest;
    let h = harness(false, vec![], |_| {}).await;
    let post = |input: Value| {
        let (state, client_id) = (h.state.clone(), h.client_id.clone());
        async move {
            let request = axum::http::Request::post("/v1/embeddings")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"model": MODEL, "input": input}).to_string(),
                ))
                .unwrap();
            let body = match TypedJson::from_request(request, &()).await {
                Ok(body) => body,
                Err(rejection) => return rejection.status(),
            };
            let auth = Extension(AuthContext {
                api_key_id: client_id.clone(),
                credential_scope: None,
                model_selection: None,
            });
            let client = Some(Extension(ClientAuthContext { client_id }));
            embeddings(State(state), auth, client, body)
                .await
                .unwrap_or_else(IntoResponse::into_response)
                .status()
        }
    };
    assert_eq!(post(json!([9906, 1917])).await, StatusCode::OK);
    assert_eq!(post(json!([[9906, 1917], [1]])).await, StatusCode::OK);
    let sent: Vec<String> = h
        .native_calls()
        .into_iter()
        .map(|(_, input)| input)
        .collect();
    assert_eq!(sent, ["[[9906,1917]]", "[[9906,1917],[1]]"]);
    for refused in [json!([]), json!([[]]), json!([[1], []]), json!([-1])] {
        assert_eq!(
            post(refused.clone()).await,
            StatusCode::BAD_REQUEST,
            "{refused}"
        );
    }
}

/// A client over its own limit is told when to try again, and the monitor
/// records it.
#[tokio::test]
async fn a_client_over_its_limit_is_told_when_to_retry() {
    for path in [CHAT, RESPONSES, MESSAGES] {
        let h = harness(false, vec![text("One"), text("Two")], |_| {}).await;
        h.state.rate_limiter.add_api_key_limiters(
            h.client_id.clone(),
            vec![lr_router::rate_limit::RateLimiter::new(
                lr_router::rate_limit::RateLimitType::Requests,
                1.0,
                60,
            )],
        );
        let turn = || {
            send(
                h.state.clone(),
                h.client_id.clone(),
                path,
                turn_body(path, false),
            )
        };
        assert_eq!(read(turn().await).await.0, StatusCode::OK, "{path}");
        let refused = turn().await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS, "{path}");
        let seconds: u64 = refused.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((1..=60).contains(&seconds), "{path}: {seconds}");
        let recorded = h
            .state
            .monitor_store
            .list(0, 50, None)
            .events
            .iter()
            .filter_map(|event| h.state.monitor_store.get(&event.id))
            .find_map(|event| match event.data {
                lr_monitor::MonitorEventData::RateLimitEvent {
                    retry_after_secs, ..
                } => Some(retry_after_secs),
                _ => None,
            });
        assert_eq!(recorded, Some(Some(seconds)), "{path}");
    }
}

/// Images, embeddings and audio wait for the same approval as a chat: for a
/// model set to Ask, and for a client whose every request is to be asked.
#[tokio::test]
async fn a_model_set_to_ask_raises_a_popup_for_images_embeddings_and_audio() {
    for path in NATIVE {
        for client_wide in [false, true] {
            for allow in [false, true] {
                let case = format!("{path} client_wide={client_wide} allow={allow}");
                let h = harness(false, vec![], |strategy| {
                    if client_wide {
                        strategy.auto_config = Some(ask_auto_config());
                    } else {
                        strategy.model_permissions.global = PermissionState::Ask;
                    }
                })
                .await;
                let request = h.spawn_native(path, MODEL);
                let pending = h.popup().await;
                assert!(pending.is_model_request, "{case}");
                assert!(h.native_calls().is_empty(), "{case}");
                let shown = pending.full_arguments.clone().unwrap();
                assert!(shown.contains("\"Hi\""), "{case}: {shown}");
                assert!(!shown.contains("FILEBYTES"), "{case}: {shown}");
                h.decide(
                    &pending,
                    if allow {
                        FirewallApprovalAction::AllowOnce
                    } else {
                        FirewallApprovalAction::Deny
                    },
                );
                let (status, body) = request.await.unwrap();
                if allow {
                    assert_eq!(status, StatusCode::OK, "{case}: {body}");
                    assert_eq!(h.native_calls().len(), 1, "{case}");
                } else {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
                    assert!(h.native_calls().is_empty(), "{case}");
                    assert_eq!(h.recorded().await.0, lr_monitor::EventStatus::Error);
                }
            }
        }
    }
}

fn ask_auto_config() -> lr_config::AutoModelConfig {
    lr_config::AutoModelConfig {
        permission: PermissionState::Ask,
        prioritized_models: vec![("mock".into(), "test-model".into())],
        ..Default::default()
    }
}

#[tokio::test]
async fn an_allowed_model_raises_no_popup_for_images_embeddings_and_audio() {
    for path in NATIVE {
        let h = harness(false, vec![], |_| {}).await;
        let (status, body) = h.spawn_native(path, MODEL).await.unwrap();
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(h.native_calls().len(), 1, "{path}");
    }
}

/// Auto-routed embeddings and audio wait for the auto-router popup.
#[tokio::test]
async fn auto_routing_set_to_ask_raises_a_popup_for_embeddings_and_audio() {
    for path in [EMBEDDINGS, TRANSCRIPTIONS, SPEECH] {
        let h = harness(false, vec![], |strategy| {
            strategy.auto_config = Some(ask_auto_config());
        })
        .await;
        let request = h.spawn_native(path, "localrouter/auto");
        let pending = h.popup().await;
        assert!(pending.is_auto_router_request, "{path}");
        h.decide(&pending, FirewallApprovalAction::Deny);
        let (status, body) = request.await.unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert!(h.native_calls().is_empty(), "{path}");
    }
}

/// These routes send a request as it came or not at all.
#[tokio::test]
async fn a_request_edited_in_the_popup_is_not_sent_unedited() {
    for path in NATIVE {
        for changed in [false, true] {
            let case = format!("{path} changed={changed}");
            let h = harness(false, vec![], |strategy| {
                strategy.model_permissions.global = PermissionState::Ask;
            })
            .await;
            let request = h.spawn_native(path, MODEL);
            let pending = h.popup().await;
            // The editor sends all fields it offers, those of a chat included.
            let shown = pending.full_arguments.as_deref().unwrap();
            let mut edits: Value = serde_json::from_str(shown).unwrap();
            edits["max_tokens"] = Value::Null;
            edits["messages"] = json!([]);
            if changed {
                edits["model"] = json!("mock/another-model");
            }
            h.state
                .mcp_gateway
                .firewall_manager
                .submit_response(
                    &pending.request_id,
                    FirewallApprovalAction::AllowOnce,
                    Some(edits),
                )
                .unwrap();
            let (status, body) = request.await.unwrap();
            if changed {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {body}");
                assert!(h.native_calls().is_empty(), "{case}");
            } else {
                assert_eq!(status, StatusCode::OK, "{case}: {body}");
            }
        }
    }
}

// ── Prompt compression ─────────────────────────────────────────────────────

/// A client's own setting wins over the default, in both directions.
#[tokio::test]
async fn the_clients_compression_setting_overrides_the_default() {
    let h = harness(false, vec![], |_| {}).await;
    let context = ClientAuthContext {
        client_id: h.client_id.clone(),
    };
    for (default, client, expected) in [
        (false, Some(true), true),
        (true, Some(false), false),
        (true, None, true),
        (false, None, false),
    ] {
        h.state
            .config_manager
            .update(|config| config.prompt_compression.enabled = default)
            .unwrap();
        let mut clients = h.state.client_manager.list_clients();
        clients[0].prompt_compression.enabled = client;
        h.state.client_manager.sync_clients(clients);
        assert_eq!(
            crate::routes::pipeline::compression_enabled_for(&h.state, Some(&context)),
            Some(expected),
            "default={default} client={client:?}"
        );
    }
}

/// The service exists exactly while the default or a client wants it, for
/// the configured model.
#[tokio::test]
async fn the_compression_service_follows_the_settings() {
    let h = harness(false, vec![], |_| {}).await;
    let configure = |default: bool, client: Option<bool>, size: &'static str| {
        h.state
            .config_manager
            .update(|config| {
                config.prompt_compression.enabled = default;
                config.prompt_compression.model_size = size.into();
                config.clients[0].prompt_compression.enabled = client;
            })
            .unwrap();
        h.state.sync_compression_service()
    };
    let service = || h.state.compression_service.read().clone();

    configure(false, None, "bert").await;
    assert!(service().is_none());
    configure(false, Some(true), "bert").await;
    let for_client = service().expect("a client has it on");
    configure(true, Some(false), "bert").await;
    let by_default = service().expect("it is on by default");
    assert!(Arc::ptr_eq(&for_client, &by_default), "kept, model loaded");
    configure(true, None, "xlm-roberta").await;
    assert_eq!(service().unwrap().config().model_size, "xlm-roberta");
    configure(false, None, "xlm-roberta").await;
    assert!(service().is_none());
}

// ── Moderations ────────────────────────────────────────────────────────────

impl Harness {
    async fn moderate(&self, models: Vec<StubModel>) -> (StatusCode, Value) {
        self.state
            .replace_safety_engine(Arc::new(lr_guardrails::SafetyEngine::new(
                models
                    .into_iter()
                    .map(|model| Arc::new(model) as Arc<dyn SafetyModel>)
                    .collect(),
                0.5,
            )));
        let client_id = self.client_id.clone();
        let result = crate::routes::moderations::moderations(
            State(self.state.clone()),
            Extension(AuthContext {
                api_key_id: client_id.clone(),
                credential_scope: None,
                model_selection: None,
            }),
            Some(Extension(ClientAuthContext { client_id })),
            crate::routes::gateway_json::TypedJson(
                serde_json::from_value(json!({"input": "Some text"})).unwrap(),
            ),
        )
        .await;
        let (status, body) = read(result.unwrap_or_else(IntoResponse::into_response)).await;
        (status, serde_json::from_str(&body).unwrap())
    }
}

/// A safety model that fails is no "not flagged": without a flag from
/// another model the request fails, and its admission is given back.
#[tokio::test]
async fn a_failed_safety_model_is_not_an_all_clear() {
    let failing = || StubModel(Err("sk-provider-detail: connection refused"));

    let h = harness(false, vec![], |_| {}).await;
    let (status, body) = h.moderate(vec![failing()]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(!body.to_string().contains("sk-provider-detail"), "{body}");
    assert_eq!(h.recorded().await.0, lr_monitor::EventStatus::Error);
    let in_flight = h.state.rate_limiter.api_key_in_flight(&h.client_id);
    assert_eq!(in_flight.requests, 0);

    let (status, body) = h.moderate(vec![StubModel(Ok(vec![])), failing()]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    let flags = StubModel(Ok(vec![SafetyCategory::Custom("gambling".into())]));
    let (status, body) = h.moderate(vec![failing(), flags]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["results"][0]["flagged"], true, "{body}");
    assert_eq!(body["results"][0]["categories"]["gambling"], true, "{body}");
}
