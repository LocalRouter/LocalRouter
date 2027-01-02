//! The MCP routes over real sockets.
use super::*;
use axum::{body::Bytes, extract::State, Json};
use futures::SinkExt;
use lr_config::PermissionState;
use lr_mcp::gateway::types::{session_notification_key, streamable_session_key};
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

const TWO_SECONDS: Duration = Duration::from_secs(2);
const MIB: usize = 1024 * 1024;

struct Server {
    url: String,
    state: AppState,
    shutdown: CancellationToken,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

fn client(id: &str) -> lr_config::Client {
    let mut client = lr_config::Client::new_with_strategy(id.into(), "strategy".into());
    client.id = id.into();
    client.mcp_mode = lr_config::McpMode::Gateway;
    client.mcp_permissions.global = PermissionState::Allow;
    client
}

async fn start(clients: Vec<lr_config::Client>, upstream: Option<String>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut strategy = lr_config::Strategy::new("Default".into());
    strategy.id = "strategy".into();
    let servers: Vec<_> = upstream
        .into_iter()
        .map(|url| lr_config::McpServerConfig {
            id: "asker-id".into(),
            name: "Asker".into(),
            transport: lr_config::McpTransportType::HttpSse,
            transport_config: lr_config::McpTransportConfig::HttpSse {
                url,
                headers: HashMap::new(),
            },
            auth_config: None,
            discovered_oauth: None,
            oauth_config: None,
            enabled: true,
            created_at: chrono::Utc::now(),
            share_connection: false,
            sleep_after_minutes: None,
            capability_snapshot: None,
        })
        .collect();
    let config = lr_config::AppConfig {
        clients: clients.clone(),
        strategies: vec![strategy],
        mcp_servers: servers.clone(),
        ..Default::default()
    };
    let config = Arc::new(lr_config::ConfigManager::new(
        config,
        dir.path().join("settings.yaml"),
    ));
    let mcp = Arc::new(McpServerManager::new());
    for server in servers {
        mcp.add_config(server);
    }
    let providers = Arc::new(ProviderRegistry::new());
    let limits = Arc::new(RateLimiterManager::new(None));
    let metrics = Arc::new(lr_monitoring::metrics::MetricsCollector::new(Arc::new(
        lr_monitoring::storage::MetricsDatabase::new(dir.path().join("metrics.db")).unwrap(),
    )));
    let router = Arc::new(AppRouter::new(
        config.clone(),
        providers.clone(),
        limits.clone(),
        metrics.clone(),
        Arc::new(lr_router::FreeTierManager::new(None)),
    ));
    let state = AppState::new(
        router,
        limits,
        providers,
        config,
        Arc::new(lr_clients::ClientManager::with_keychain(
            clients,
            Arc::new(lr_api_keys::MockKeychain::new()),
        )),
        Arc::new(lr_clients::TokenStore::new()),
        metrics,
        None,
    )
    .with_mcp(mcp);
    let (_task, port, shutdown) = serve_state(
        ServerConfig {
            port: 0,
            ..Default::default()
        },
        state.clone(),
        PortSharing::default(),
    )
    .await
    .unwrap();
    Server {
        url: format!("http://127.0.0.1:{port}"),
        state,
        shutdown,
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        _dir: dir,
    }
}

impl Server {
    fn token(&self, client: &str) -> String {
        self.state
            .token_store
            .generate_token(client.into())
            .unwrap()
            .0
    }

    async fn post(&self, path: &str, token: &str, body: &Value) -> reqwest::Response {
        self.http
            .post(format!("{}{path}", self.url))
            .bearer_auth(token)
            .json(body)
            .send()
            .await
            .unwrap()
    }

    /// A request of a client without a session (protocol 2026-07-28).
    async fn stateless(&self, token: &str, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
        self.http
            .post(&self.url)
            .bearer_auth(token)
            .header("MCP-Protocol-Version", "2026-07-28")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    fn websocket(
        &self,
        path: &str,
        token: &str,
    ) -> tokio_tungstenite::tungstenite::http::Request<()> {
        let mut request = format!("{}{path}", self.url.replace("http://", "ws://"))
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        request
    }

    async fn open_websocket(&self, token: &str) -> Socket {
        let (mut socket, _) = tokio_tungstenite::connect_async(self.websocket("/ws", token))
            .await
            .unwrap();
        // The answer shows that notifications are subscribed to.
        socket.send(Message::Text("ping".into())).await.unwrap();
        let pong = socket.next().await.unwrap().unwrap();
        assert_eq!(pong.into_text().unwrap().as_str(), "pong");
        socket
    }

    fn notify(&self, client: &str) {
        let _ = self.state.mcp_notification_broadcast.send((
            session_notification_key(client),
            lr_mcp::protocol::JsonRpcNotification::new(
                "notifications/tools/list_changed".into(),
                None,
            ),
        ));
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn expect_close(socket: &mut Socket) {
    let frame = tokio::time::timeout(TWO_SECONDS, socket.next())
        .await
        .expect("the socket closes");
    assert!(matches!(frame, Some(Ok(Message::Close(_)))), "{frame:?}");
}

fn list_tools() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
}

#[tokio::test]
async fn mcp_bodies_follow_the_configured_limit() {
    let server = start(vec![client("a")], None).await;
    let token = server.token("a");
    let sized = |len: usize| json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {"pad": "x".repeat(len)}});
    for path in ["/", "/mcp"] {
        let response = server.post(path, &token, &sized(3 * MIB)).await;
        assert_eq!(response.status(), 200, "{path}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["id"], 1, "{body}");
    }
    server
        .state
        .config_manager
        .update(|config| config.server.max_request_body_bytes = 2 * MIB as u64)
        .unwrap();
    for path in ["/", "/mcp", lr_mcp::gateway::types::LOCALROUTER_MCP_PATH] {
        // It is refused before all of it is sent, and then a client may see
        // that the connection ended instead of the answer.
        let response = loop {
            let request = server.http.post(format!("{}{path}", server.url));
            let request = request.bearer_auth(&token).json(&sized(3 * MIB));
            match request.send().await {
                Ok(response) => break response,
                Err(error) => assert!(error.is_request(), "{error:?}"),
            }
        };
        assert_eq!(response.status(), 413, "{path}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], "request_too_large", "{path}");
    }
}

/// Nobody else's body is read, or judged by its size.
#[tokio::test]
async fn unauthenticated_bodies_are_refused_before_their_size_counts() {
    use tower::ServiceExt;
    let server = start(vec![client("a")], None).await;
    let app = build_app(server.state.clone(), true, CancellationToken::new());
    let request = Request::builder()
        .method("POST")
        .uri("/")
        .header("content-type", "application/json")
        .header("content-length", 300 * MIB)
        .header("authorization", "Bearer lr-unknown")
        .extension(ConnectInfo("127.0.0.1:1".parse::<SocketAddr>().unwrap()))
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(app.oneshot(request).await.unwrap().status(), 401);
}

#[tokio::test]
async fn restricted_clients_are_refused_on_every_mcp_route() {
    let mut local_only = client("local");
    local_only.security.privacy.local_only = true;
    let mut no_retention = client("ephemeral");
    no_retention.security.privacy.no_retention = true;
    let server = start(vec![local_only, no_retention, client("free")], None).await;
    for (id, refused) in [("local", true), ("ephemeral", true), ("free", false)] {
        let token = server.token(id);
        for path in ["/", "/mcp"] {
            let status = server.post(path, &token, &list_tools()).await.status();
            assert_eq!(status == 403, refused, "POST {path} by {id}: {status}");
            let stream = server
                .http
                .get(format!("{}{path}", server.url))
                .bearer_auth(&token)
                .header("accept", "text/event-stream")
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(stream == 403, refused, "GET {path} by {id}: {stream}");
            let ended = server
                .http
                .delete(format!("{}{path}", server.url))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(ended == 403, refused, "DELETE {path} by {id}: {ended}");
        }
        for path in ["/ws", "/mcp/ws"] {
            let opened = tokio_tungstenite::connect_async(server.websocket(path, &token)).await;
            match opened {
                Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                    assert!(refused, "{path} by {id}");
                    assert_eq!(response.status(), 403, "{path} by {id}");
                }
                other => assert!(!refused && other.is_ok(), "{path} by {id}"),
            }
        }
        let models = server
            .http
            .get(format!("{}/v1/models", server.url))
            .bearer_auth(server.state.client_manager.rotate_secret(id).unwrap())
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(models, 200, "{id}");
    }
}

/// What arrives while the client is restricted is left out of its stream.
#[tokio::test]
async fn an_open_stream_follows_the_privacy_profile() {
    let server = start(vec![client("a")], None).await;
    let mut stream = server
        .http
        .get(&server.url)
        .bearer_auth(server.token("a"))
        .header("accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    let mut received = String::new();
    for (restricted, method) in [
        (false, "test/one"),
        (true, "test/two"),
        (false, "test/three"),
    ] {
        server
            .state
            .config_manager
            .update(|config| config.clients[0].security.privacy.no_retention = restricted)
            .unwrap();
        let _ = server.state.mcp_notification_broadcast.send((
            session_notification_key("a"),
            lr_mcp::protocol::JsonRpcNotification::new(method.into(), None),
        ));
        if restricted {
            // Access is decided when the stream takes the notification.
            tokio::time::sleep(Duration::from_millis(300)).await;
            continue;
        }
        while !received.contains(method) {
            let chunk = tokio::time::timeout(TWO_SECONDS, stream.chunk())
                .await
                .expect("the notification arrives")
                .unwrap()
                .expect("the stream stays open");
            received.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }
    assert!(!received.contains("test/two"), "{received}");
}

#[tokio::test]
async fn a_socket_closes_when_its_client_loses_access() {
    let server = start(vec![client("a")], None).await;
    let token = server.token("a");

    let mut socket = server.open_websocket(&token).await;
    let mut disabled = client("a");
    disabled.enabled = false;
    server.state.client_manager.sync_clients(vec![disabled]);
    server.notify("a");
    expect_close(&mut socket).await;

    server.state.client_manager.sync_clients(vec![client("a")]);
    let mut socket = server.open_websocket(&token).await;
    server
        .state
        .config_manager
        .update(|config| config.clients[0].security.privacy.local_only = true)
        .unwrap();
    server.notify("a");
    expect_close(&mut socket).await;
}

#[tokio::test]
async fn sockets_close_when_the_server_stops() {
    let server = start(vec![client("a")], None).await;
    let mut socket = server.open_websocket(&server.token("a")).await;
    server.shutdown.cancel();
    expect_close(&mut socket).await;
}

#[tokio::test]
async fn a_malformed_session_id_is_refused() {
    let server = start(vec![client("a")], None).await;
    let token = server.token("a");
    let answer = json!({"jsonrpc": "2.0", "id": 1, "result": {}});
    for body in [answer, list_tools()] {
        // The eighth byte is inside a character.
        let path = "/?sessionId=aaaaaaa%C3%A9";
        assert_eq!(server.post(path, &token, &body).await.status(), 400);
    }
}

#[tokio::test]
async fn a_session_id_never_names_another_clients_session() {
    let server = start(vec![client("a"), client("b")], None).await;
    server
        .stateless(&server.token("a"), "tools/list", json!({}))
        .await;
    let gateway = &server.state.mcp_gateway;
    let session = gateway.get_session("a").expect("a's session");

    let token = server.token("b");
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "b", "version": "1"}}});
    for body in [list_tools(), initialize] {
        let response = server.post("/?sessionId=a", &token, &body).await;
        assert_eq!(response.status(), 200);
    }
    assert!(Arc::ptr_eq(&session, &gateway.get_session("a").unwrap()));
    assert_eq!(session.read().await.client_name, "a");
    let own = gateway
        .get_session(&streamable_session_key("b", "a"))
        .unwrap();
    assert_eq!(own.read().await.client_id, "b");
}

/// An MCP server whose `ask` and `ask_twice` ask the user, one question at a
/// time or two at once, and return the answers. `slow` takes a while.
#[derive(Clone, Default)]
struct Asker(Arc<parking_lot::Mutex<HashMap<String, Value>>>);

impl Asker {
    async fn serve() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/mcp",
                post(Self::handle).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
            )
            .with_state(Self::default());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    async fn handle(State(asker): State<Self>, body: Bytes) -> Response {
        let message: Value = serde_json::from_slice(&body).unwrap();
        let id = message["id"].clone();
        let Some(method) = message["method"].as_str() else {
            let id = id.as_str().unwrap().to_owned();
            asker.0.lock().insert(id, message);
            return StatusCode::ACCEPTED.into_response();
        };
        let result = match method {
            "initialize" => json!({"protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}}, "serverInfo": {"name": "asker", "version": "1"}}),
            "tools/list" => {
                let tools = ["ask", "ask_twice", "slow"]
                    .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}));
                json!({"tools": tools})
            }
            "tools/call" => {
                let questions = match message["params"]["name"].as_str().unwrap() {
                    "ask" => 1,
                    "ask_twice" => 2,
                    _ => {
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                        0
                    }
                };
                return asker.ask(id, questions);
            }
            _ if id.is_null() => return StatusCode::ACCEPTED.into_response(),
            _ => {
                return Json(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not found"}}))
                .into_response()
            }
        };
        Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
    }

    fn ask(self, id: Value, questions: usize) -> Response {
        let frame = |message: Value| {
            Ok::<_, std::convert::Infallible>(Bytes::from(format!("data: {message}\n\n")))
        };
        let stream = async_stream::stream! {
            let asked: Vec<_> = (0..questions)
                .map(|n| format!("q{n}-{}", uuid::Uuid::new_v4()))
                .collect();
            for (n, id) in asked.iter().enumerate() {
                yield frame(json!({"jsonrpc": "2.0", "id": id, "method": "elicitation/create",
                    "params": {"message": format!("question {n}"), "requestedSchema": {
                        "type": "object", "required": ["name"],
                        "properties": {"name": {"type": "string"}}}}}));
            }
            let mut text = String::from("done");
            for id in asked {
                let answer = loop {
                    if let Some(answer) = self.0.lock().remove(&id) {
                        break answer;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                };
                text.push_str(&format!(" {}", answer["result"]["content"]["name"].as_str().unwrap_or("-")));
            }
            yield frame(json!({"jsonrpc": "2.0", "id": id,
                "result": {"content": [{"type": "text", "text": text}]}}));
        };
        (
            [("content-type", "text/event-stream")],
            Body::from_stream(stream),
        )
            .into_response()
    }
}

/// The retry that answers `asked`, each question with the value `answer`
/// gives for its number.
fn retry(asked: &Value, tool: &str, answer: impl Fn(&str) -> Value) -> Value {
    let result = &asked["result"];
    assert_eq!(result["resultType"], "input_required", "{asked}");
    let responses: Vec<_> = result["inputRequests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|request| {
            let question = request["params"]["message"].as_str().unwrap();
            json!({"id": request["id"],
                "response": {"action": "accept", "content": {"name": answer(question)}}})
        })
        .collect();
    json!({"name": tool, "arguments": {},
        "requestState": result["requestState"], "inputResponses": responses})
}

fn text(response: &Value) -> &str {
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool result: {response}"))
}

#[tokio::test]
async fn parallel_stateless_calls_each_return_their_own_result() {
    let server = start(vec![client("a")], Some(Asker::serve().await)).await;
    let token = server.token("a");
    let call = |tool: &str| json!({"name": format!("asker__{tool}"), "arguments": {}});
    // Starts the upstream, so both calls below run at once.
    server.stateless(&token, "tools/list", json!({})).await;

    let (asking, slow) = tokio::join!(
        server.stateless(&token, "tools/call", call("ask")),
        server.stateless(&token, "tools/call", call("slow")),
    );
    let answer = |_: &str| json!("Ada");
    let asking = retry(&asking, "asker__ask", answer);
    let slow = retry(&slow, "asker__slow", answer);
    let done = server.stateless(&token, "tools/call", asking).await;
    assert_eq!(text(&done), "done Ada");
    let done = server.stateless(&token, "tools/call", slow).await;
    assert_eq!(text(&done), "done");
}

#[tokio::test]
async fn a_corrected_retry_may_repeat_accepted_answers() {
    let server = start(vec![client("a")], Some(Asker::serve().await)).await;
    let token = server.token("a");
    server.stateless(&token, "tools/list", json!({})).await;
    let call = json!({"name": "asker__ask_twice", "arguments": {}});
    let mut asked = server.stateless(&token, "tools/call", call).await;
    // The first question may be offered before the second is there: ask again.
    while asked["result"]["inputRequests"].as_array().unwrap().len() < 2 {
        let again = json!({"name": "asker__ask_twice", "arguments": {},
            "requestState": asked["result"]["requestState"]});
        asked = server.stateless(&token, "tools/call", again).await;
    }

    // An answer to something else is refused, and costs nothing.
    let mut foreign = retry(&asked, "asker__ask_twice", |_| json!("x"));
    foreign["inputResponses"] = json!([{"id": "never-offered", "response": {"action": "accept"}}]);
    let refused = server.stateless(&token, "tools/call", foreign).await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");

    // One valid answer, one that does not match the schema.
    let first = asked["result"]["inputRequests"][0]["params"]["message"].clone();
    let half = retry(&asked, "asker__ask_twice", |question| {
        if first == question {
            json!(question)
        } else {
            json!(7)
        }
    });
    let refused = server.stateless(&token, "tools/call", half).await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    let corrected = retry(&asked, "asker__ask_twice", |question| json!(question));
    let done = server.stateless(&token, "tools/call", corrected).await;
    assert_eq!(text(&done), "done question 0 question 1");
}
