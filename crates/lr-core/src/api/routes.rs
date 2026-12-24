//! The control API's endpoints.

use std::sync::Arc;

use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use lr_control::{ApiError, Grant, Ping, ServerInfo, API_VERSION, SERVICE, TOKEN_HEADER};
use lr_server::GatewayConnection;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::info;

use super::{events, gateway, grants, ui, Caller, ControlApi};
use crate::dispatch;

/// Arguments may carry images and audio.
const MAX_ARGUMENTS: usize = 128 * 1024 * 1024;

pub(super) fn router(api: Arc<ControlApi>, stop: CancellationToken) -> Router {
    Router::new()
        .route(lr_control::PING_PATH, get(ping))
        .route(lr_control::INFO_PATH, get(server_info))
        .route(
            &format!("{}/{{command}}", lr_control::INVOKE_PATH),
            post(invoke).layer(DefaultBodyLimit::max(MAX_ARGUMENTS)),
        )
        .route(lr_control::EVENTS_PATH, get(events::stream))
        .route(
            &format!("{}/{{*path}}", lr_control::GATEWAY_PATH),
            any(gateway::forward),
        )
        // The pattern above does not match the gateway's root, its MCP.
        .route(
            &format!("{}/", lr_control::GATEWAY_PATH),
            any(gateway::forward),
        )
        .fallback(ui::serve)
        .layer(axum::Extension(Stop(stop)))
        .with_state(api)
}

/// Ends the listener's open streams.
#[derive(Clone)]
pub(super) struct Stop(pub CancellationToken);

pub(super) fn failure(status: StatusCode, error: impl Into<String>) -> Response {
    let error = error.into();
    (status, Json(ApiError { error })).into_response()
}

pub(super) fn token(headers: &HeaderMap) -> Option<&str> {
    if let Some(token) = headers.get(TOKEN_HEADER) {
        return token.to_str().ok();
    }
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// Rejects the request before its body is read.
impl FromRequestParts<Arc<ControlApi>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        api: &Arc<ControlApi>,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<GatewayConnection>>()
            .map(|ConnectInfo(connection)| connection.peer.ip())
            .ok_or_else(|| failure(StatusCode::INTERNAL_SERVER_ERROR, "Unknown peer"))?;
        token(&parts.headers)
            .and_then(|token| api.authenticate(token, peer))
            .ok_or_else(|| {
                info!(%peer, "Control request without a valid token");
                failure(StatusCode::UNAUTHORIZED, "The access token is not valid")
            })
    }
}

pub(super) fn missing(caller: &Caller, needed: &[Grant]) -> Response {
    let missing: Vec<&str> = needed
        .iter()
        .filter(|grant| !caller.may(&[**grant]))
        .map(|grant| grant.name())
        .collect();
    failure(
        StatusCode::FORBIDDEN,
        format!(
            "The access token does not allow this (missing: {})",
            missing.join(", ")
        ),
    )
}

async fn ping() -> Json<Ping> {
    Json(Ping {
        service: SERVICE.into(),
        api_version: API_VERSION,
    })
}

pub fn host_name() -> String {
    // Phones call themselves "localhost"; the app knows better.
    if let Ok(name) = std::env::var("LOCALROUTER_DEVICE_NAME") {
        return name;
    }
    let name = gethostname::gethostname().to_string_lossy().into_owned();
    match name.trim_end_matches(".local") {
        "" => "LocalRouter".into(),
        name => name.to_string(),
    }
}

async fn server_info(caller: Caller) -> Json<ServerInfo> {
    Json(ServerInfo {
        api_version: API_VERSION,
        version: crate::VERSION.into(),
        name: host_name(),
        os: std::env::consts::OS.into(),
        machine: lr_utils::machine::id(),
        grants: caller.grants,
    })
}

async fn invoke(
    State(api): State<Arc<ControlApi>>,
    Path(command): Path<String>,
    caller: Caller,
    Json(args): Json<Value>,
) -> Response {
    let Some(spec) = dispatch::find(&command) else {
        return failure(
            StatusCode::NOT_FOUND,
            format!("This server does not know the command {command}"),
        );
    };
    // First without the arguments: judging those looks at stored credentials.
    if !caller.may(spec.grants) {
        return missing(&caller, spec.grants);
    }
    let needed = grants::needed(&api.app, spec, &args);
    if !caller.may(&needed) {
        return missing(&caller, &needed);
    }
    let observes = [Grant::Read, Grant::Monitor];
    if !needed.iter().all(|grant| observes.contains(grant)) {
        info!("Remote control: {} runs {command}", caller.name);
    }
    let json = [(header::CONTENT_TYPE, "application/json")];
    match dispatch::dispatch(&api.app, &command, args).await {
        Ok(result) => (json, result).into_response(),
        Err(error) => (StatusCode::UNPROCESSABLE_ENTITY, json, error.into_json()).into_response(),
    }
}
