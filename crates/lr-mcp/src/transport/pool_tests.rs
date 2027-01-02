use super::*;
use lr_config::McpTransportConfig;
use std::time::Duration;

const IDLE: Duration = Duration::from_millis(150);

/// An MCP server whose processes are counted.
struct Server {
    stateless: AtomicBool,
    broken: AtomicBool,
    started: AtomicUsize,
    running: AtomicUsize,
    tools: Mutex<Vec<String>>,
    received: Mutex<Vec<JsonRpcRequest>>,
    processes: Mutex<Vec<Arc<Process>>>,
    release: Notify,
}

struct Process {
    server: Arc<Server>,
    closed: AtomicBool,
    dead: AtomicBool,
    notification: Mutex<Option<NotificationCallback>>,
    request: Mutex<Option<RequestCallback>>,
}

impl Process {
    fn say(&self, method: &str, params: Value) {
        let callback = self.notification.lock().clone().unwrap();
        callback(JsonRpcNotification::new(method.into(), Some(params)));
    }

    async fn ask(&self, method: &str) -> JsonRpcResponse {
        let callback = self.request.lock().clone().unwrap();
        callback(JsonRpcRequest::new(Some(json!(1)), method.into(), None)).await
    }
}

impl Server {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            stateless: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            started: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            tools: Mutex::new(vec!["a".into(), "b".into(), "c".into()]),
            received: Mutex::new(Vec::new()),
            processes: Mutex::new(Vec::new()),
            release: Notify::new(),
        })
    }

    fn connector(self: &Arc<Self>) -> Connector {
        let server = self.clone();
        Arc::new(move || {
            let server = server.clone();
            Box::pin(async move {
                server.started.fetch_add(1, Ordering::SeqCst);
                if server.broken.load(Ordering::SeqCst) {
                    return Err(AppError::Mcp("no such program".into()));
                }
                server.running.fetch_add(1, Ordering::SeqCst);
                let process = Arc::new(Process {
                    server: server.clone(),
                    closed: AtomicBool::new(false),
                    dead: AtomicBool::new(false),
                    notification: Mutex::new(None),
                    request: Mutex::new(None),
                });
                server.processes.lock().push(process.clone());
                Ok(Arc::new(Connection(process)) as Arc<dyn Transport>)
            })
        })
    }

    fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }

    fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    fn count(&self, method: &str) -> usize {
        self.all(method).len()
    }

    fn all(&self, method: &str) -> Vec<JsonRpcRequest> {
        let received = self.received.lock();
        let named = received.iter().filter(|request| request.method == method);
        named.cloned().collect()
    }

    fn last(&self) -> Arc<Process> {
        self.processes.lock().last().unwrap().clone()
    }

    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..300 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never: {what}");
    }
}

struct Connection(Arc<Process>);

#[async_trait]
impl Transport for Connection {
    async fn send_request(&self, request: JsonRpcRequest) -> AppResult<JsonRpcResponse> {
        let server = &self.0.server;
        if self.0.closed.load(Ordering::SeqCst) || self.0.dead.load(Ordering::SeqCst) {
            return Err(AppError::Mcp("gone".into()));
        }
        server.received.lock().push(request.clone());
        let Some(id) = request.id.clone() else {
            return Ok(JsonRpcResponse::success(Value::Null, Value::Null));
        };
        let params = request.params.clone().unwrap_or_default();
        let stateless = server.stateless.load(Ordering::SeqCst);
        let capabilities = json!({
            "tools": {},
            "logging": {},
            "resources": {"subscribe": true},
            "extensions": {crate::protocol::EVENTS_EXTENSION_ID: {}},
        });
        let result = match request.method.as_str() {
            "server/discover" if stateless => json!({
                "protocolVersions": [MCP_PROTOCOL_VERSION_STATELESS],
                "capabilities": capabilities,
            }),
            "initialize" if !stateless => json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": capabilities,
                "serverInfo": {"name": "s", "version": "1"},
            }),
            "tools/list" => {
                // Two tools on a page.
                let tools = server.tools.lock().clone();
                let at: usize = params["cursor"].as_str().map_or(0, |c| c.parse().unwrap());
                let page: Vec<Value> = tools
                    .iter()
                    .skip(at)
                    .take(2)
                    .map(|name| json!({ "name": name }))
                    .collect();
                let mut result = json!({ "tools": page });
                if at + 2 < tools.len() {
                    result["nextCursor"] = json!((at + 2).to_string());
                }
                result
            }
            "resources/list" => json!({ "resources": [] }),
            "events/list" => json!({ "events": [{"name": "e"}] }),
            "tools/call" => {
                if params["name"] == "slow" {
                    server.release.notified().await;
                }
                if self.0.dead.load(Ordering::SeqCst) {
                    return Err(AppError::Mcp("gone".into()));
                }
                json!({ "content": [], "name": params["name"] })
            }
            "resources/subscribe" | "resources/unsubscribe" | "logging/setLevel" | "ping" => {
                json!({})
            }
            "resources/read" => return Err(AppError::McpRequestTimeout("no answer".into())),
            method => {
                let error = JsonRpcError::method_not_found(method);
                return Ok(JsonRpcResponse::error(id, error));
            }
        };
        Ok(JsonRpcResponse::success(id, result))
    }

    async fn open_rpc_stream(
        &self,
        request: JsonRpcRequest,
        buffer: usize,
    ) -> AppResult<RpcStream> {
        let (stream, sink) = RpcStream::channel(request.id.unwrap(), buffer, None);
        // Open until the test ends.
        std::mem::forget(sink);
        Ok(stream)
    }

    async fn is_healthy(&self) -> bool {
        !self.0.closed.load(Ordering::SeqCst) && !self.0.dead.load(Ordering::SeqCst)
    }

    async fn close(&self) -> AppResult<()> {
        if !self.0.closed.swap(true, Ordering::SeqCst) {
            self.0.server.running.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn set_notification_callback(&self, callback: NotificationCallback) {
        *self.0.notification.lock() = Some(callback);
    }

    fn set_request_callback(&self, callback: RequestCallback) {
        *self.0.request.lock() = Some(callback);
    }
}

fn config(share: bool, sleep: bool) -> McpServerConfig {
    let mut config = McpServerConfig::new(
        "test".into(),
        McpTransportType::Stdio,
        McpTransportConfig::Stdio {
            command: "test".into(),
            args: vec![],
            env: HashMap::new(),
            cwd: None,
        },
    );
    config.share_connection = share;
    config.sleep_after_minutes = sleep.then_some(5);
    config
}

fn pool() -> ServerPool {
    let pool = ServerPool::default();
    *pool.idle.lock() = Some(IDLE);
    pool
}

fn request(id: Value, method: &str, params: Value) -> JsonRpcRequest {
    JsonRpcRequest::new(Some(id), method.into(), Some(params))
}

async fn ok(lease: &Lease, method: &str, params: Value) -> Value {
    let response = lease
        .send_request(request(json!(1), method, params))
        .await
        .unwrap();
    assert_eq!(response.id, json!(1));
    assert!(response.error.is_none(), "{method}: {:?}", response.error);
    response.result.unwrap()
}

/// What the gateway does with a new connection.
async fn connect(lease: &Lease) {
    let discover = request(json!(0), "server/discover", json!({}));
    if lease.send_request(discover).await.unwrap().error.is_none() {
        lease.set_protocol_revision(ProtocolRevision::V2026_07_28);
        return;
    }
    let params = json!({"capabilities": {"sampling": {}, "extensions": {"x": {}}}});
    ok(lease, "initialize", params).await;
    lease
        .send_request(JsonRpcRequest::new(
            None,
            "notifications/initialized".into(),
            None,
        ))
        .await
        .unwrap();
}

async fn tools(lease: &Lease) -> Vec<String> {
    let mut names = Vec::new();
    let mut params = json!({});
    loop {
        let page = ok(lease, "tools/list", params).await;
        for tool in page["tools"].as_array().unwrap() {
            names.push(tool["name"].as_str().unwrap().to_string());
        }
        let Some(next) = page.get("nextCursor") else {
            return names;
        };
        params = json!({ "cursor": next });
    }
}

fn hear(lease: &Lease) -> Arc<Mutex<Vec<JsonRpcNotification>>> {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let all = heard.clone();
    lease.set_notification_callback(Arc::new(move |n| all.lock().push(n)));
    heard
}

#[tokio::test]
async fn clients_share_one_process_that_outlives_each_of_them() {
    let (pool, server, config) = (pool(), Server::new(), config(true, false));
    let first = pool.lease(&config, 0, server.connector(), false);
    let second = pool.lease(&config, 0, server.connector(), false);
    let (a, b) = tokio::join!(
        async {
            connect(&first).await;
            tools(&first).await
        },
        async {
            connect(&second).await;
            tools(&second).await
        }
    );
    assert_eq!(a, ["a", "b", "c"]);
    assert_eq!(a, b);
    assert_eq!((server.started(), server.running()), (1, 1));
    assert_eq!(server.count("initialize"), 1);
    assert_eq!(server.count("notifications/initialized"), 1);

    first.close().await.unwrap();
    assert!(!first.is_healthy().await);
    assert!(first
        .send_request(request(json!(1), "ping", json!({})))
        .await
        .is_err());
    // Without sleep it runs for as long as a client is there.
    tokio::time::sleep(IDLE * 2).await;
    ok(&second, "tools/call", json!({"name": "a"})).await;
    assert_eq!(server.started(), 1);

    drop(second);
    server.until("it stops", |s| s.running() == 0).await;
    // The next client starts it again.
    let third = pool.lease(&config, 0, server.connector(), false);
    connect(&third).await;
    assert_eq!((server.started(), server.running()), (2, 1));
}

#[tokio::test]
async fn a_shared_server_is_not_told_what_one_client_can_do() {
    let (pool, server, config) = (pool(), Server::new(), config(true, false));
    let lease = pool.lease(&config, 0, server.connector(), false);
    connect(&lease).await;
    let said = server.all("initialize")[0].params.clone().unwrap();
    assert!(said["capabilities"].get("sampling").is_none());
    lease.set_request_callback(Arc::new(|_| panic!("no client is asked")));
    let process = server.last();
    assert!(process.ask("sampling/createMessage").await.error.is_some());
    assert_eq!(process.ask("ping").await.result, Some(json!({})));
}

#[tokio::test]
async fn a_server_of_one_session_asks_its_client() {
    let (pool, server, config) = (pool(), Server::new(), config(false, true));
    let lease = pool.lease(&config, 0, server.connector(), false);
    lease.set_request_callback(Arc::new(|request| {
        Box::pin(async move { JsonRpcResponse::success(request.id.unwrap(), json!("yes")) })
    }));
    connect(&lease).await;
    ok(&lease, "tools/call", json!({"name": "a"})).await;
    // It learned what the client can do, though it was started before.
    let said = server.all("initialize").last().unwrap().params.clone();
    assert!(said.unwrap()["capabilities"].get("sampling").is_some());
    let answer = server.last().ask("sampling/createMessage").await;
    assert_eq!(answer.result, Some(json!("yes")));
}

#[tokio::test]
async fn a_server_starts_for_its_tools_then_only_when_one_is_called() {
    let (pool, server, config) = (pool(), Server::new(), config(false, true));
    assert!(!pool.may_sleep_on(&config, 0));
    let check = pool.lease(&config, 0, server.connector(), false);
    let answer = ServerPool::check(&check).await.unwrap().unwrap();
    assert!(answer.result.unwrap()["tools"].is_array());
    check.close().await.unwrap();
    assert!(pool.may_sleep_on(&config, 0));
    assert_eq!((server.started(), server.running()), (1, 0));

    let sessions: Vec<_> = (0..3)
        .map(|_| pool.lease(&config, 0, server.connector(), false))
        .collect();
    for lease in &sessions {
        connect(lease).await;
        assert_eq!(tools(lease).await, ["a", "b", "c"]);
        ok(lease, "resources/list", json!({})).await;
        ok(lease, "events/list", json!({})).await;
        ok(lease, "ping", json!({})).await;
        ok(lease, "logging/setLevel", json!({"level": "error"})).await;
        // Said that it has none when it was asked first.
        let none = request(json!(1), "resources/templates/list", json!({}));
        let none = lease.send_request(none).await.unwrap();
        assert_eq!(none.error.unwrap().code, METHOD_NOT_FOUND);
        assert!(lease.is_healthy().await);
    }
    assert_eq!((server.started(), server.running()), (1, 0));

    let result = ok(&sessions[0], "tools/call", json!({"name": "b"})).await;
    assert_eq!(result["name"], "b");
    assert_eq!((server.started(), server.running()), (2, 1));
    // The level set while it slept.
    let level = server.all("logging/setLevel").pop().unwrap();
    assert_eq!(level.params, Some(json!({"level": "error"})));
    server.until("it sleeps again", |s| s.running() == 0).await;
    assert!(sessions[0].is_healthy().await);
    ok(&sessions[0], "tools/call", json!({"name": "b"})).await;
    assert_eq!(server.started(), 3);
}

#[tokio::test]
async fn sharing_and_sleeping_work_together() {
    let (pool, server, config) = (pool(), Server::new(), config(true, true));
    let a = pool.lease(&config, 0, server.connector(), false);
    let b = pool.lease(&config, 0, server.connector(), false);
    connect(&a).await;
    connect(&b).await;
    assert_eq!(tools(&a).await, tools(&b).await);
    server.until("it sleeps", |s| s.running() == 0).await;
    tokio::join!(
        ok(&a, "tools/call", json!({"name": "a"})),
        ok(&b, "tools/call", json!({"name": "b"}))
    );
    assert_eq!((server.started(), server.running()), (2, 1));
}

#[tokio::test]
async fn work_keeps_it_awake_but_looking_at_it_does_not() {
    let (pool, server, config) = (pool(), Server::new(), config(true, true));
    let lease = pool.lease(&config, 0, server.connector(), false);
    connect(&lease).await;
    let slow = {
        let lease = lease.clone();
        tokio::spawn(async move { ok(&lease, "tools/call", json!({"name": "slow"})).await })
    };
    tokio::time::sleep(IDLE * 3).await;
    assert_eq!(server.running(), 1);
    server.release.notify_one();
    slow.await.unwrap();
    for _ in 0..40 {
        tools(&lease).await;
        tokio::time::sleep(IDLE / 10).await;
    }
    assert_eq!((server.started(), server.running()), (1, 0));

    // A subscription waits for news.
    ok(&lease, "resources/subscribe", json!({"uri": "x:1"})).await;
    tokio::time::sleep(IDLE * 3).await;
    assert_eq!(server.running(), 1);
    ok(&lease, "resources/unsubscribe", json!({"uri": "x:1"})).await;
    assert_eq!(server.count("resources/unsubscribe"), 1);
    server.until("it sleeps", |s| s.running() == 0).await;

    // So does a stream.
    let stream = request(json!("s"), "events/stream", json!({}));
    let stream = lease.open_rpc_stream(stream, 4).await.unwrap();
    assert_eq!(stream.request_id(), &json!("s"));
    tokio::time::sleep(IDLE * 3).await;
    assert_eq!(server.running(), 1);
    drop(stream);
    server.until("it sleeps", |s| s.running() == 0).await;

    // And a connection that only listens.
    let relay = pool.lease(&config, 0, server.connector(), true);
    connect(&relay).await;
    tokio::time::sleep(IDLE * 3).await;
    assert_eq!(server.running(), 1);
    assert!(relay.is_healthy().await);
    server.last().dead.store(true, Ordering::SeqCst);
    // It missed something, so it has to start over.
    assert!(!relay.is_healthy().await);
    relay.close().await.unwrap();
    assert!(lease.is_healthy().await);
}

#[tokio::test]
async fn an_update_while_it_slept_reaches_every_client() {
    let (pool, server, config) = (pool(), Server::new(), config(false, true));
    let a = pool.lease(&config, 0, server.connector(), false);
    let b = pool.lease(&config, 0, server.connector(), false);
    connect(&a).await;
    connect(&b).await;
    let (heard_a, heard_b) = (hear(&a), hear(&b));
    assert_eq!(tools(&a).await.len(), 3);
    server.until("it sleeps", |s| s.running() == 0).await;
    *server.tools.lock() = vec!["new".into()];
    assert_eq!(tools(&b).await.len(), 3);
    ok(&a, "tools/call", json!({"name": "a"})).await;
    server
        .until("they know", |_| heard_b.lock().len() == 1)
        .await;
    assert_eq!(heard_a.lock().len(), 1);
    assert_eq!(heard_b.lock()[0].method, "notifications/tools/list_changed");
    assert_eq!(tools(&b).await, ["new"]);

    // The server says it itself.
    *server.tools.lock() = vec!["newer".into()];
    let process = server.last();
    process.say("notifications/tools/list_changed", json!({}));
    server
        .until("they know", |_| heard_b.lock().len() == 2)
        .await;
    assert_eq!(tools(&b).await, ["newer"]);
}

#[tokio::test]
async fn progress_and_cancellation_stay_with_their_client() {
    let (pool, server, config) = (pool(), Server::new(), config(true, false));
    let a = pool.lease(&config, 0, server.connector(), false);
    let b = pool.lease(&config, 0, server.connector(), false);
    connect(&a).await;
    connect(&b).await;
    let (heard_a, heard_b) = (hear(&a), hear(&b));
    let call = |lease: &Arc<Lease>| {
        let lease = lease.clone();
        let params = json!({"name": "slow", "_meta": {"progressToken": 7}});
        tokio::spawn(async move {
            lease
                .send_request(request(json!(5), "tools/call", params))
                .await
        })
    };
    let (call_a, call_b) = (call(&a), call(&b));
    server
        .until("both run", |s| s.count("tools/call") == 2)
        .await;
    let calls = server.all("tools/call");
    assert_ne!(calls[0].id, calls[1].id);
    let token =
        |call: &JsonRpcRequest| call.params.clone().unwrap()["_meta"]["progressToken"].clone();
    assert_ne!(token(&calls[0]), token(&calls[1]));
    for call in &calls {
        let params = json!({"progressToken": token(call), "progress": 1});
        server.last().say("notifications/progress", params);
    }
    server
        .last()
        .say("notifications/progress", json!({"progressToken": 7}));
    for heard in [&heard_a, &heard_b] {
        let heard = heard.lock();
        assert_eq!(heard.len(), 1);
        assert_eq!(heard[0].params.as_ref().unwrap()["progressToken"], 7);
    }
    server.last().say("notifications/message", json!({}));
    assert_eq!((heard_a.lock().len(), heard_b.lock().len()), (2, 2));

    let cancel = |id: Value| {
        let params = json!({ "requestId": id });
        JsonRpcRequest::new(None, "notifications/cancelled".into(), Some(params))
    };
    a.send_request(cancel(json!(99))).await.unwrap();
    assert_eq!(server.count("notifications/cancelled"), 0);
    a.send_request(cancel(json!(5))).await.unwrap();
    let cancelled = server.all("notifications/cancelled");
    assert_eq!(cancelled.len(), 1);
    let named = cancelled[0].params.clone().unwrap()["requestId"].clone();
    assert!(named
        .as_str()
        .unwrap()
        .starts_with(&format!("lr-{}-", a.id)));

    // A client that leaves takes its own call along.
    a.close().await.unwrap();
    assert!(call_a.await.unwrap().is_err());
    assert_eq!(server.count("notifications/cancelled"), 2);
    assert!(!call_b.is_finished());
    server.release.notify_waiters();
    let answer = call_b.await.unwrap().unwrap();
    assert_eq!(answer.id, json!(5));
    assert!(b.upstream.progress.lock().is_empty());
}

#[tokio::test]
async fn a_resource_is_left_when_the_last_client_leaves_it() {
    let (pool, server, config) = (pool(), Server::new(), config(true, false));
    let a = pool.lease(&config, 0, server.connector(), false);
    let b = pool.lease(&config, 0, server.connector(), false);
    for lease in [&a, &b] {
        connect(lease).await;
        ok(lease, "resources/subscribe", json!({"uri": "x:1"})).await;
    }
    ok(&a, "resources/unsubscribe", json!({"uri": "x:1"})).await;
    assert_eq!(server.count("resources/unsubscribe"), 0);
    b.close().await.unwrap();
    server
        .until("left", |s| s.count("resources/unsubscribe") == 1)
        .await;
}

#[tokio::test]
async fn a_server_that_fails_is_replaced_without_ending_other_calls() {
    let (pool, server, config) = (pool(), Server::new(), config(true, false));
    let a = pool.lease(&config, 0, server.connector(), false);
    let b = pool.lease(&config, 0, server.connector(), false);
    connect(&a).await;
    connect(&b).await;
    let slow = {
        let b = b.clone();
        tokio::spawn(async move { ok(&b, "tools/call", json!({"name": "slow"})).await })
    };
    server
        .until("it works", |s| s.count("tools/call") == 1)
        .await;
    // Busy, not broken.
    let read = || request(json!(1), "resources/read", json!({"uri": "x:1"}));
    assert!(a.send_request(read()).await.is_err());
    ok(&a, "tools/call", json!({"name": "a"})).await;
    assert_eq!(server.started(), 1);
    server.release.notify_one();
    slow.await.unwrap();
    // Nothing else runs, so it hangs.
    assert!(a.send_request(read()).await.is_err());
    server.until("it is gone", |s| s.running() == 0).await;
    ok(&a, "tools/call", json!({"name": "a"})).await;
    assert_eq!(server.started(), 2);
    // A process that died is started again.
    server.last().dead.store(true, Ordering::SeqCst);
    ok(&b, "tools/call", json!({"name": "a"})).await;
    assert_eq!(server.started(), 3);
}

#[tokio::test]
async fn a_server_that_does_not_start_is_reported_and_checked_again() {
    let (pool, server, config) = (pool(), Server::new(), config(false, true));
    server.broken.store(true, Ordering::SeqCst);
    let lease = pool.lease(&config, 0, server.connector(), false);
    let error = ServerPool::check(&lease).await.unwrap_err();
    assert!(error.to_string().contains("no such program"));
    server.broken.store(false, Ordering::SeqCst);
    ServerPool::check(&lease).await.unwrap();
    assert!(pool.may_sleep_on(&config, 0));
    server.until("it sleeps", |s| s.running() == 0).await;
    server.broken.store(true, Ordering::SeqCst);
    let call = request(json!(1), "tools/call", json!({"name": "a"}));
    assert!(lease.send_request(call).await.is_err());
    // Its tools are known, yet the check has to look.
    assert!(!pool.may_sleep_on(&config, 0));
}

#[tokio::test]
async fn changed_settings_or_sign_ins_end_the_shared_connection() {
    let (pool, server, mut config) = (pool(), Server::new(), config(true, true));
    let old = pool.lease(&config, 0, server.connector(), false);
    connect(&old).await;
    assert_eq!(server.running(), 1);
    let signed_in = pool.lease(&config, 1, server.connector(), false);
    server.until("the old one ends", |s| s.running() == 0).await;
    assert!(!old.is_healthy().await);
    let call = || request(json!(1), "tools/call", json!({"name": "a"}));
    assert!(matches!(
        old.send_request(call()).await,
        Err(AppError::McpSessionExpired)
    ));
    connect(&signed_in).await;
    assert!(!pool.may_sleep_on(&config, 0));

    config.sleep_after_minutes = None;
    let changed = pool.lease(&config, 1, server.connector(), false);
    connect(&changed).await;
    assert!(!signed_in.is_healthy().await);
    pool.forget(&config.id);
    assert!(!changed.is_healthy().await);
    server.until("all end", |s| s.running() == 0).await;
}

#[tokio::test]
async fn a_new_protocol_revision_makes_sessions_connect_again() {
    let (pool, server, config) = (pool(), Server::new(), config(false, true));
    let lease = pool.lease(&config, 0, server.connector(), false);
    connect(&lease).await;
    tools(&lease).await;
    server.until("it sleeps", |s| s.running() == 0).await;
    server.stateless.store(true, Ordering::SeqCst);
    let call = || request(json!(1), "tools/call", json!({"name": "a"}));
    assert!(matches!(
        lease.send_request(call()).await,
        Err(AppError::McpSessionExpired)
    ));
    assert!(!lease.is_healthy().await);
    assert_eq!(server.count("tools/call"), 0);
    let again = pool.lease(&config, 0, server.connector(), false);
    connect(&again).await;
    let initialize = request(json!(1), "initialize", json!({}));
    assert!(again
        .send_request(initialize)
        .await
        .unwrap()
        .error
        .is_some());
    assert!(again.send_request(call()).await.unwrap().error.is_none());
    // Lists we read ourselves are complete requests of the revision.
    let list = server.all("tools/list").pop().unwrap().params.unwrap();
    assert!(list["_meta"].get(meta_keys::PROTOCOL_VERSION).is_some());
}

#[tokio::test]
async fn a_client_that_gives_up_does_not_waste_the_start() {
    let (pool, server, config) = (pool(), Server::new(), config(true, false));
    let lease = pool.lease(
        &config,
        0,
        {
            let connector = server.connector();
            Arc::new(move || {
                let connecting = connector();
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    connecting.await
                })
            })
        },
        false,
    );
    let list = request(json!(1), "tools/list", json!({}));
    let impatient = lease.send_request(list);
    assert!(tokio::time::timeout(Duration::from_millis(20), impatient)
        .await
        .is_err());
    connect(&lease).await;
    assert_eq!(server.started(), 1);
}
