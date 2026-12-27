//! The control API on the gateway's port, through whatever the gateway does.

mod common;

use std::time::{Duration, Instant};

use common::{call, free_port, new_home};
use lr_control::{
    Client, ClientError, EndpointFile, EventOptions, Target, HEARTBEAT_EVENT, TOKEN_HEADER,
};
use lr_core::api::{ControlOptions, UiAssets, UiFile};
use lr_core::Core;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

struct Page;

impl UiAssets for Page {
    fn get(&self, path: &str) -> Option<UiFile> {
        (path == "index.html").then(|| UiFile {
            bytes: b"the page".as_slice().into(),
            mime: "text/html".into(),
        })
    }
}

fn client(url: &str, token: &str, fingerprint: Option<&str>) -> Client {
    Client::new(&Target {
        url: url.into(),
        token: token.into(),
        fingerprint: fingerprint.map(str::to_string),
    })
    .unwrap()
}

async fn invoke(client: &Client, command: &str, args: Value) -> Value {
    let result = client.invoke(command, &args).await;
    serde_json::from_str(&result.unwrap_or_else(|e| panic!("{command}: {e:?}"))).unwrap()
}

async fn until<F: std::future::Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// An address of this machine other than loopback, if it has one.
fn outside() -> Option<std::net::IpAddr> {
    let all = if_addrs::get_if_addrs().unwrap();
    let mut others = all
        .iter()
        .filter(|i| !i.is_loopback() && !i.is_link_local());
    others.find(|i| i.ip().is_ipv4()).map(|i| i.ip())
}

#[test]
fn it_shares_the_gateways_port_and_outlasts_the_gateway() {
    let outside = outside();
    let home = new_home(|config| {
        config.server.additional_hosts = outside.iter().map(ToString::to_string).collect();
    });
    let port = home.gateway;
    let core = Core::start(ControlOptions {
        required: true,
        ui: Some(std::sync::Arc::new(Page)),
        ..Default::default()
    })
    .unwrap();
    let endpoint = EndpointFile::read(&home.dir).unwrap();
    assert_eq!(endpoint.url, format!("http://127.0.0.1:{port}"));
    let settings = call(&core, "get_control_settings", json!({}));
    assert_eq!(settings["separate"], false);
    let fingerprint = settings["fingerprint"].as_str().unwrap().to_string();
    let public = outside.unwrap_or([127, 0, 0, 1].into());
    assert_eq!(
        settings["urls"],
        json!([format!("https://{public}:{port}")])
    );

    let ui = tokio::runtime::Runtime::new().unwrap();
    let http = reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = endpoint.url.clone();
    let get = |url: String| {
        let http = http.clone();
        async move { http.get(url).send().await.unwrap() }
    };
    ui.block_on(async {
        let local = client(&base, &endpoint.token, None);
        let secure = client(&format!("https://{public}:{port}"), &endpoint.token, Some(&fingerprint));
        assert_eq!(local.info().await.unwrap().version, lr_core::VERSION);
        secure.info().await.unwrap();

        // The gateway is where it was, also with HTTPS, and keeps its own.
        for url in [base.clone(), format!("https://{public}:{port}")] {
            assert_eq!(get(format!("{url}/health")).await.text().await.unwrap(), "ok");
            assert_eq!(get(format!("{url}/v1/models")).await.status(), 401);
            assert_eq!(get(format!("{url}/controls")).await.status(), 401);
        }
        // The page has a path of its own.
        let there = get(format!("{base}/control")).await;
        assert_eq!(there.headers()["location"], "/control/");
        let page = get(format!("{base}/control/")).await;
        assert!(page.headers().contains_key("content-security-policy"));
        assert_eq!(page.text().await.unwrap(), "the page");
        assert_eq!(get(format!("{base}/control/none")).await.status(), 404);

        // The gateway answers every website, the control API none.
        let asks = |path: &str| {
            let request = http.request(reqwest::Method::OPTIONS, format!("{base}{path}"));
            let request = request.header("origin", "https://example.com");
            request.header("access-control-request-method", "POST").send()
        };
        let allowed = "access-control-allow-origin";
        assert!(asks("/v1/models").await.unwrap().headers().contains_key(allowed));
        let refused = asks("/control/v1/invoke/get_config").await.unwrap();
        assert!(!refused.headers().contains_key(allowed));

        // A gateway key is no access token, and the other way round.
        let key = invoke(&local, "get_internal_test_token", json!({})).await;
        let with_key = client(&base, key.as_str().unwrap(), None);
        assert_eq!(with_key.info().await.unwrap_err(), ClientError::Unauthorized);
        let models = http.get(format!("{base}/v1/models")).bearer_auth(&endpoint.token);
        assert_eq!(models.send().await.unwrap().status(), 401);

        // From elsewhere, models may do without encryption and control not.
        if outside.is_some() {
            let plain = format!("http://{public}:{port}");
            assert_eq!(get(format!("{plain}/health")).await.status(), 200);
            let info = http.get(format!("{plain}/control/v1/info"));
            let info = info.header(TOKEN_HEADER, &endpoint.token).send().await.unwrap();
            assert_eq!(info.status(), 403);
            let page = get(format!("{plain}/control/?a=b")).await;
            let secure = format!("https://{public}:{port}/control/?a=b");
            assert_eq!(page.headers()["location"], secure.as_str());
        }

        // Who opens a connection and says nothing yet keeps no one waiting.
        let mut early = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert_eq!(get(format!("{base}/health")).await.status(), 200);
        early.write_all(b"GET /health HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n").await.unwrap();
        let mut answer = String::new();
        early.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");

        // One stream of events sees the gateway stop and start again.
        let (seen, mut events) = mpsc::unbounded_channel();
        let follower = local.clone();
        let stream = tokio::spawn(async move {
            let on_event = move |event: lr_control::ServerEvent| {
                let _ = seen.send((event.event, event.payload.get().to_string()));
            };
            follower.events(EventOptions::default(), on_event).await
        });
        let mut next = async |wanted: (&str, &str)| {
            let find = async {
                loop {
                    let (event, payload) = events.recv().await.expect("the stream is open");
                    if event == wanted.0 && (wanted.1.is_empty() || payload == wanted.1) {
                        return;
                    }
                }
            };
            let found = tokio::time::timeout(Duration::from_secs(20), find).await;
            found.unwrap_or_else(|_| panic!("no {wanted:?}"));
        };
        next((HEARTBEAT_EVENT, "")).await;
        for _ in 0..3 {
            invoke(&local, "stop_server", json!({})).await;
            next(("server-status-changed", "\"stopped\"")).await;
            until("control went with the gateway", || async { secure.info().await.is_ok() }).await;
            let stopped = get(format!("{base}/v1/models")).await;
            assert_eq!(stopped.status(), 503);
            assert!(stopped.text().await.unwrap().contains("stopped"));
            assert_eq!(get(format!("{base}/control/")).await.status(), 200);
            let settings = invoke(&local, "get_control_settings", json!({})).await;
            assert_eq!(settings["error"], Value::Null);
            let gateway = local.gateway(reqwest::Method::GET, "/health").send().await;
            assert_eq!(gateway.unwrap().status(), 502);

            invoke(&local, "start_server", json!({})).await;
            next(("server-status-changed", "\"running\"")).await;
            // On the connection that was told the gateway is off, too.
            assert_eq!(get(format!("{base}/health")).await.status(), 200);
            secure.info().await.unwrap();
        }
        assert!(!stream.is_finished());

        // A port the gateway cannot have is refused: no one could connect to
        // take it back. Other settings of the same port are not.
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = taken.local_addr().unwrap().port();
        let args = json!({ "port": busy });
        let refused = local.invoke("update_server_config", &args).await.unwrap_err();
        assert!(format!("{refused:?}").contains(&busy.to_string()), "{refused:?}");
        let config = invoke(&local, "get_server_config", json!({})).await;
        assert_eq!(config["port"], port);
        assert_eq!(get(format!("{base}/health")).await.status(), 200);
        let hosts = config["listen_hosts"].clone();
        let same = json!({ "port": port, "listenHosts": hosts, "enableCors": true });
        invoke(&local, "update_server_config", same).await;
        drop(taken);

        // The gateway moves, and control with it.
        let elsewhere = free_port();
        invoke(&local, "update_server_config", json!({ "port": elsewhere })).await;
        let moved = client(&format!("http://127.0.0.1:{elsewhere}"), &endpoint.token, None);
        until("control did not move", || async { moved.info().await.is_ok() }).await;
        let ended = tokio::time::timeout(Duration::from_secs(20), stream).await;
        assert!(matches!(ended.unwrap().unwrap(), ClientError::Unreachable(_)));
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
        until("it is not found", || async {
            let found = EndpointFile::read(&home.dir);
            found.is_some_and(|e| e.url == format!("http://127.0.0.1:{elsewhere}"))
        })
        .await;

        // To a port of its own and back.
        let own = free_port();
        let update = |separate: Option<bool>| {
            let mut args = json!({ "enabled": true, "hosts": ["127.0.0.1"], "port": own, "tls": "self_signed" });
            if let Some(separate) = separate {
                args["separate"] = separate.into();
            }
            args
        };
        let settings = invoke(&moved, "update_control_settings", update(Some(true))).await;
        assert_eq!(settings["urls"], json!([format!("https://127.0.0.1:{own}")]));
        assert_eq!(settings["fingerprint"], fingerprint.as_str());
        let separate = client(&format!("http://127.0.0.1:{own}"), &endpoint.token, None);
        separate.info().await.unwrap();
        assert!(moved.info().await.is_err());
        let root = get(format!("http://127.0.0.1:{own}/")).await;
        assert_eq!(root.headers()["location"], "/control/");
        assert_eq!(get(format!("http://127.0.0.1:{elsewhere}/health")).await.status(), 200);
        // A UI that does not know about the choice leaves it.
        let settings = invoke(&separate, "update_control_settings", update(None)).await;
        assert_eq!(settings["separate"], true);
        let settings = invoke(&separate, "update_control_settings", update(Some(false))).await;
        assert_eq!(settings["separate"], false);
        moved.info().await.unwrap();
        assert!(separate.info().await.is_err());

        // The gateway's certificate, once it has one.
        let tls = json!({ "listenHosts": ["127.0.0.1"], "hostname": null });
        let tls = invoke(&moved, "generate_gateway_tls_certificate", tls).await;
        invoke(&moved, "update_server_config", json!({ "tls": tls })).await;
        until("the certificate is still the old one", || async {
            let settings = moved.invoke("get_control_settings", &json!({})).await;
            settings.is_ok_and(|s| !s.contains(&fingerprint))
        })
        .await;
        let settings = invoke(&moved, "get_control_settings", json!({})).await;
        let now = settings["fingerprint"].as_str().unwrap();
        let url = format!("https://127.0.0.1:{elsewhere}");
        client(&url, &endpoint.token, Some(now)).info().await.unwrap();
    });

    core.shutdown();
    assert_eq!(EndpointFile::read(&home.dir), None);
}
