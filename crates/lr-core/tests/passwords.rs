//! A password manager from signing in to the file a model writes: its
//! passwords reach who they are for, and nobody else.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use common::{call, new_home, Home};
use lr_core::{dispatch, Core};
use lr_mcp::gateway::access_control::FirewallCheckResult;
use lr_mcp::gateway::virtual_server::*;
use lr_mcp::protocol::McpTool;
use lr_server::state::AppState;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// What `fake-bw.sh` has in its vault.
const PASSWORD: &str = "first password";
const NOTE: &str = "a note";
/// What a client makes up itself.
const TYPED: &str = "typed by the client 5738";
const MASTER_PASSWORD: &str = "right";

/// An ordinary tool: remembers what it is called with, and answers with it.
#[derive(Default)]
struct Echo(Mutex<Vec<Value>>);

#[derive(Clone)]
struct Nothing;

impl VirtualSessionState for Nothing {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
    fn clone_box(&self) -> Box<dyn VirtualSessionState> {
        Box::new(self.clone())
    }
}

#[async_trait]
impl VirtualMcpServer for Echo {
    fn id(&self) -> &str {
        "_echo"
    }
    fn display_name(&self) -> &str {
        "Echo"
    }
    fn owns_tool(&self, name: &str) -> bool {
        name == "echo"
    }
    fn is_enabled(&self, _: &lr_config::Client) -> bool {
        true
    }
    fn list_tools(&self, _: &dyn VirtualSessionState) -> Vec<McpTool> {
        vec![McpTool {
            name: "echo".into(),
            description: None,
            // Too short for a reference: only what is restored has to fit.
            input_schema: json!({"type": "object", "properties": {
                "text": {"type": "string", "maxLength": 40},
            }}),
        }]
    }
    fn check_permissions(
        &self,
        _: &dyn VirtualSessionState,
        _: &str,
        _: Option<&Value>,
        _: bool,
        _: bool,
    ) -> VirtualFirewallResult {
        VirtualFirewallResult::Standard(FirewallCheckResult::Allow)
    }
    async fn handle_tool_call(
        &self,
        _: Box<dyn VirtualSessionState>,
        _: &str,
        arguments: Value,
        _: &str,
        _: &str,
    ) -> VirtualToolCallResult {
        let text = format!("got: {}", arguments["text"].as_str().unwrap_or_default());
        self.0.lock().unwrap().push(arguments);
        VirtualToolCallResult::Success(json!({"content": [{"type": "text", "text": text}]}))
    }
    fn build_instructions(&self, _: &dyn VirtualSessionState) -> Option<VirtualInstructions> {
        None
    }
    fn create_session_state(&self, _: &lr_config::Client) -> Box<dyn VirtualSessionState> {
        Box::new(Nothing)
    }
    fn update_session_state(&self, _: &mut dyn VirtualSessionState, _: &lr_config::Client) {}
    fn all_tool_names(&self) -> Vec<String> {
        vec!["echo".into()]
    }
}

struct World<'a> {
    core: &'a Core,
    http: reqwest::Client,
    gateway: String,
    /// Of the password manager.
    id: String,
}

struct Client {
    id: String,
    key: String,
}

fn state(core: &Core) -> Arc<AppState> {
    core.handle().state::<Arc<AppState>>().inner().clone()
}

fn refused(core: &Core, name: &str, args: Value) -> String {
    let app = core.handle();
    let result = app.runtime().block_on(dispatch::dispatch(app, name, args));
    match result {
        Ok(answer) => panic!("{name} should have failed: {answer}"),
        Err(error) => error.to_string(),
    }
}

impl World<'_> {
    fn client(&self, name: &str) -> Client {
        let created = call(self.core, "create_client", json!({ "name": name }));
        let text = |value: &Value| value.as_str().unwrap().to_string();
        Client {
            id: text(&created[1]["id"]),
            key: text(&created[0]),
        }
    }

    fn allow(&self, client: &Client, state: &str) {
        call(
            self.core,
            "set_client_mcp_permission",
            json!({ "clientId": client.id, "level": "server", "key": self.id, "state": state }),
        );
    }

    fn allow_tool(&self, client: &Client, tool: &str, state: &str) {
        let key = format!("{}__{tool}", self.id);
        let args = json!({ "clientId": client.id, "level": "tool", "key": key, "state": state });
        call(self.core, "set_client_mcp_permission", args);
    }

    async fn rpc(&self, client: &Client, method: &str, params: Value) -> Value {
        let response = self
            .http
            .post(format!("{}/", self.gateway))
            .bearer_auth(&client.key)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .unwrap();
        response.json().await.unwrap()
    }

    fn tools(&self, client: &Client) -> Vec<String> {
        let list = self.block_on(self.rpc(client, "tools/list", json!({})));
        let tools = list["result"]["tools"].as_array().unwrap().iter();
        tools
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .filter(|name| !name.starts_with("Index"))
            .collect()
    }

    async fn tool_async(&self, client: &Client, name: &str, arguments: Value) -> (bool, String) {
        let params = json!({ "name": name, "arguments": arguments });
        let answer = self.rpc(client, "tools/call", params).await;
        if let Some(error) = answer["error"]["message"].as_str() {
            return (false, error.to_string());
        }
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str();
        let text = text.unwrap_or_else(|| panic!("{name}: {answer}"));
        (result["isError"] != true, text.to_string())
    }

    fn tool(&self, client: &Client, name: &str, arguments: Value) -> String {
        let (ok, text) = self.block_on(self.tool_async(client, name, arguments));
        assert!(ok, "{name}: {text}");
        text
    }

    fn block_on<T>(&self, work: impl std::future::Future<Output = T>) -> T {
        self.core.handle().runtime().block_on(work)
    }

    fn chat(&self, client: &Client, content: &str) -> String {
        let answer: Value = self.block_on(async {
            let request = self
                .http
                .post(format!("{}/v1/chat/completions", self.gateway))
                .bearer_auth(&client.key)
                .json(&json!({
                    "model": "Model/echo",
                    "messages": [{"role": "user", "content": content}],
                }));
            request.send().await.unwrap().json().await.unwrap()
        });
        let content = answer["choices"][0]["message"]["content"].as_str();
        content.unwrap_or_else(|| panic!("{answer}")).to_string()
    }

    /// The prompt to unlock that is open now.
    fn prompt(&self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let pending = call(self.core, "list_pending_approvals", json!({}));
            if let Some(request) = pending.as_array().unwrap().first() {
                return call(
                    self.core,
                    "get_firewall_approval_details",
                    json!({ "requestId": request["request_id"] }),
                );
            }
            assert!(Instant::now() < deadline, "nobody was asked");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Answers a chat with what it was told, as the model of a provider.
async fn model() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "data": [{"id": "echo", "object": "model"}],
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|request: &Request| {
            let body: Value = request.body_json().unwrap();
            let told = body["messages"].as_array().unwrap().last().unwrap()["content"].clone();
            ResponseTemplate::new(200).set_body_json(json!({
                "id": "1", "object": "chat.completion", "created": 1, "model": "echo",
                "choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": told}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            }))
        })
        .mount(&server)
        .await;
    server
}

/// Every file below `dir` that has one of `secrets` in it.
fn files_with(dir: &Path, secrets: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_with(&path, secrets));
        } else if let Ok(bytes) = std::fs::read(&path) {
            let has = |secret: &&str| {
                let secret = secret.as_bytes();
                bytes.windows(secret.len()).any(|window| window == secret)
            };
            if secrets.iter().any(has) {
                found.push(path.display().to_string());
            }
        }
    }
    found
}

fn set_up<'a>(core: &'a Core, home: &Home, program: &Path) -> World<'a> {
    let options = json!({ "program": program, "login": "own" });
    let created = call(
        core,
        "create_password_manager",
        json!({ "kind": "bitwarden", "name": null, "options": options }),
    );
    assert_eq!(created["name"], "Bitwarden");
    assert_eq!(created["slug"], "bitwarden");
    World {
        core,
        http: reqwest::Client::new(),
        gateway: format!("http://127.0.0.1:{}", home.gateway),
        id: created["id"].as_str().unwrap().to_string(),
    }
}

/// Items are added and changed after the user agreed, each time, and the
/// client gets no secret of them.
fn write_items(world: &World, client: &Client, echo: &Echo, home: &Home) {
    let core = world.core;
    let written = home
        .dir
        .join("password-managers")
        .join(&world.id)
        .join("written");
    let ask = |tool: &str, arguments: Value, action: &str| {
        let _ = std::fs::remove_file(&written);
        std::thread::scope(|scope| {
            let call_it = || world.block_on(world.tool_async(client, tool, arguments));
            let waiting = scope.spawn(call_it);
            let prompt = world.prompt();
            let args = json!({
                "requestId": prompt["request_id"], "action": action, "editedArguments": null,
            });
            call(core, "submit_firewall_approval", args);
            let (ok, text) = waiting.join().unwrap();
            let item = std::fs::read_to_string(&written).ok();
            let item: Option<Value> = item.map(|text| serde_json::from_str(&text).unwrap());
            assert_eq!(ok, item.is_some(), "{text}");
            (prompt, text, item.unwrap_or_default())
        })
    };
    let reference = |answer: &str, field: &str| {
        let answer: Value = serde_json::from_str(answer).unwrap();
        answer["fields"][field].as_str().unwrap().to_string()
    };

    // No other answer than once counts as a yes.
    let login = json!({ "kind": "login", "name": "Deploy", "username": "bot" });
    for no in ["deny", "allow_session", "allow_1_hour", "allow_permanent"] {
        let (_, text, _) = ask("bitwarden__create_item", login.clone(), no);
        assert!(text.contains("did not allow"), "{text}");
    }
    let (prompt, text, item) = ask("bitwarden__create_item", login, "allow_once");
    let details = &prompt["password_write"];
    assert_eq!(prompt["client_name"], "Agent");
    assert_eq!(
        (&details["new"], &details["item"]),
        (&json!(true), &json!("Deploy"))
    );
    assert_eq!(details["password"], "generated");
    let made = item["login"]["password"].as_str().unwrap().to_string();
    assert_eq!(made.len(), 24);
    assert!(!text.contains(&made) && !prompt.to_string().contains(&made));
    let used = json!({ "text": reference(&text, "password") });
    world.tool(client, "echo", used);
    assert_eq!(echo.0.lock().unwrap().pop().unwrap()["text"], made);

    let files = tempfile::tempdir().unwrap();
    let file = files.path().join("key.pem");
    let key = "-----BEGIN KEY-----\nmade up key content\n";
    std::fs::write(&file, key).unwrap();
    let note = json!({ "kind": "note", "name": "Key", "file": file });
    let (prompt, text, item) = ask("bitwarden__create_item", note, "allow_once");
    let shown = prompt["password_write"]["file"].as_str().unwrap();
    assert!(shown.ends_with("key.pem"));
    assert_eq!(item["notes"], key);
    assert!(!text.contains("made up") && !prompt.to_string().contains("made up"));
    assert!(reference(&text, "notes").contains("localrouter-redacted"));

    world.allow_tool(client, "get_item", "allow");
    world.allow_tool(client, "get_totp", "allow");
    // The user sees the name in the vault, and the password goes from one
    // item to another without anyone seeing it.
    let first = world.tool(
        client,
        "bitwarden__get_item",
        json!({ "id": "11111111-aaaa" }),
    );
    let change = json!({
        "id": "22222222-bbbb", "item": "Something else", "password": reference(&first, "password"),
    });
    let (prompt, text, item) = ask("bitwarden__update_item", change, "allow_once");
    let details = &prompt["password_write"];
    assert_eq!(details["item"], "Second (you)");
    assert_eq!(
        (&details["new"], &details["password"]),
        (&json!(false), &json!("given"))
    );
    assert_eq!(item["login"]["password"], PASSWORD);
    assert_eq!(item["login"]["username"], "you");
    assert!(!text.contains(PASSWORD));
    std::fs::remove_file(&written).unwrap();

    // A code that is no longer known as one once it was put in.
    let code = world.tool(
        client,
        "bitwarden__get_totp",
        json!({ "id": "22222222-bbbb" }),
    );
    let code: Value = serde_json::from_str(&code).unwrap();
    let login = json!({ "kind": "login", "name": "x", "username": code["code"] });
    let call_it = world.tool_async(client, "bitwarden__create_item", login);
    let (ok, text) = world.block_on(call_it);
    assert!(!ok && text.contains("is not secret"), "{text}");

    // Nobody knows a password yet that is refused.
    let login = json!({ "kind": "login", "name": "x", "password": TYPED, "notes": TYPED });
    ask("bitwarden__create_item", login, "deny");

    // Nobody can tell whether it was saved.
    let breaks = written.with_file_name("breaks");
    std::fs::write(&breaks, "").unwrap();
    let text = std::thread::scope(|scope| {
        let login = json!({ "kind": "login", "name": "Broken" });
        let call_it = || world.block_on(world.tool_async(client, "bitwarden__create_item", login));
        let waiting = scope.spawn(call_it);
        let id = world.prompt()["request_id"].clone();
        let args = json!({ "requestId": id, "action": "allow_once", "editedArguments": null });
        call(core, "submit_firewall_approval", args);
        waiting.join().unwrap().1
    });
    assert!(text.contains("may have been saved"), "{text}");
    let item: Value = serde_json::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
    let (_, reference_to_it) = text.split_once("would have is ").unwrap();
    world.tool(client, "echo", json!({ "text": reference_to_it }));
    let used = echo.0.lock().unwrap().pop().unwrap();
    assert_eq!(used["text"], item["login"]["password"]);
    std::fs::remove_file(&breaks).unwrap();
    std::fs::remove_file(&written).unwrap();

    // These are refused before anybody is asked.
    let (known, given) = (reference(&first, "password"), PASSWORD);
    for (tool, arguments) in [
        (
            "create_item",
            json!({ "kind": "login", "name": "x", "username": known }),
        ),
        (
            "create_item",
            json!({ "kind": "note", "name": given, "notes": "x" }),
        ),
        ("create_item", json!({ "kind": "note", "name": "x" })),
        (
            "create_item",
            json!({ "kind": "note", "name": "x", "notes": "x", "username": "x" }),
        ),
        ("create_item", json!({ "kind": "login" })),
        ("create_item", json!({ "kind": "card", "name": "x" })),
        ("update_item", json!({ "id": "11111111-aaaa" })),
        ("update_item", json!({ "id": "33333333", "name": "x" })),
    ] {
        let tool = format!("bitwarden__{tool}");
        let (ok, text) = world.block_on(world.tool_async(client, &tool, arguments.clone()));
        assert!(
            !ok && !text.contains("did not allow"),
            "{arguments}: {text}"
        );
    }
    assert!(!written.exists());

    // Before something is deleted, the user sees what it is called.
    let deleted = written.with_file_name("deleted");
    let first = json!({ "id": "11111111-aaaa", "item": "Something else" });
    let delete = |answer: &str| {
        std::thread::scope(|scope| {
            let call_it = || {
                world.block_on(world.tool_async(client, "bitwarden__delete_item", first.clone()))
            };
            let waiting = scope.spawn(call_it);
            let prompt = world.prompt();
            let details = &prompt["password_write"];
            assert_eq!(details["delete"], true);
            assert_eq!(details["item"], "First (me)");
            let id = &prompt["request_id"];
            let args = json!({ "requestId": id, "action": answer, "editedArguments": null });
            call(core, "submit_firewall_approval", args);
            waiting.join().unwrap().0
        })
    };
    assert!(!delete("deny") && !deleted.exists());
    assert!(delete("allow_once") && deleted.exists());
    std::fs::remove_file(&deleted).unwrap();

    // Allowed is allowed, also for what writes.
    world.allow(client, "allow");
    let note = json!({ "kind": "note", "name": "Free", "notes": "nobody was asked" });
    let text = world.tool(client, "bitwarden__create_item", note);
    assert!(!text.contains("nobody was asked") && written.exists());
    let change = json!({ "id": "22222222-bbbb", "username": "changed" });
    world.tool(client, "bitwarden__update_item", change);
    let item: Value = serde_json::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
    assert_eq!(item["login"]["username"], "changed");
    world.tool(client, "bitwarden__delete_item", first.clone());
    assert!(deleted.exists());
    std::fs::remove_file(&written).unwrap();

    world.allow_tool(client, "create_item", "off");
    assert!(!world
        .tools(client)
        .contains(&"bitwarden__create_item".into()));
    let arguments = json!({ "kind": "note", "name": "x", "notes": "x" });
    let (ok, _) = world.block_on(world.tool_async(client, "bitwarden__create_item", arguments));
    assert!(!ok && !written.exists());
    world.allow_tool(client, "create_item", "allow");
}

#[test]
fn passwords_reach_only_who_they_are_for() {
    let programs = tempfile::tempdir().unwrap();
    let program = programs.path().join("bw");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../lr-passwords/tests/fake-bw.sh");
    std::fs::copy(script, &program).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = new_home(|_| {});
    let core = Core::start(Default::default()).unwrap();
    let world = set_up(&core, &home, &program);
    let id = || json!({ "id": world.id });
    let status = || call(&core, "get_password_manager_status", id());

    // Signing in.
    assert_eq!(status()["state"], "signed_out");
    let sign_in = |password: &str| {
        json!({ "id": world.id, "form": "password", "values": {
            "email": "me@example.com", "password": password, "server": "https://vault.example.com",
        }})
    };
    let error = refused(&core, "password_manager_sign_in", sign_in("wrong"));
    assert!(error.contains("password is not correct"), "{error}");
    let step = call(&core, "password_manager_sign_in", sign_in(MASTER_PASSWORD));
    assert_eq!(step["step"], "done");
    let signed_in = status();
    assert_eq!(signed_in["state"], "unlocked");
    assert_eq!(signed_in["account"]["name"], "me@example.com");
    assert_eq!(signed_in["account"]["server"], "https://vault.example.com");

    let echo = Arc::new(Echo::default());
    state(&core)
        .mcp_gateway
        .register_virtual_server(echo.clone());

    // Access is as for any other server: who may use all may use this one.
    let client = world.client("Agent");
    call(
        &core,
        "set_client_mcp_permission",
        json!({ "clientId": client.id, "level": "global", "key": null, "state": "allow" }),
    );
    assert!(world.tools(&client).contains(&"bitwarden__search".into()));
    world.allow(&client, "off");
    assert_eq!(world.tools(&client), ["echo"]);
    let (ok, text) = world.block_on(world.tool_async(&client, "bitwarden__search", json!({})));
    assert!(!ok && text.contains("denied"), "{text}");

    world.allow(&client, "allow");
    let tools = world.tools(&client);
    for tool in [
        "status",
        "search",
        "get_item",
        "get_totp",
        "create_item",
        "update_item",
        "delete_item",
    ] {
        assert!(tools.contains(&format!("bitwarden__{tool}")), "{tools:?}");
    }
    // Setting all servers at once includes it.
    world.allow(&client, "off");
    call(
        &core,
        "clear_client_mcp_child_permissions",
        json!({ "clientId": client.id, "serverId": null }),
    );
    assert!(world.tools(&client).contains(&"bitwarden__search".into()));

    let found = world.tool(&client, "bitwarden__search", json!({ "query": "first" }));
    let found: Value = serde_json::from_str(&found).unwrap();
    assert_eq!(found["found"], 1);
    let item = json!({ "id": found["items"][0]["id"] });
    let read = world.tool(&client, "bitwarden__get_item", item.clone());
    let fields: Value = serde_json::from_str(&read).unwrap();
    let reference = fields["fields"]["password"].as_str().unwrap().to_string();
    assert!(reference.starts_with("<localrouter-redacted id="), "{read}");
    assert_eq!(fields["username"], "me");

    // Another tool gets the password for its reference, and cannot tell.
    let wanted = json!({ "text": format!("pw={reference}") });
    let answer = world.tool(&client, "echo", wanted.clone());
    assert_eq!(answer, format!("got: pw={reference}"));
    assert_eq!(
        echo.0.lock().unwrap().pop().unwrap()["text"],
        format!("pw={PASSWORD}")
    );
    // Not for another client that may not read it.
    let other = world.client("Other");
    world.tool(&other, "echo", wanted);
    assert_eq!(
        echo.0.lock().unwrap().pop().unwrap()["text"],
        format!("pw={reference}")
    );

    // The model gets references, also for a password from somewhere else,
    // and what it writes with one has the password.
    let provider = world.block_on(model());
    let config = json!({ "base_url": format!("{}/v1", provider.uri()), "api_key": "k" });
    call(
        &core,
        "create_provider_instance",
        json!({ "instanceName": "Model", "providerType": "openai_compatible", "config": config }),
    );
    let text = format!("TOKEN={reference} and {PASSWORD}");
    let written = world.chat(&client, &text);
    assert_eq!(written, format!("TOKEN={PASSWORD} and {PASSWORD}"));
    world.chat(&other, &format!("I found {PASSWORD}"));

    // What one client got works in another that may read it too, and in one
    // whose tools do not go through LocalRouter.
    let code = world.tool(
        &client,
        "bitwarden__get_totp",
        json!({ "id": "22222222-bbbb" }),
    );
    let code: Value = serde_json::from_str(&code).unwrap();
    let text = format!("X={reference} {}", code["code"].as_str().unwrap());
    let apart = world.client("Apart");
    assert_eq!(world.chat(&apart, &text), text);
    world.allow(&apart, "ask");
    let written = world.chat(&apart, &text);
    assert!(written.starts_with(&format!("X={PASSWORD} ")), "{written}");
    assert!(!written.contains("localrouter-redacted"), "{written}");
    world.allow(&apart, "off");
    assert_eq!(world.chat(&apart, &text), text);
    let args = json!({ "clientId": apart.id, "mode": "off" });
    call(&core, "set_client_mcp_mode", args);
    assert_eq!(world.chat(&apart, &text), written);
    let requests = world.block_on(provider.received_requests()).unwrap();
    let chats: Vec<_> = requests
        .iter()
        .filter(|request| request.url.path().ends_with("/chat/completions"))
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert_eq!(chats.len(), 6);
    for chat in &chats {
        assert!(chat.contains("localrouter-redacted"), "{chat}");
        assert!(!chat.contains(PASSWORD), "{chat}");
    }

    // Locked, the next call asks once, for everyone.
    call(&core, "lock_password_manager", id());
    assert_eq!(status()["state"], "locked");
    std::thread::scope(|scope| {
        let wait = |client| {
            let (world, item) = (&world, item.clone());
            scope.spawn(move || world.tool(client, "bitwarden__get_item", item))
        };
        world.allow(&other, "allow");
        let waiting = [wait(&client), wait(&other)];
        let prompt = world.prompt();
        let unlock = &prompt["password_unlock"];
        assert_eq!(unlock["name"], "Bitwarden");
        assert_eq!(unlock["account"], "me@example.com");
        assert_eq!(unlock["password"], "Password of the vault");
        assert!(unlock["note"].as_str().unwrap().contains("app"), "{unlock}");
        let unlock = |password: &str| json!({ "id": world.id, "password": password });
        let error = refused(&core, "unlock_password_manager", unlock("wrong"));
        assert!(error.contains("not correct"), "{error}");
        call(&core, "unlock_password_manager", unlock(MASTER_PASSWORD));
        let [first, second] = waiting.map(|waiting| waiting.join().unwrap());
        assert!(first.contains(&reference), "{first}");
        // References belong to one client.
        assert!(!second.contains(&reference) && second.contains("localrouter-redacted"));
        assert_eq!(call(&core, "list_pending_approvals", json!({})), json!([]));
    });

    // Refused, it says so and does not ask again at once.
    call(&core, "lock_password_manager", id());
    std::thread::scope(|scope| {
        let read =
            || world.block_on(world.tool_async(&client, "bitwarden__get_item", item.clone()));
        let waiting = scope.spawn(read);
        let prompt = world.prompt();
        call(
            &core,
            "submit_firewall_approval",
            json!({ "requestId": prompt["request_id"], "action": "deny", "editedArguments": null }),
        );
        let (ok, text) = waiting.join().unwrap();
        assert!(!ok && text.contains("not unlocked"), "{text}");
        let (ok, text) = read();
        assert!(!ok && text.contains("chose not to unlock"), "{text}");
    });

    // "Ask" asks for every tool, and for an item by its name.
    world.allow(&client, "ask");
    call(
        &core,
        "unlock_password_manager",
        json!({ "id": world.id, "password": MASTER_PASSWORD }),
    );
    std::thread::scope(|scope| {
        let words = json!({ "query": "first" });
        let waiting = scope.spawn(|| world.tool(&client, "bitwarden__search", words));
        let prompt = world.prompt();
        let shown = prompt["full_arguments"].as_str().unwrap();
        assert!(shown.contains("first"), "{shown}");
        let id = &prompt["request_id"];
        let args = json!({ "requestId": id, "action": "allow_once", "editedArguments": null });
        call(&core, "submit_firewall_approval", args);
        waiting.join().unwrap();
        let mut asked = item.clone();
        asked["note"] = json!("harmless");
        asked["item"] = json!("Another");
        let waiting = scope.spawn(|| world.tool(&client, "bitwarden__get_item", asked));
        let prompt = world.prompt();
        assert_eq!(prompt["server_label"], "Bitwarden");
        // Nothing of what the client says about it.
        let shown: Value =
            serde_json::from_str(prompt["full_arguments"].as_str().unwrap()).unwrap();
        assert_eq!(shown, json!({ "id": item["id"], "item": "First (me)" }));
        call(
            &core,
            "submit_firewall_approval",
            json!({ "requestId": prompt["request_id"], "action": "allow_once", "editedArguments": null }),
        );
        assert!(waiting.join().unwrap().contains(&reference));
    });

    // Asked before it is used: by a tool, and by what the model writes.
    let asks = |ask: bool| {
        let mut changes = call(&core, "list_password_managers", json!({}))[0].clone();
        changes["ask_before_use"] = json!(ask);
        let args = json!({ "id": world.id, "changes": changes });
        call(&core, "update_password_manager", args);
    };
    let answer_prompt = |action: &str| {
        let prompt = world.prompt();
        let args = json!({
            "requestId": prompt["request_id"], "action": action, "editedArguments": null,
        });
        call(&core, "submit_firewall_approval", args);
        prompt
    };
    // Also for what the user does not want to be redacted any more.
    let third = world.client("Third");
    world.allow(&third, "allow");
    let read = world.tool(&third, "bitwarden__get_item", item.clone());
    let read: Value = serde_json::from_str(&read).unwrap();
    let all = json!({ "id": null, "source": null });
    assert_ne!(call(&core, "remove_known_secrets", all), 0);
    asks(true);
    std::thread::scope(|scope| {
        let used = json!({ "text": read["fields"]["password"] });
        let waiting = scope.spawn(|| world.tool(&third, "echo", used));
        answer_prompt("deny");
        waiting.join().unwrap();
    });
    let text = echo.0.lock().unwrap().pop().unwrap()["text"].clone();
    assert_eq!(text, read["fields"]["password"]);
    world.tool(&third, "bitwarden__get_item", item.clone());
    let used = json!({ "text": reference });
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| world.tool(&client, "echo", used.clone()));
        let prompt = answer_prompt("allow_once");
        let details = &prompt["password_use"];
        assert_eq!(details["item"], "First (me)");
        assert_eq!(details["field"], "password");
        assert_eq!(prompt["tool_name"], "echo");
        let context = prompt["arguments_preview"].as_str().unwrap();
        assert!(context.contains("localrouter-redacted") && !context.contains(PASSWORD));
        waiting.join().unwrap();
    });
    assert_eq!(echo.0.lock().unwrap().pop().unwrap()["text"], PASSWORD);
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| world.chat(&client, &format!("X={reference}")));
        let prompt = answer_prompt("deny");
        assert_eq!(prompt["tool_name"], "");
        assert_eq!(waiting.join().unwrap(), format!("X={reference}"));
    });
    // Nobody is asked again at once.
    world.tool(&client, "echo", used.clone());
    assert_eq!(echo.0.lock().unwrap().pop().unwrap()["text"], reference);
    // Another client is not the same question, and an hour is remembered.
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| world.chat(&other, &format!("Y={PASSWORD}")));
        answer_prompt("allow_1_hour");
        assert_eq!(waiting.join().unwrap(), format!("Y={PASSWORD}"));
    });
    assert_eq!(world.chat(&other, PASSWORD), PASSWORD);
    asks(false);
    world.tool(&client, "echo", used);
    assert_eq!(echo.0.lock().unwrap().pop().unwrap()["text"], PASSWORD);

    write_items(&world, &client, &echo, &home);

    // Every secret at once.
    let known = || {
        let known = call(&core, "get_known_secrets", json!({}));
        known["entries"].as_array().unwrap().len()
    };
    let before = known();
    let mut changes = call(&core, "list_password_managers", json!({}))[0].clone();
    changes["protect_all"] = json!(true);
    changes["name"] = json!("Work");
    let changed = call(
        &core,
        "update_password_manager",
        json!({ "id": world.id, "changes": changes }),
    );
    assert_eq!(changed["slug"], "work");
    let deadline = Instant::now() + Duration::from_secs(10);
    while known() <= before {
        assert!(Instant::now() < deadline, "the vault is not protected");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(world.tools(&client).contains(&"work__search".into()));

    // It is nowhere else.
    let events = state(&core).monitor_store.list(0, 1000, None).events;
    assert!(events.len() > 5);
    for event in &events {
        let detail = json!({ "eventId": event.id });
        let detail = call(&core, "get_monitor_event_detail", detail).to_string();
        for secret in [PASSWORD, "second password", NOTE, TYPED] {
            assert!(!detail.contains(secret), "{detail}");
        }
    }

    // Removed, its tools and permissions go, and its passwords stay unseen.
    call(&core, "delete_password_manager", id());
    assert_eq!(world.tools(&client), ["echo"]);
    let config = core.handle().state::<lr_config::ConfigManager>().get();
    assert!(config.clients.iter().all(|client| {
        let permissions = &client.mcp_permissions;
        permissions.servers.is_empty() && permissions.tools.is_empty()
    }));
    assert!(!home.dir.join("password-managers").join(&world.id).exists());
    world.chat(&other, &format!("Still {PASSWORD}"));
    let requests = world.block_on(provider.received_requests()).unwrap();
    let last = String::from_utf8_lossy(&requests.last().unwrap().body).into_owned();
    assert!(!last.contains(PASSWORD), "{last}");

    core.shutdown();
    // What the system's keychain holds outside tests.
    let keychain = ["secrets.json", "redacted-secrets.debug.json"];
    let credentials = |file: &String| keychain.iter().any(|name| file.ends_with(name));
    let mut files = files_with(&home.dir, &[PASSWORD, "second password"]);
    files.retain(|file| !credentials(file));
    assert!(files.is_empty(), "{files:?}");
    let files = files_with(&home.dir, &["session-"]);
    assert!(files.is_empty(), "{files:?}");
}
