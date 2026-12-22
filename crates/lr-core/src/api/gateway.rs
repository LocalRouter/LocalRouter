//! Reaching the server's gateway through the control API, so a UI's own
//! "Try it out" works against a server whose gateway accepts connections
//! from its own machine only.

use std::sync::{Arc, LazyLock};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use futures::StreamExt;
use lr_control::{Grant, TOKEN_HEADER};
use lr_server::GatewayConnection;

use super::routes::{failure, missing, Stop};
use super::{Caller, ControlApi};

const NEEDED: [Grant; 2] = [Grant::Configuration, Grant::Secrets];

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("a client without options builds")
});

/// Headers that belong to one connection, not to the message.
const CONNECTION_HEADERS: [HeaderName; 8] = [
    header::CONNECTION,
    header::HOST,
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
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
    headers.remove(TOKEN_HEADER);
    headers
}

pub(super) async fn forward(
    State(api): State<Arc<ControlApi>>,
    Extension(Stop(stop)): Extension<Stop>,
    ConnectInfo(connection): ConnectInfo<GatewayConnection>,
    caller: Caller,
    request: Request,
) -> Response {
    let mut tokens_changed = api.tokens_changed.subscribe();
    // The token may have changed since it was checked.
    tokens_changed.mark_changed();
    let token = super::routes::token(request.headers())
        .unwrap_or_default()
        .to_string();
    if !caller.may(&NEEDED) {
        return missing(&caller, &NEEDED);
    }
    let Some(address) = address(&api) else {
        return failure(StatusCode::BAD_GATEWAY, "The gateway is not running");
    };
    let target = request.uri().path_and_query().map_or("", |t| t.as_str());
    let path = target.strip_prefix(lr_control::GATEWAY_PATH);
    let url = format!("{address}{}", path.unwrap_or("/"));
    let (parts, body) = request.into_parts();
    let answer = HTTP
        .request(parts.method, url)
        .headers(message_headers(parts.headers))
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(e) => {
            return failure(
                StatusCode::BAD_GATEWAY,
                format!("The gateway does not answer: {e}"),
            )
        }
    };
    let status = answer.status();
    let headers = message_headers(answer.headers().clone());
    let body = answer.bytes_stream().take_until(async move {
        // An MCP event stream stays open, so it outlives what is allowed
        // unless it is ended.
        let allowed = || {
            let caller = api.authenticate(&token, connection.peer.ip());
            caller.is_some_and(|caller| caller.may(&NEEDED))
        };
        let revoked = async {
            while tokens_changed.changed().await.is_ok() {
                if !allowed() {
                    return;
                }
            }
        };
        tokio::select! {
            () = stop.cancelled() => {}
            () = revoked => {}
        }
    });
    (status, headers, Body::from_stream(body)).into_response()
}

fn address(api: &ControlApi) -> Option<String> {
    let port = api
        .app
        .try_state::<Arc<lr_server::ServerManager>>()?
        .get_actual_port()?;
    let host = api.config.get().server.host;
    let ip: std::net::IpAddr = host.parse().ok()?;
    let ip = match ip {
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        ip if ip.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
        ip => ip,
    };
    Some(format!("http://{}", std::net::SocketAddr::new(ip, port)))
}
