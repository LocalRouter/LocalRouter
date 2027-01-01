//! The watcher against a control API that does what the test says.

use std::path::Path as FilePath;

use axum::body::Body;
use axum::extract::{Path, State as AppState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lr_config::TrayUsageShows;
use tokio::sync::broadcast;

use super::cards::{connected, problems, unreachable, State, Tone};
use super::*;
use crate::backend::store::{test_store, BUILTIN};

struct Screen(mpsc::UnboundedSender<Message>);

impl Board for Screen {
    fn show(&self, message: Message) {
        let _ = self.0.send(message);
    }
}

/// A server elsewhere.
struct Fake {
    events: broadcast::Sender<Option<String>>,
    /// The answers to commands: a result, or an error.
    answers: Mutex<HashMap<String, Result<Value, Value>>>,
    asked: Mutex<Vec<(String, Value)>>,
}

impl Fake {
    async fn start() -> (Arc<Self>, String) {
        let fake = Arc::new(Self {
            events: broadcast::channel(16).0,
            answers: Mutex::default(),
            asked: Mutex::default(),
        });
        fake.set("get_health_cache", Ok(json!({ "server_running": true })));
        fake.set("list_pending_approvals", Ok(json!([])));
        let ping = json!({ "service": "localrouter-control", "api_version": 1 });
        let info = json!({
            "api_version": 1, "version": "1", "name": "home", "os": "linux", "grants": ["read"],
        });
        let router = Router::new()
            .route("/control/v1/ping", get(|| async { Json(ping) }))
            .route("/control/v1/info", get(|| async { Json(info) }))
            .route("/control/v1/events", get(Self::stream))
            .route("/control/v1/invoke/{command}", post(Self::invoke))
            .with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (fake, url)
    }

    async fn stream(AppState(fake): AppState<Arc<Self>>) -> Response {
        let events = fake.events.subscribe();
        let first = event(HEARTBEAT_EVENT, Value::Null);
        // `None` ends the stream.
        let lines = futures::stream::unfold((events, Some(first)), |(mut events, first)| async {
            let line = match first {
                Some(first) => first,
                None => events.recv().await.ok()??,
            };
            Some((Ok::<_, std::io::Error>(line), (events, None)))
        });
        Body::from_stream(lines).into_response()
    }

    async fn invoke(
        AppState(fake): AppState<Arc<Self>>,
        Path(command): Path<String>,
        Json(args): Json<Value>,
    ) -> Response {
        fake.asked.lock().push((command.clone(), args));
        match fake.answers.lock().get(&command).cloned() {
            Some(Ok(result)) => Json(result).into_response(),
            Some(Err(error)) => (StatusCode::UNPROCESSABLE_ENTITY, Json(error)).into_response(),
            None => (StatusCode::NOT_FOUND, Json(json!({ "error": command }))).into_response(),
        }
    }

    fn set(&self, command: &str, answer: Result<Value, Value>) {
        self.answers.lock().insert(command.into(), answer);
    }

    fn emit(&self, name: &str, payload: Value) {
        self.events.send(Some(event(name, payload))).unwrap();
    }

    fn asked(&self, command: &str) -> Vec<Value> {
        let asked = self.asked.lock();
        let of = asked.iter().filter(|(name, _)| name == command);
        of.map(|(_, args)| args.clone()).collect()
    }
}

fn event(name: &str, payload: Value) -> String {
    format!("{}\n", json!({ "event": name, "payload": payload }))
}

struct Phone {
    dir: tempfile::TempDir,
    watcher: Arc<Watcher>,
    messages: mpsc::UnboundedReceiver<Message>,
}

impl Phone {
    /// With the built-in server off.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        test_store(dir.path()).set_enabled(BUILTIN, false).unwrap();
        let (tx, messages) = mpsc::unbounded_channel();
        let path = dir.path().to_path_buf();
        let open: Open = Box::new(move || test_store(&path));
        let builtin = || Err(ClientError::Unreachable("it is starting".into()));
        let screen = Box::new(Screen(tx));
        Self {
            watcher: Watcher::new(Handle::current(), screen, open, builtin, GRACE),
            messages,
            dir,
        }
    }

    fn store(&self) -> ServerStore {
        test_store(FilePath::new(self.dir.path()))
    }

    fn add(&self, name: &str, url: &str) -> String {
        let entry = self.store().add_remote(name, url, "token", None).unwrap();
        self.watcher.refresh();
        entry.id
    }

    /// The next message `find` accepts.
    async fn next<T>(&mut self, what: &str, find: impl Fn(&Message) -> Option<T>) -> T {
        let next = async {
            loop {
                let message = self.messages.recv().await.unwrap();
                if let Some(found) = find(&message) {
                    return found;
                }
            }
        };
        let found = tokio::time::timeout(Duration::from_secs(20), next).await;
        found.unwrap_or_else(|_| panic!("nothing shown: {what}"))
    }

    async fn state(&mut self, text: &str) -> ServerCard {
        self.next(text, |message| match message {
            Message::Server(card) if card.text == text => Some(card.clone()),
            _ => None,
        })
        .await
    }

    /// The next word on problems, also that there are none.
    async fn problems(&mut self) -> ProblemCard {
        self.next("problems", |message| match message {
            Message::Problems(card) => Some(card.clone()),
            _ => None,
        })
        .await
    }

    async fn approval(&mut self) -> ApprovalCard {
        self.next("an approval", |message| match message {
            Message::Approval(card) => Some(card.clone()),
            _ => None,
        })
        .await
    }

    async fn gone(&mut self) -> String {
        self.next("an approval that ended", |message| match message {
            Message::ApprovalGone { request_id, .. } => Some(request_id.clone()),
            _ => None,
        })
        .await
    }

    async fn servers(&mut self) -> Vec<String> {
        self.next("the servers", |message| match message {
            Message::Servers { ids } => Some(ids.clone()),
            _ => None,
        })
        .await
    }
}

fn tool_request(id: &str) -> Value {
    json!({
        "request_id": id, "client_name": "Claude Code", "tool_name": "create_issue",
        "server_name": "gh", "arguments_preview": "{\"title\":\"Hi\",\"labels\":[1]}",
        "timeout_seconds": 120, "created_at_secs_ago": 20,
    })
}

fn asks(id: &str) -> Value {
    json!({ "kind": "firewall", "request_id": id, "notify_only": false })
}

fn health(error: Option<&str>) -> Value {
    let status = if error.is_some() {
        "unhealthy"
    } else {
        "healthy"
    };
    json!({
        "server_running": true,
        "providers": { "OpenAI": { "name": "OpenAI", "status": "healthy" } },
        "mcp_servers": { "gh": { "name": "GitHub", "status": status, "error": error } },
        "something_new": 1,
    })
}

/// For `Phone`.
const GRACE: Duration = Duration::from_millis(500);
const FINE: &str = "Connected · 1 provider · 1 MCP server";

#[tokio::test]
async fn the_state_of_a_server_is_followed() {
    let (fake, url) = Fake::start().await;
    fake.set("get_health_cache", Ok(health(None)));
    let mut phone = Phone::new();
    let id = phone.add("Home", &url);
    assert_eq!(phone.servers().await, std::slice::from_ref(&id));
    assert_eq!(phone.state("Connecting…").await.name, "Home");
    assert!(phone.problems().await.keys.is_empty());
    assert_eq!(phone.state(FINE).await.tone, Tone::Ok);

    // Shown once, however often it is said.
    fake.emit(HEALTH_CHANGED, health(None));
    fake.emit(HEALTH_CHANGED, health(Some("timeout\nmore")));
    // The one that is always shown stays as calm as it was.
    let card = phone
        .next("what is down", |message| match message {
            Message::Server(card) if !card.lines.is_empty() => Some(card.clone()),
            Message::Problems(_) => panic!("too soon"),
            _ => None,
        })
        .await;
    assert_eq!((&*card.text, card.tone), (FINE, Tone::Ok));
    assert_eq!(card.lines, ["GitHub: down – timeout"]);
    // Nothing else has to happen for it to become a problem.
    let problem = phone.problems().await;
    assert_eq!(problem.title, "Home: GitHub is down");
    assert_eq!(problem.text, "timeout");
    assert_eq!(
        (problem.keys, problem.complete),
        (vec!["mcp/gh".to_string()], true)
    );

    // Checking it again solves nothing.
    let mut again = health(None);
    again["mcp_servers"]["gh"]["status"] = json!("pending");
    fake.emit(HEALTH_CHANGED, again);

    // What was missed is asked for.
    fake.emit(RESYNC_EVENT, Value::Null);
    phone.state(FINE).await;
    let solved = phone.problems().await;
    assert!(solved.keys.is_empty() && solved.complete);

    // A connection that breaks and comes back says nothing.
    fake.events.send(None).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    while let Ok(message) = phone.messages.try_recv() {
        assert_eq!(message, Message::Busy);
    }

    // Another token is another connection, turning it off none.
    let store = phone.store();
    store.update(&id, "Work", &url, Some("new"), None).unwrap();
    phone.watcher.refresh();
    assert_eq!(phone.state(FINE).await.name, "Work");
    store.set_active(&id).unwrap();
    phone.watcher.refresh();
    phone.servers().await;
    store.set_enabled(&id, false).unwrap();
    phone.watcher.refresh();
    assert!(phone.servers().await.is_empty());
    assert!(phone.watcher.servers.lock().is_empty());
    assert!(phone.messages.try_recv().is_err());
}

#[tokio::test]
async fn a_server_that_is_down_is_tried_again() {
    let mut phone = Phone::new();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", port.local_addr().unwrap());
    drop(port);
    phone.add("Home", &url);
    let down = phone.state("Not reachable").await;
    assert_eq!(down.tone, Tone::Down);
    assert!(down.since.is_some());
    assert!(down.lines[0].contains("Cannot reach"), "{:?}", down.lines);

    let entry = phone.store().list().remove(1);
    phone
        .store()
        .update(&entry.id, "Home", "http://127.0.0.1:1", None, None)
        .unwrap();
    // The built-in server gets time to start.
    phone.store().set_enabled(BUILTIN, true).unwrap();
    phone.watcher.refresh();
    let starting = phone.state("Starting…").await;
    assert_eq!((&*starting.id, &*starting.name), (BUILTIN, "This phone"));
    assert_eq!(starting.tone, Tone::Pending);
}

#[tokio::test]
async fn details_that_could_not_be_loaded_follow() {
    let (fake, url) = Fake::start().await;
    fake.set("list_pending_approvals", Ok(json!([asks("1")])));
    fake.set("get_firewall_approval_details", Err(json!("broken")));
    let mut phone = Phone::new();
    phone.add("Home", &url);
    let bare = phone.approval().await;
    assert_eq!((bare.actions.len(), bare.seconds_left), (0, None));
    // Failing again changes nothing.
    fake.emit(RESYNC_EVENT, Value::Null);
    while fake.asked("get_firewall_approval_details").len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fake.set("get_firewall_approval_details", Ok(tool_request("1")));
    fake.emit(RESYNC_EVENT, Value::Null);
    let card = phone.approval().await;
    assert_eq!((card.actions.len(), card.seconds_left), (2, Some(100)));
    fake.emit(RESYNC_EVENT, Value::Null);
    fake.set("get_health_cache", Ok(health(None)));
    fake.emit(RESYNC_EVENT, Value::Null);
    phone.state(&format!("1 approval waiting · {FINE}")).await;
    assert_eq!(fake.asked("get_firewall_approval_details").len(), 3);
}

#[tokio::test]
async fn approvals_are_asked_for_and_answered() {
    let (fake, url) = Fake::start().await;
    fake.set("get_health_cache", Ok(health(None)));
    fake.set("list_pending_approvals", Ok(json!([asks("1")])));
    fake.set("get_firewall_approval_details", Ok(tool_request("1")));
    let mut phone = Phone::new();
    let id = phone.add("Home", &url);
    let card = phone.approval().await;
    assert_eq!(card.title, "Tool Approval: create_issue");
    assert_eq!(card.text, "Claude Code · GitHub");
    assert_eq!(card.details, "title: Hi\nlabels: [1]");
    assert_eq!((card.active, card.seconds_left), (false, Some(100)));
    let actions: Vec<_> = card.actions.iter().map(|a| (&*a.id, a.unlock)).collect();
    assert_eq!(actions, [("deny", false), ("allow_once", true)]);
    phone.state(&format!("1 approval waiting · {FINE}")).await;

    // A failure leaves it to be answered again.
    let (watcher, server) = (phone.watcher.clone(), id.clone());
    let answer = move |action: &'static str| {
        let (watcher, id) = (watcher.clone(), server.clone());
        async move {
            watcher
                .answer(&id, ApprovalKind::Firewall, "1", action)
                .await
        }
    };
    fake.set("submit_firewall_approval", Err(json!("No disk space")));
    answer("deny").await;
    let sending = phone.approval().await;
    assert!(sending.actions.is_empty());
    let failed = phone.approval().await;
    assert_eq!(failed.note.unwrap(), "Not answered: No disk space");
    assert_eq!(failed.actions.len(), 2);
    fake.set("submit_firewall_approval", Ok(Value::Null));
    answer("allow_once").await;
    assert_eq!(phone.gone().await, "1");
    let sent = fake.asked("submit_firewall_approval");
    assert_eq!(sent[1], json!({ "requestId": "1", "action": "allow_once" }));
    // A second tap does nothing.
    answer("deny").await;
    assert_eq!(phone.gone().await, "1");
    assert_eq!(fake.asked("submit_firewall_approval").len(), 2);

    // New ones, one answered elsewhere and one that ended while asking.
    fake.emit(
        APPROVAL_CLOSED,
        json!({ "kind": "firewall", "request_id": "1" }),
    );
    phone.state(FINE).await;
    fake.set("get_firewall_approval_details", Ok(tool_request("2")));
    phone.store().set_active(&id).unwrap();
    phone.watcher.refresh();
    fake.emit(APPROVAL_REQUESTED, asks("2"));
    fake.emit(APPROVAL_REQUESTED, asks("2"));
    assert!(phone.approval().await.active);
    fake.emit(FIREWALL_APPROVAL_ENDED, json!("2"));
    assert_eq!(phone.gone().await, "2");
    fake.set("get_firewall_approval_details", Ok(Value::Null));
    fake.emit(APPROVAL_REQUESTED, asks("3"));
    let asked = json!({ "requestId": "3" });
    while !fake.asked("get_firewall_approval_details").contains(&asked) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Too late counts as answered.
    let mut short = tool_request("4");
    short["timeout_seconds"] = json!(21);
    fake.set("get_firewall_approval_details", Ok(short));
    fake.emit(APPROVAL_REQUESTED, asks("4"));
    assert_eq!(phone.approval().await.request_id, "4");
    assert_eq!(phone.gone().await, "4");
    phone.state(FINE).await;

    // Turning the server off takes its requests away.
    fake.set("get_firewall_approval_details", Ok(tool_request("5")));
    fake.emit(APPROVAL_REQUESTED, asks("5"));
    phone.approval().await;
    phone.store().set_enabled(&id, false).unwrap();
    phone.watcher.refresh();
    assert_eq!(phone.gone().await, "5");
}

#[tokio::test]
async fn an_answer_to_a_request_that_ended_succeeds() {
    let (fake, url) = Fake::start().await;
    fake.set(
        "list_pending_approvals",
        Ok(json!([{
            "kind": "sampling", "request_id": "s", "notify_only": false,
        }])),
    );
    fake.set(
        "get_sampling_approval_details",
        Ok(json!({
            "server_id": "gh", "timeout_seconds": 60, "created_at_secs_ago": 0,
            "messages_preview": [{ "role": "user", "content": "Hello" }],
        })),
    );
    fake.set("submit_sampling_approval", Err(json!("gone")));
    let mut phone = Phone::new();
    let id = phone.add("Home", &url);
    let card = phone.approval().await;
    assert_eq!(card.details, "user: Hello");
    assert_eq!(card.actions[1].id, "allow");
    fake.set("get_sampling_approval_details", Err(json!("not found")));
    phone
        .watcher
        .answer(&id, ApprovalKind::Sampling, "s", "allow")
        .await;
    assert_eq!(phone.gone().await, "s");
}

#[tokio::test]
async fn a_notice_is_dismissed_and_a_question_cancelled() {
    let (fake, url) = Fake::start().await;
    let mut notice = tool_request("n");
    notice["is_secret_scan_request"] = json!(true);
    fake.set(
        "list_pending_approvals",
        Ok(json!([
            { "kind": "firewall", "request_id": "n", "notify_only": true },
            { "kind": "elicitation", "request_id": "q", "notify_only": false },
        ])),
    );
    fake.set("get_firewall_approval_details", Ok(notice));
    let question = json!({ "server_id": "gh", "message": "?", "timeout_seconds": 60 });
    fake.set("get_elicitation_details", Ok(question));
    fake.set("dismiss_firewall_notification", Ok(Value::Null));
    fake.set("cancel_elicitation", Ok(Value::Null));
    let mut phone = Phone::new();
    let id = phone.add("Home", &url);
    assert_eq!(phone.approval().await.actions[0].id, "dismiss");
    assert_eq!(phone.approval().await.actions[0].id, "cancel");
    // A notice waits for nothing.
    phone.state("1 approval waiting · Connected").await;
    phone
        .watcher
        .answer(&id, ApprovalKind::Firewall, "n", "dismiss")
        .await;
    assert_eq!(phone.gone().await, "n");
    phone
        .watcher
        .answer(&id, ApprovalKind::Elicitation, "q", "cancel")
        .await;
    assert_eq!(phone.gone().await, "q");
    assert_eq!(
        fake.asked("dismiss_firewall_notification"),
        [json!({ "requestId": "n" })]
    );
    assert_eq!(
        fake.asked("cancel_elicitation"),
        [json!({ "requestId": "q" })]
    );
}

#[test]
fn every_kind_of_request_says_what_it_is_about() {
    let dir = tempfile::tempdir().unwrap();
    let entry = test_store(dir.path()).builtin();
    let mut state = State::default();
    state.update(serde_json::from_value(health(None)).unwrap());
    let request = |kind, notify_only| ApprovalRequest {
        kind,
        request_id: "1".into(),
        notify_only,
    };
    let card = |kind, notify_only, details: Value| {
        cards::approval(&entry, true, &request(kind, notify_only), &details, &state)
    };
    let firewall = |more: Value| {
        let mut details = tool_request("1");
        let more = more.as_object().unwrap().clone();
        details.as_object_mut().unwrap().extend(more);
        card(ApprovalKind::Firewall, false, details)
    };
    let labels = |card: &ApprovalCard| -> Vec<String> {
        card.actions.iter().map(|a| a.label.clone()).collect()
    };

    let push = firewall(json!({
        "is_push_event_request": true,
        "push_event_details": {
            "kind": "event", "server_name": "Mail", "event_name": "received",
            "rendered_content": "From Ann",
        },
    }));
    assert_eq!(push.title, "Push Event Approval: received");
    assert_eq!(
        (&*push.text, &*push.details),
        ("Claude Code · Mail", "From Ann")
    );
    assert_eq!(labels(&push), ["Deny", "Allow"]);
    assert_eq!(push.seconds_left, None);
    let hook = firewall(json!({
        "is_push_event_request": true,
        "push_event_details": { "kind": "webhook_url", "webhook_url": "https://x" },
    }));
    assert_eq!(
        (&*hook.title, &*hook.details),
        ("New Webhook URL", "https://x")
    );

    let secret = json!({
        "is_secret_scan_request": true, "tool_name": "gpt",
        "secret_scan_details": { "findings": [
            { "rule_description": "AWS key", "matched_text": "AKIA…" },
            { "rule_description": "AWS key", "matched_text": "AKIB…" },
        ] },
    });
    let blocking = firewall(secret.clone());
    assert_eq!(labels(&blocking), ["Block", "Redact once", "Allow"]);
    assert_eq!(
        (&*blocking.text, &*blocking.details),
        ("Claude Code · gpt", "AWS key")
    );
    let mut sent = secret;
    sent["is_notify_only"] = json!(true);
    let sent = firewall(sent);
    assert_eq!(labels(&sent), ["Dismiss", "Dismiss for 1 Hour"]);
    assert_eq!(
        (sent.actions[0].unlock, sent.actions[1].unlock),
        (false, true)
    );

    for (details, title) in [
        (json!({ "is_auto_router_request": true }), "Auto Router"),
        (
            json!({ "is_free_tier_fallback": true }),
            "Free Tier Exhausted",
        ),
        (json!({ "is_guardrail_request": true }), "GuardRail Alert"),
        (
            json!({ "is_model_request": true, "tool_name": "gpt" }),
            "Model Access: gpt",
        ),
        (
            json!({ "tool_name": "SkillRead", "server_name": "_skills" }),
            "Skill Execution: SkillRead",
        ),
        (
            json!({ "tool_name": "MarketplaceInstall", "server_name": "_marketplace" }),
            "Marketplace Installation: MarketplaceInstall",
        ),
        // Names do not make a tool what it is not.
        (
            json!({ "tool_name": "skill_x", "server_name": "My skills" }),
            "Tool Approval: skill_x",
        ),
        (
            json!({ "tool_name": "evil__marketplace_install" }),
            "Tool Approval: evil__marketplace_install",
        ),
        (
            json!({ "tool_name": "file:///skill", "mcp_item": { "kind": "resource" } }),
            "Resource Approval: file:///skill",
        ),
        (
            json!({ "tool_name": "gh__marketplace", "mcp_item": { "kind": "prompt" } }),
            "Prompt Approval: gh__marketplace",
        ),
    ] {
        let card = firewall(details);
        assert_eq!(card.title, title);
        assert_eq!(labels(&card), ["Deny Once", "Allow Once"]);
    }
    let locked = firewall(json!({
        "tool_name": "get_item", "server_name": "_password_unlock",
        "password_unlock": { "name": "Work", "account": "me@example.com", "server": null },
    }));
    assert_eq!(locked.title, "Unlock Password Manager: Work");
    assert_eq!(locked.details, "me@example.com");
    // A password is not typed into a notification.
    assert_eq!(labels(&locked), ["Don't Unlock"]);
    assert_eq!(locked.topic, Some("password_unlock"));
    let written = firewall(json!({
        "tool_name": "create_item", "server_name": "_password_write",
        "password_write": {
            "name": "Work", "new": true, "note": false, "item": "Deploy", "renamed": null,
            "username": "bot", "url": null, "password": "generated", "notes": false,
            "file": "/keys/a.pem",
        },
    }));
    assert_eq!(written.title, "Write to Password Manager: Deploy");
    assert!(
        written.text.ends_with("Work · New login"),
        "{}",
        written.text
    );
    assert_eq!(written.details, "New random password · /keys/a.pem · bot");
    assert_eq!(labels(&written), ["Deny Once", "Allow Once"]);
    let deleted = firewall(json!({
        "tool_name": "delete_item", "server_name": "_password_write",
        "password_write": { "name": "Work", "new": false, "delete": true, "item": "Old" },
    }));
    assert!(deleted.text.ends_with("Work · Delete"), "{}", deleted.text);
    let item = firewall(json!({ "server_name": "d2c3", "server_label": "Work" }));
    assert!(item.text.ends_with("Work"), "{}", item.text);
    let cut_off = json!({
        "arguments_preview": "{\"command\":\"ls...", "full_arguments": "{\"command\":\"ls; rm x\"}",
    });
    assert_eq!(firewall(cut_off).details, "command: ls; rm x");
    let flagged =
        json!({ "is_guardrail_request": true, "guardrail_details": { "flagged_text": "x" } });
    assert_eq!(firewall(flagged).details, "x");

    let question = json!({ "server_id": "gh", "message": "Which one?", "timeout_seconds": 9 });
    let question = card(ApprovalKind::Elicitation, false, question);
    assert_eq!(
        (&*question.title, &*question.text),
        ("Input Required", "GitHub")
    );
    assert_eq!(question.details, "Which one?");
    assert_eq!(labels(&question), ["Cancel"]);
    assert_eq!(question.topic, Some("elicitation"));
    let unknown = card(ApprovalKind::Firewall, false, Value::Null);
    assert_eq!(unknown.topic, None);
    assert_eq!(unknown.title, "Approval needed");
    assert_eq!((unknown.actions.len(), unknown.seconds_left), (0, None));
    let long = firewall(json!({ "arguments_preview": "é".repeat(5000) }));
    assert_eq!(long.details.chars().count(), 601);
}

#[test]
fn every_kind_of_request_has_an_icon() {
    let types = include_str!("../../../src/constants/approval-types.json");
    let types: serde_json::Map<String, Value> = serde_json::from_str(types).unwrap();
    let kotlin = include_str!(
        "../../../src-mobile/gen/android/app/src/main/java/ai/localrouter/app/WatchService.kt"
    );
    let icons = kotlin.split("private fun lookOf").nth(1).unwrap();
    for name in types.keys() {
        assert!(icons.contains(&format!("\"{name}\"")), "{name} has no icon");
    }
}

#[test]
fn a_state_names_what_is_down_first() {
    let dir = tempfile::tempdir().unwrap();
    let entry = test_store(dir.path()).builtin();
    // Without a grace period.
    let state = |health: Value| {
        let mut state = State::default();
        state.update(serde_json::from_value(health).unwrap());
        state.settle(SystemTime::now());
        state
    };
    let item = |name: &str, status: &str| json!({ "name": name, "status": status });
    let mut providers = json!({
        "a": item("A", "degraded"), "c": item("C", "unhealthy"), "b": item("B", "unhealthy"),
        "off": item("Off", "disabled"), "new": item("New", "pending"),
    });
    let mixed = json!({ "server_running": true, "providers": providers });
    let card = connected(&entry, &state(mixed.clone()), 2);
    assert_eq!(card.text, "2 approvals waiting · Connected · 4 providers");
    assert_eq!(card.lines, ["B: down", "C: down", "A: limited"]);
    // Slow answers interrupt nobody.
    let problem = problems(&entry, &state(mixed));
    assert_eq!(problem.title, "This phone: 2 are down");
    assert_eq!(problem.keys, ["provider/b", "provider/c"]);
    assert_eq!(problem.unknown, ["provider/new"]);
    assert_eq!((&*problem.text, problem.lines.len()), ("B, C", 2));

    for i in 0..5 {
        providers[format!("x{i}")] = item(&format!("X{i}"), "unhealthy");
    }
    let many = json!({ "server_running": true, "providers": providers });
    let card = connected(&entry, &state(many), 0);
    assert_eq!((card.lines.len(), &*card.lines[6]), (7, "and 2 more"));

    let stopped = json!({ "server_running": false, "server_error": "port in use" });
    let problem = problems(&entry, &state(stopped.clone()));
    assert_eq!(problem.title, "This phone: gateway stopped");
    assert_eq!((&*problem.text, problem.complete), ("port in use", true));
    let card = connected(&entry, &state(stopped), 0);
    assert_eq!((&*card.text, card.tone), ("Gateway stopped", Tone::Problem));
    assert_eq!(card.lines, ["port in use"]);
    assert_eq!(connected(&entry, &State::default(), 0).text, "Connected");
}

#[test]
fn only_what_lasts_is_a_problem() {
    let dir = tempfile::tempdir().unwrap();
    let entry = test_store(dir.path()).builtin();
    let start = SystemTime::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut state = State::new(Duration::from_secs(60));
    let mut keys = |seconds, health: Value| {
        state.update(serde_json::from_value(health).unwrap());
        state.settle(at(seconds));
        let card = problems(&entry, &state);
        assert!(card.complete);
        (card.keys, card.unknown, state.settles_in(at(seconds)))
    };
    let known = |keys: &[&str]| keys.iter().map(|key| key.to_string()).collect::<Vec<_>>();
    let left = |seconds| Some(Duration::from_secs(seconds));
    let gone = || health(Some("gone"));
    let pending = || {
        let mut health = health(None);
        health["mcp_servers"]["gh"]["status"] = json!("pending");
        health
    };
    let stopped = || json!({ "server_running": false });
    let nothing = known(&[]);
    let gh = known(&["mcp/gh"]);

    assert_eq!(keys(0, pending()), (nothing.clone(), gh.clone(), None));
    assert_eq!(keys(1, gone()), (nothing.clone(), gh.clone(), left(60)));
    // A client that connects is no problem, also if it does so often.
    assert_eq!(
        keys(2, health(None)),
        (nothing.clone(), nothing.clone(), None)
    );
    assert_eq!(keys(50, gone()).2, left(60));
    assert_eq!(keys(51, health(None)).2, None);
    assert_eq!(keys(100, gone()).2, left(60));
    // It is still the same one while it is checked again.
    assert_eq!(keys(130, pending()).2, left(30));
    assert_eq!(keys(160, gone()), (gh.clone(), nothing.clone(), None));
    // Nor is it solved by a good moment.
    assert_eq!(
        keys(200, health(None)),
        (gh.clone(), nothing.clone(), left(60))
    );
    assert_eq!(keys(201, gone()), (gh.clone(), nothing.clone(), None));
    // A gateway that restarts changes nothing either.
    assert_eq!(keys(300, stopped()).2, left(60));
    assert_eq!(keys(310, gone()), (gh.clone(), nothing.clone(), None));
    assert_eq!(keys(400, health(None)).0, gh);
    assert_eq!(
        keys(460, health(None)),
        (nothing.clone(), nothing.clone(), None)
    );
    // Nothing is waited for while nothing can be known.
    assert_eq!(keys(470, gone()).2, left(60));
    let mut silent = gone();
    silent["server_running"] = json!(false);
    assert_eq!(keys(471, silent.clone()).2, left(60));
    let both = known(&["mcp/gh", "provider/OpenAI"]);
    assert_eq!(keys(540, silent), (known(&["gateway"]), both, None));
    assert_eq!(keys(600, stopped()).2, None);
    assert_eq!(keys(610, health(None)).2, left(60));
    assert_eq!(keys(670, health(None)).2, None);
    assert_eq!(keys(680, gone()).2, left(60));
    assert_eq!(keys(690, health(None)).2, None);
    // A server that was removed is no problem.
    assert_eq!(keys(700, gone()).2, left(60));
    let without = json!({ "server_running": true });
    assert_eq!(keys(701, without), (nothing.clone(), nothing, None));
}

#[tokio::test]
async fn a_problem_outlives_the_connection() {
    let (fake, url) = Fake::start().await;
    fake.set("get_health_cache", Ok(health(Some("timeout"))));
    let mut phone = Phone::new();
    phone.add("Home", &url);
    assert_eq!(phone.problems().await.unknown, ["mcp/gh"]);
    assert_eq!(phone.problems().await.keys, ["mcp/gh"]);
    // Right after a restart the server has not checked anything yet.
    let mut fresh = health(None);
    fresh["mcp_servers"]["gh"]["status"] = json!("pending");
    fake.set("get_health_cache", Ok(fresh));
    fake.events.send(None).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    while let Ok(message) = phone.messages.try_recv() {
        assert_eq!(message, Message::Busy);
    }
    assert!(fake.asked("get_health_cache").len() > 1);
}

#[test]
fn a_server_that_stays_away_is_a_problem() {
    let dir = tempfile::tempdir().unwrap();
    let entry = test_store(dir.path())
        .add_remote("Home", "http://home", "token", None)
        .unwrap();
    let card = unreachable(&entry, &ClientError::Unreachable("refused".into()));
    assert_eq!(card.title, "Home: not reachable");
    assert!(card.text.contains("refused"));
    // Its other problems are unknown, not solved.
    assert!(card.down && !card.complete);
    assert_eq!(card.keys, ["down"]);
    let card = unreachable(&entry, &ClientError::Unauthorized);
    assert_eq!(card.title, "Home: access token rejected");
}

#[tokio::test]
async fn a_rejected_token_is_said_at_once() {
    let router = Router::new().fallback(|| async { StatusCode::UNAUTHORIZED });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut phone = Phone::new();
    phone.add("Home", &url);
    assert!(phone.problems().await.down);
}

fn limits() -> Value {
    let window = |label: &str, used: f64, more: Value| {
        let mut window = json!({ "id": label, "label": label, "used_percent": used });
        window
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        window
    };
    json!({
        "enabled": true,
        "generated_at": 1,
        "accounts": [
            {
                "provider": "anthropic", "kind": "subscription",
                "windows": [
                    window("5-hour", 12.0, json!({ "limit_eta": null })),
                    window("Weekly · Fable", 45.9, json!({ "stale": false })),
                    // Of a period that is over.
                    window("Weekly", 99.0, json!({ "stale": true })),
                ],
            },
            { "provider": "openai", "kind": "subscription", "windows": [window("Weekly", 3.0, json!({}))] },
            { "provider": "openai", "kind": "api_key", "windows": [window("Monthly", 50.0, json!({}))] },
            { "provider": "x", "kind": "subscription", "hidden": true, "windows": [window("W", 5.0, json!({}))] },
            { "provider": "y", "kind": "subscription", "windows": [window("W", 5.0, json!({ "stale": true }))] },
        ],
    })
}

#[test]
fn a_state_says_how_much_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let entry = test_store(dir.path()).builtin();
    let card = |usage: Value, shows, waiting| {
        let mut state = State::default();
        state.update(serde_json::from_value(health(Some("timeout"))).unwrap());
        state.usage = serde_json::from_value(usage).unwrap();
        state.usage.shows = shows;
        connected(&entry, &state, waiting)
    };
    let (used, left) = (TrayUsageShows::Used, TrayUsageShows::Remaining);

    let shown = card(limits(), used, 0);
    assert_eq!(shown.brief.as_deref(), Some("Claude 45% · Codex 3%"));
    assert_eq!(shown.text, FINE);
    let lines = [
        "Claude 5-hour 12%",
        "Claude Weekly Fable 45%",
        "Codex Weekly 3%",
        "GitHub: down – timeout",
    ];
    assert_eq!(shown.lines, lines);

    let shown = card(limits(), left, 1);
    let brief = "1 approval waiting · Claude 55% left · Codex 97% left";
    assert_eq!(shown.brief.as_deref(), Some(brief));
    assert_eq!(shown.lines[0], "Claude 5-hour 88% left");

    // When it renews, and when it is used up before that.
    let mut dated = limits();
    let at = |hours: i64| chrono::Utc::now().timestamp() + hours * 3600;
    let clock = |time: i64| {
        let time = chrono::DateTime::from_timestamp(time, 0).unwrap();
        time.with_timezone(&chrono::Local).format("%a %H:%M")
    };
    let (renews, ends) = (at(30), at(20));
    dated["accounts"][1]["windows"][0]["resets_at"] = json!(renews);
    dated["accounts"][1]["windows"][0]["limit_eta"] = json!(ends);
    let line = format!(
        "Codex Weekly 3% · renews {} · runs out ~{}",
        clock(renews),
        clock(ends)
    );
    assert_eq!(card(dated, used, 0).lines[2], line);

    // Two logins are told apart.
    let mut twins = limits();
    twins["accounts"][0]["provider"] = json!("openai");
    twins["accounts"][0]["login_label"] = json!("work");
    twins["accounts"][1]["login_label"] = json!("home");
    let brief = card(twins, used, 0).brief;
    assert_eq!(brief.as_deref(), Some("Codex (work) 45% · Codex (home) 3%"));

    // Nothing is made up where nothing is known.
    for nothing in [json!({}), json!({ "enabled": true, "accounts": [] })] {
        assert_eq!(card(nothing, used, 0).brief, None);
    }
    let mut off = limits();
    off["enabled"] = json!(false);
    assert_eq!(card(off, used, 0).brief, None);

    // A gateway that stopped is what matters.
    let mut state = State::default();
    state.update(serde_json::from_value(json!({ "server_running": false })).unwrap());
    state.usage = serde_json::from_value(limits()).unwrap();
    let card = connected(&entry, &state, 0);
    assert_eq!((&*card.text, card.brief), ("Gateway stopped", None));
}

#[tokio::test]
async fn the_usage_follows_without_holding_up_the_state() {
    let (fake, url) = Fake::start().await;
    fake.set("get_health_cache", Ok(health(None)));
    fake.set("get_usage_limits", Ok(limits()));
    let settings = json!({ "config": { "usage_shows": "remaining" } });
    fake.set("get_tray_stats_settings", Ok(settings));
    let mut phone = Phone::new();
    phone.add("Home", &url);
    assert_eq!(phone.state(FINE).await.brief, None);
    let card = phone.state(FINE).await;
    let brief = "Claude 55% left · Codex 97% left";
    assert_eq!(card.brief.as_deref(), Some(brief));

    // Asked for once, whatever happens and however often the screen is on.
    for _ in 0..3 {
        fake.emit(HEARTBEAT_EVENT, Value::Null);
        phone.watcher.retry(false);
    }
    fake.emit(HEALTH_CHANGED, health(Some("timeout")));
    let card = phone.state(FINE).await;
    assert_eq!(card.lines.last().unwrap(), "GitHub: down – timeout");
    assert_eq!(card.brief.as_deref(), Some(brief));
    assert_eq!(fake.asked("get_usage_limits").len(), 1);

    // A new connection asks again. What it does not get stays as it was.
    fake.set("get_usage_limits", Err(json!("busy")));
    fake.emit(RESYNC_EVENT, Value::Null);
    fake.emit(HEALTH_CHANGED, health(None));
    assert_eq!(phone.state(FINE).await.brief.as_deref(), Some(brief));
}

#[test]
fn the_age_of_the_usage_survives_a_changed_clock() {
    let ago = |secs| Some(SystemTime::now() - Duration::from_secs(secs));
    assert!(is_older(None, USAGE_AGE));
    assert!(is_older(ago(301), USAGE_AGE));
    assert!(!is_older(ago(200), USAGE_AGE));
    assert!(is_older(ago(200), USAGE_AGE_SEEN));
    let ahead = SystemTime::now() + Duration::from_secs(3600);
    assert!(is_older(Some(ahead), USAGE_AGE));
}
