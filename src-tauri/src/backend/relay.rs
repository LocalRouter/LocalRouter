//! Loopback addresses of this machine that lead to a remote server: its
//! gateway, and the end of a browser sign-in.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Router;
use lr_control::Client;
use lr_oauth::browser::loopback_callback;
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::warn;

use super::{Backend, Route};

/// How long the browser may take to return from a sign-in. LocalRouter
/// itself waits less.
const SIGN_IN: Duration = Duration::from_secs(15 * 60);

/// Belong to one connection, not to the message.
const CONNECTION_HEADERS: [HeaderName; 6] = [
    header::CONNECTION,
    header::HOST,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

fn message_headers(mut headers: HeaderMap) -> HeaderMap {
    for name in CONNECTION_HEADERS {
        headers.remove(name);
    }
    headers.remove("keep-alive");
    headers
}

fn failure(status: StatusCode, message: &str) -> Response {
    (
        status,
        axum::Json(json!({ "error": { "message": message } })),
    )
        .into_response()
}

/// Lets the app's window, which has another origin, read every answer.
fn readable(mut response: Response) -> Response {
    let any = HeaderValue::from_static("*");
    let headers = response.headers_mut();
    headers.remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, any.clone());
    headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, any);
    response
}

fn preflight(request: &Request) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE"),
    );
    // `*` would not include Authorization.
    if let Some(asked) = request
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked.clone());
    }
    response
}

#[derive(Clone)]
struct Gateway {
    /// Of the current server.
    route: watch::Receiver<Route>,
    /// Only the app knows it, so nothing else on this machine gets to the
    /// server through here.
    secret_path: Arc<str>,
}

async fn to_gateway(State(gateway): State<Gateway>, request: Request) -> Response {
    let target = request.uri().path_and_query().map_or("/", |p| p.as_str());
    let path = match target.strip_prefix(&*gateway.secret_path) {
        Some("") => "/".to_string(),
        Some(query) if query.starts_with('?') => format!("/{query}"),
        Some(path) if path.starts_with('/') => path.to_string(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if request.method() == Method::OPTIONS {
        return readable(preflight(&request));
    }
    let client = match &*gateway.route.borrow() {
        Route::Remote(client) => client.clone(),
        _ => {
            let message = "Not connected to the server";
            return readable(failure(StatusCode::BAD_GATEWAY, message));
        }
    };
    readable(forward(&client, &path, request).await)
}

async fn forward(client: &Client, path: &str, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let answer = client
        .gateway(parts.method, path)
        .headers(message_headers(parts.headers))
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await;
    match answer {
        Ok(answer) => (
            answer.status(),
            message_headers(answer.headers().clone()),
            Body::from_stream(answer.bytes_stream()),
        )
            .into_response(),
        Err(e) => {
            warn!("The server's gateway does not answer: {e}");
            failure(StatusCode::BAD_GATEWAY, "The server does not answer")
        }
    }
}

/// Serves the current server's gateway on this machine until the app exits.
pub(super) struct GatewayRelay {
    address: SocketAddr,
    secret_path: String,
    #[cfg(any(target_os = "ios", test))]
    serving: tokio::task::JoinHandle<()>,
}

impl GatewayRelay {
    pub async fn start(route: watch::Receiver<Route>) -> std::io::Result<Self> {
        let secret_path = format!("/{}", uuid::Uuid::new_v4().simple());
        let any_port = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        Self::serve(route, any_port, secret_path).await
    }

    async fn serve(
        route: watch::Receiver<Route>,
        address: SocketAddr,
        secret_path: String,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let app = Router::new().fallback(to_gateway).with_state(Gateway {
            route,
            secret_path: secret_path.as_str().into(),
        });
        let _serving = tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                warn!("Requests to the server's gateway stopped working: {e}");
            }
        });
        Ok(Self {
            address,
            secret_path,
            #[cfg(any(target_os = "ios", test))]
            serving: _serving,
        })
    }

    /// Base URL, without a trailing slash.
    pub fn url(&self) -> String {
        format!("http://{}{}", self.address, self.secret_path)
    }

    /// Serve again if the port no longer answers, because iOS takes the ports
    /// of an app it suspends. Under the same URL, which open pages keep, as
    /// long as nobody else took the port.
    #[cfg(any(target_os = "ios", test))]
    pub async fn revive(&mut self, route: watch::Receiver<Route>) -> std::io::Result<()> {
        // Any answer will do, and without the secret path it is a 404.
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(std::io::Error::other)?;
        let probe = client.get(format!("http://{}/", self.address)).send();
        if probe.await.is_ok() {
            return Ok(());
        }
        // Its task was already waited for if the last attempt found no port.
        if !self.serving.is_finished() {
            self.serving.abort();
            // Waits until the old socket is closed.
            let _ = (&mut self.serving).await;
        }
        let secret_path = self.secret_path.clone();
        *self = match Self::serve(route.clone(), self.address, secret_path.clone()).await {
            Ok(relay) => relay,
            Err(e) => {
                warn!("Port {} is taken: {e}", self.address.port());
                let any_port = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
                Self::serve(route, any_port, secret_path).await?
            }
        };
        Ok(())
    }
}

#[derive(Deserialize)]
struct CallbackAnswer {
    status: u16,
    html: String,
}

/// Port of this machine the sign-in at `auth_url` returns to, if any.
fn return_port(auth_url: &str) -> Option<u16> {
    let url = reqwest::Url::parse(auth_url).ok()?;
    let (_, redirect) = url.query_pairs().find(|(name, _)| name == "redirect_uri")?;
    loopback_callback(&redirect).map(|(port, _)| port)
}

/// Wait for the browser to return from the sign-in at `auth_url`, and hand
/// what it brings to the server. `None` if it does not return to this
/// machine.
pub(super) async fn await_sign_in(
    backend: Arc<Backend>,
    auth_url: &str,
) -> Option<std::io::Result<tokio::task::JoinHandle<()>>> {
    let port = return_port(auth_url)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listener = match TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(e) => return Some(Err(e)),
    };
    let app = Router::new().fallback(move |request: Request| {
        let backend = backend.clone();
        async move {
            if request.method() != Method::GET || !request.uri().path().ends_with("/callback") {
                return StatusCode::NOT_FOUND.into_response();
            }
            let url = format!("http://localhost:{port}{}", request.uri());
            let answer: Result<CallbackAnswer, String> = backend
                .call("oauth_relay_callback", json!({ "callbackUrl": url }))
                .await;
            match answer {
                Ok(answer) => {
                    let status = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::OK);
                    (status, Html(answer.html)).into_response()
                }
                Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
            }
        }
    });
    Some(Ok(tokio::spawn(async move {
        // Ends the wait, or replaced by the next sign-in.
        let _ = tokio::time::timeout(SIGN_IN, axum::serve(listener, app)).await;
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_return_port_comes_from_the_sign_in_address() {
        let codex = "https://auth.example.com/authorize?client_id=x&redirect_uri=\
                     http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&state=s";
        assert_eq!(return_port(codex), Some(1455));
        for other in [
            "https://github.com/login/device",
            "https://a.example/?redirect_uri=https%3A%2F%2Fb.example%2Fcallback",
        ] {
            assert_eq!(return_port(other), None, "{other}");
        }
    }

    #[tokio::test]
    async fn only_the_app_reaches_the_gateway_and_it_can_read_failures() {
        let (_route, receiver) = watch::channel(Route::Unavailable("away".into()));
        let base = GatewayRelay::start(receiver).await.unwrap().url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let root = base.rsplit_once('/').unwrap().0;
        let outside = http.get(format!("{root}/v1/models")).send().await.unwrap();
        assert_eq!(outside.status(), 404);

        let preflight = http
            .request(reqwest::Method::OPTIONS, format!("{base}/v1/models"))
            .header("access-control-request-headers", "authorization")
            .send()
            .await
            .unwrap();
        assert!(preflight.status().is_success());
        assert_eq!(
            preflight.headers()["access-control-allow-headers"],
            "authorization"
        );

        let answer = http.get(format!("{base}/v1/models")).send().await.unwrap();
        assert_eq!(answer.status(), 502);
        assert_eq!(answer.headers()["access-control-allow-origin"], "*");
    }

    async fn answers(url: &str) -> bool {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        http.get(url).send().await.is_ok()
    }

    /// What iOS does to a suspended app.
    async fn take_port(relay: &mut GatewayRelay) {
        relay.serving.abort();
        let _ = (&mut relay.serving).await;
    }

    #[tokio::test]
    async fn a_relay_that_lost_its_port_comes_back_under_the_same_address() {
        let (_route, receiver) = watch::channel(Route::Unavailable("away".into()));
        let mut relay = GatewayRelay::start(receiver.clone()).await.unwrap();
        let url = relay.url();

        relay.revive(receiver.clone()).await.unwrap();
        assert!(!relay.serving.is_finished(), "a working one is left alone");

        take_port(&mut relay).await;
        assert!(!answers(&url).await);
        relay.revive(receiver.clone()).await.unwrap();
        assert_eq!(relay.url(), url);
        assert!(answers(&url).await);
    }

    #[tokio::test]
    async fn a_relay_whose_port_was_taken_moves() {
        let (_route, receiver) = watch::channel(Route::Unavailable("away".into()));
        let mut relay = GatewayRelay::start(receiver.clone()).await.unwrap();
        let url = relay.url();
        take_port(&mut relay).await;
        // Accepts a connection and answers nothing.
        let _other = TcpListener::bind(relay.address).await.unwrap();

        relay.revive(receiver).await.unwrap();
        assert_ne!(relay.url(), url);
        assert!(answers(&relay.url()).await);
    }

    #[tokio::test]
    async fn requests_arrive_with_the_token_and_their_own_authorization() {
        let server = Router::new().fallback(|request: Request| async move {
            let header = |name: &str| {
                let value = request.headers().get(name);
                value.map(|v| v.to_str().unwrap().to_string())
            };
            axum::Json(json!({
                "uri": request.uri().to_string(),
                "authorization": header("authorization"),
                "token": header(lr_control::TOKEN_HEADER),
            }))
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async { axum::serve(listener, server).await });
        let client = Client::new(&lr_control::Target {
            url,
            token: "lrc-1".into(),
            fingerprint: None,
        })
        .unwrap();
        let (_route, receiver) = watch::channel(Route::Remote(client));
        let base = GatewayRelay::start(receiver).await.unwrap().url();
        let seen: serde_json::Value = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{base}/?sessionId=a%20b"))
            .bearer_auth("client-key")
            .body("{}")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            seen,
            json!({
                "uri": "/control/v1/gateway/?sessionId=a%20b",
                "authorization": "Bearer client-key",
                "token": "lrc-1",
            })
        );
    }
}
