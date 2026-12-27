//! MCP WebSocket notification routes
//!
//! Provides real-time notification forwarding from MCP servers to external clients.
//! Clients connect via WebSocket and receive notifications for servers they have access to.

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use futures::{sink::SinkExt, stream::StreamExt};
use serde_json::json;
use std::{future::Future, time::Duration};
use tokio_util::sync::CancellationToken;

use super::helpers::{check_mcp_access_with_state, get_enabled_client_from_manager};
use crate::middleware::client_auth::ClientAuthContext;
use crate::middleware::error::ApiErrorResponse;
use crate::privacy::check_mcp_ingress;
use crate::state::AppState;
use crate::ServerShutdown;

/// WebSocket upgrade handler for MCP notifications
///
/// Establishes a WebSocket connection for receiving real-time notifications
/// from MCP servers. Clients are authenticated and only receive notifications
/// from servers they have access to.
///
/// # WebSocket Protocol
/// - Server → Client: JSON-RPC notification messages
/// - Format: `{"server_id": "...", "notification": {...}}`
/// - Client → Server: Ping/Pong for keepalive (text "ping" expects "pong")
///
/// # Authentication
/// Uses bearer token authentication (same as MCP gateway)
///
/// # Example
/// ```javascript
/// const ws = new WebSocket('ws://localhost:3625/ws', {
///   headers: { 'Authorization': 'Bearer lr-your-token' }
/// });
/// ws.onmessage = (event) => {
///   const {server_id, notification} = JSON.parse(event.data);
///   console.log(`Notification from ${server_id}:`, notification);
/// };
/// ```
#[utoipa::path(
    get,
    path = "/ws",
    tag = "mcp",
    params(("Mcp-Session-Id" = Option<String>, Header, description = "HTTP MCP session whose notifications this socket receives")),
    responses(
        (status = 400, description = "Invalid MCP session header", body = crate::types::ErrorResponse),
        (status = 101, description = "WebSocket upgrade successful"),
        (status = 401, description = "Unauthorized", body = crate::types::ErrorResponse),
        (status = 403, description = "Forbidden - direct MCP access disabled", body = crate::types::ErrorResponse)
    ),
    security(
        ("bearer" = [])
    )
)]
pub async fn mcp_websocket_handler(
    State(state): State<AppState>,
    client_auth: Option<axum::Extension<ClientAuthContext>>,
    shutdown: Option<axum::Extension<ServerShutdown>>,
    ws: WebSocketUpgrade,
    headers: HeaderMap,
) -> Response {
    // Extract client_id from auth context
    let client_id = match client_auth {
        Some(ctx) => ctx.0.client_id.clone(),
        None => {
            return ApiErrorResponse::unauthorized("Missing authentication context")
                .into_response();
        }
    };

    // Get enabled client
    let client = match get_enabled_client_from_manager(&state, &client_id) {
        Ok(client) => client,
        Err(e) => return e.into_response(),
    };

    // Enforce client mode: block LLM-only and MCP-via-LLM clients from direct MCP access
    if let Err(e) = check_mcp_access_with_state(&state, &client) {
        return e.into_response();
    }

    // Empty upstream access is valid: built-in Skills and other virtual
    // servers are permission-checked by the gateway, just as on HTTP/SSE.
    let allowed_servers = client
        .mcp_permissions
        .allowed_server_ids(&state.config_manager.get().mcp_servers);

    tracing::info!(
        "WebSocket connection from client {} with access to {} server(s)",
        client_id,
        allowed_servers.len()
    );

    let session_key = match headers.get("mcp-session-id") {
        Some(header) => match header
            .to_str()
            .ok()
            .filter(|id| lr_mcp::gateway::types::is_valid_session_id(id))
        {
            Some(id) => lr_mcp::gateway::types::streamable_session_key(&client_id, id),
            None => {
                return ApiErrorResponse::bad_request("Invalid Mcp-Session-Id header")
                    .into_response()
            }
        },
        None => client_id.clone(),
    };
    let closing = shutdown.map_or_else(CancellationToken::new, |stop| stop.0 .0.child_token());
    // Upgrade to WebSocket
    ws.on_upgrade(move |socket| handle_websocket(socket, state, client_id, session_key, closing))
}

/// How long the client has to take the Close frame.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// Run `part` until the socket closes, and close the socket when it ends.
async fn until_closing(part: impl Future<Output = ()>, closing: &CancellationToken) {
    let _close = closing.clone().drop_guard();
    tokio::select! {
        biased;
        _ = closing.cancelled() => {}
        _ = part => {}
    }
}

/// Handle WebSocket connection for a specific client
///
/// Its parts end together: a socket that no longer delivers anything must not
/// stay open. The server cancels `closing` when it stops.
async fn handle_websocket(
    socket: WebSocket,
    state: AppState,
    client_id: String,
    session_key: String,
    closing: CancellationToken,
) {
    let (mut sender, mut receiver) = socket.split();

    // Subscribe to broadcast channel
    let mut notification_rx = state.mcp_notification_broadcast.subscribe();

    // Create channel for sending messages from multiple parts
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Message>();

    // Forward notifications from broadcast to send channel
    let forward_tx = tx.clone();
    let forward_client = client_id.clone();
    let forward = async move {
        loop {
            match notification_rx.recv().await {
                Ok((server_id, notification)) => {
                    // Apply current permissions, and keep built-in notifications
                    // scoped to the HTTP session this socket belongs to.
                    let Some(client) =
                        state
                            .client_manager
                            .get_client(&forward_client)
                            .filter(|client| {
                                client.credentials_active() && client.mcp_direct_enabled()
                            })
                    else {
                        break;
                    };
                    if check_mcp_ingress(&state, &forward_client).is_err() {
                        break;
                    }
                    let allowed = client
                        .mcp_permissions
                        .allowed_server_ids(&state.config_manager.get().mcp_servers);
                    let Some(origin) = lr_mcp::gateway::types::notification_target(
                        &server_id,
                        &session_key,
                        &allowed,
                    ) else {
                        continue;
                    };
                    if !origin.is_empty() && !allowed.iter().any(|id| id == origin) {
                        continue;
                    }

                    // Create notification message
                    let message = json!({
                        "server_id": origin,
                        "notification": notification,
                    });

                    let text = match serde_json::to_string(&message) {
                        Ok(t) => t,
                        Err(e) => {
                            tracing::error!("Failed to serialize notification: {}", e);
                            continue;
                        }
                    };

                    // Send to channel
                    if forward_tx.send(Message::Text(text.into())).is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("WS notification forwarder lagged, skipped {} messages", n);
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };

    // Handle incoming messages (ping/pong keepalive)
    let receive = async move {
        while let Some(message) = receiver.next().await {
            match message {
                Ok(Message::Text(text)) if text.as_str().trim() == "ping" => {
                    let _ = tx.send(Message::Text("pong".into()));
                }
                Ok(Message::Close(_)) => break,
                // JSON-RPC goes over HTTP; the WebSocket layer answers pings.
                Ok(_) => {}
                Err(e) => {
                    tracing::debug!("WebSocket receive error: {}", e);
                    break;
                }
            }
        }
    };

    // Send messages from channel to WebSocket
    let send = async {
        let write = async {
            while let Some(message) = rx.recv().await {
                if let Err(e) = sender.send(message).await {
                    tracing::debug!("WebSocket send error (client likely disconnected): {}", e);
                    break;
                }
            }
        };
        until_closing(write, &closing).await;
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, sender.send(Message::Close(None))).await;
    };

    tokio::join!(
        until_closing(forward, &closing),
        until_closing(receive, &closing),
        send,
    );

    tracing::info!("WebSocket connection closed for client {}", client_id);
}
