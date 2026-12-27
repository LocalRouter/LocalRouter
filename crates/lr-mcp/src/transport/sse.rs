//! SSE (Server-Sent Events) transport for MCP
//!
//! Implements Streamable HTTP transport per MCP spec 2025-06-18:
//! - POST endpoint: Send client→server requests
//! - GET endpoint: Persistent SSE stream for server→client responses and notifications
//!
//! This provides bidirectional communication using HTTP + SSE.

use crate::protocol::{
    JsonRpcMessage, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, StreamingChunk,
};
use crate::transport::rpc_stream::{self, RpcStream, SseEventSplitter, StreamRegistry};
use crate::transport::Transport;
use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use lr_types::{AppError, AppResult};
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Cancel the background stream when connection setup fails or is cancelled.
struct ConnectingStream(Option<JoinHandle<()>>);

impl Drop for ConnectingStream {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

/// Global shared HTTP client with connection pooling
///
/// This client is shared across all SSE transports to reuse connections.
/// Configuration:
/// - 10 idle connections per host
/// - 60 second idle timeout
/// - 30 second request timeout
static HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .pool_max_idle_per_host(10)
        .pool_idle_timeout(Duration::from_secs(60))
        .timeout(Duration::from_secs(30))
        // Never follow redirects: every request carries the server's
        // configured credentials (bearer tokens, custom auth headers), and a
        // redirect could carry them to another host or downgrade to http.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("Failed to create global HTTP client")
});

/// Long-lived GET/subscription streams must not inherit the request deadline.
static STREAM_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("MCP stream HTTP client")
});

/// Resolve the `endpoint` event of the legacy SSE transport against the
/// configured server URL, accepting it only when it stays on the same origin.
///
/// Every later POST attaches the server's credentials, so an `endpoint`
/// naming another scheme, host or port would let a malicious or compromised
/// server redirect those credentials elsewhere and use LocalRouter as an
/// HTTP client against arbitrary (including internal) hosts.
pub(crate) fn resolve_endpoint(base_url: &str, endpoint: &str) -> Option<String> {
    let base = reqwest::Url::parse(base_url).ok()?;
    let resolved = base.join(endpoint).ok()?;
    let same_origin = resolved.scheme() == base.scheme()
        && resolved.host_str() == base.host_str()
        && resolved.port_or_known_default() == base.port_or_known_default();
    if same_origin {
        Some(resolved.to_string())
    } else {
        None
    }
}

/// Notification callback type for SSE transport
pub type SseNotificationCallback = Arc<dyn Fn(JsonRpcNotification) + Send + Sync>;

/// Resolve current auth before a request (`false`), or force a refresh after
/// an HTTP 401 (`true`). Long-lived connections must observe saved expiry and
/// browser reauthentication rather than retaining their original bearer token.
pub type AuthRefresher = Arc<
    dyn Fn(
            bool,
        )
            -> Pin<Box<dyn std::future::Future<Output = AppResult<HashMap<String, String>>> + Send>>
        + Send
        + Sync,
>;

/// Request headers shared with the background stream task, so refreshed
/// auth is used for stream reconnects too.
type SharedHeaders = Arc<RwLock<HashMap<String, String>>>;

/// SSE transport implementation
///
/// Implements Streamable HTTP per MCP spec:
/// - POST requests to send client→server messages
/// - Persistent GET SSE stream for server→client responses and notifications
///
/// The persistent SSE connection is established on connect() and maintained
/// for the lifetime of the transport.
pub struct SseTransport {
    /// Base URL of the MCP server (used for SSE connection)
    url: String,

    /// Message endpoint URL for POST requests (received from "endpoint" SSE event)
    /// If None, falls back to using `url` for POST requests
    message_endpoint: Arc<RwLock<Option<String>>>,

    /// Legacy Streamable HTTP session assigned by initialize (absent for modern MCP).
    session_id: Arc<RwLock<Option<String>>>,

    /// Starts a session-bound GET after the server accepts initialization.
    session_initialized: Arc<tokio::sync::Notify>,

    /// Exact server-selected version, including legacy revisions.
    negotiated_version: Arc<RwLock<Option<String>>>,

    /// HTTP client for sending requests
    client: Client,

    /// Custom headers to include in requests
    headers: SharedHeaders,

    /// Refreshes auth headers after a 401
    auth_refresher: Arc<RwLock<Option<AuthRefresher>>>,

    /// Pending requests waiting for responses
    /// Maps request ID to response sender
    pending: Arc<RwLock<HashMap<String, oneshot::Sender<JsonRpcResponse>>>>,

    /// Next request ID
    next_id: Arc<RwLock<u64>>,
    /// Wire ids of in-flight requests, for cancellations.
    wire_ids: Arc<super::WireIds>,
    /// Progress tokens of requests awaiting a stream-delivered answer.
    progress: Arc<super::ProgressTimers>,

    /// Whether the transport is closed
    closed: Arc<RwLock<bool>>,

    /// Notification callback
    notification_callback: Arc<RwLock<Option<SseNotificationCallback>>>,

    /// Request callback for server-initiated requests (sampling, elicitation, etc.)
    request_callback: Arc<RwLock<Option<crate::transport::RequestCallback>>>,

    /// Background task handle for SSE stream reader
    stream_task: Arc<RwLock<Option<JoinHandle<()>>>>,

    /// Open long-lived requests (see [`Transport::open_rpc_stream`]). Legacy
    /// servers may deliver their messages on the GET stream.
    streams: StreamRegistry,
}

/// Derive the standard MCP HTTP headers for an outgoing POST (SEP-2243).
///
/// `MCP-Protocol-Version` reflects the revision declared in the request's
/// `_meta` (injected by the session transport set for stateless backends),
/// falling back to the version negotiated during initialization.
/// `Mcp-Method`/`Mcp-Name` mirror the JSON-RPC body so 2026-07-28 servers and load balancers can route on the
/// operation without inspecting it; legacy servers ignore them.
fn mcp_request_headers(
    request: &JsonRpcRequest,
    negotiated_version: Option<&str>,
) -> Vec<(&'static str, String)> {
    let version = request
        .params
        .as_ref()
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get(crate::protocol::meta_keys::PROTOCOL_VERSION))
        .and_then(|v| v.as_str())
        .or(negotiated_version);

    let mut headers = vec![("Mcp-Method", request.method.clone())];
    // Initialization negotiates via its body. Sending an unsupported version
    // header here prevents strict HTTP servers from negotiating an older one.
    if let Some(version) = version.or_else(|| {
        (request.method != "initialize").then_some(crate::protocol::MCP_PROTOCOL_VERSION)
    }) {
        headers.push(("MCP-Protocol-Version", version.to_string()));
    }

    if let Some(name) = request
        .params
        .as_ref()
        .and_then(|p| p.get("name").or_else(|| p.get("uri")))
        .and_then(|v| v.as_str())
    {
        headers.push(("Mcp-Name", mcp_header_value(name)));
    }

    headers
}

/// A body value as an MCP header value: as is when it is visible ASCII
/// without surrounding whitespace, otherwise the `=?base64?…?=` sentinel
/// 2026-07-28 servers decode (an event or tool name may be any string, and
/// an HTTP header cannot carry most of them verbatim).
pub(crate) fn mcp_header_value(value: &str) -> String {
    use base64::Engine;
    let plain = value.bytes().all(|b| (0x20..0x7f).contains(&b))
        && value.trim() == value
        && !value.starts_with("=?base64?");
    if plain {
        value.to_string()
    } else {
        format!(
            "=?base64?{}?=",
            base64::engine::general_purpose::STANDARD.encode(value)
        )
    }
}

impl SseTransport {
    /// Record before returning initialize so notifications and catalog requests
    /// immediately use the server's selected version (inline or legacy SSE).
    fn record_negotiated_version(&self, request: &JsonRpcRequest, response: &JsonRpcResponse) {
        if request.method == "initialize" && response.error.is_none() {
            if let Some(version) = response
                .result
                .as_ref()
                .and_then(|result| result.get("protocolVersion"))
                .and_then(Value::as_str)
            {
                *self.negotiated_version.write() = Some(version.to_string());
            }
        }
    }

    /// Parse SSE response and extract JSON data
    ///
    /// SSE responses have the format:
    /// ```text
    /// event: message
    /// data: {"jsonrpc":"2.0",...}
    /// ```
    ///
    /// Also handles plain JSON responses (not wrapped in SSE format).
    fn parse_sse_response(sse_text: &str) -> AppResult<String> {
        let trimmed = sse_text.trim();

        // First, try to extract from SSE format
        for line in trimmed.lines() {
            let line = line.trim();
            if line.starts_with("data:") {
                // Extract JSON after "data: "
                let json_str = line.strip_prefix("data:").unwrap_or("").trim();
                if !json_str.is_empty() {
                    return Ok(json_str.to_string());
                }
            }
        }

        // Fallback: Check if it's plain JSON (starts with { or [)
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            // Validate it's actually JSON
            if serde_json::from_str::<Value>(trimmed).is_ok() {
                return Ok(trimmed.to_string());
            }
        }

        Err(AppError::Mcp(
            "No valid JSON found in response (expected SSE data: field or plain JSON)".to_string(),
        ))
    }

    /// JSON-RPC payload carried inline in a non-SSE POST body, if any.
    ///
    /// `None` means the body is empty or a plain acknowledgement (for example
    /// "Accepted"), so the response is expected on the SSE stream instead.
    fn inline_response_json(text: &str) -> Option<String> {
        if text.trim().is_empty() {
            return None;
        }
        Self::parse_sse_response(text).ok()
    }

    /// Read a POST response incrementally; SSE may remain open after the result.
    async fn read_inline_response(
        &self,
        response: reqwest::Response,
    ) -> AppResult<Option<JsonRpcResponse>> {
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        if !is_sse {
            let text = response
                .text()
                .await
                .map_err(|e| AppError::Mcp(format!("Failed to read MCP response: {e}")))?;
            // Legacy servers sometimes send SSE framing without an SSE content
            // type; others acknowledge the POST with a plain-text body such as
            // "Accepted" (the TypeScript SDK's SSEServerTransport answers
            // 202 "Accepted") and deliver the result on the persistent stream.
            let Some(json) = Self::inline_response_json(&text) else {
                tracing::debug!(
                    "SSE POST acknowledged without an inline JSON-RPC body ({} bytes); waiting on the stream",
                    text.len()
                );
                return Ok(None);
            };
            return serde_json::from_str(&json)
                .map(Some)
                .map_err(|e| AppError::Mcp(format!("Invalid MCP JSON response: {e}")));
        }
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(chunk) = stream.next().await {
            buffer.extend_from_slice(
                &chunk.map_err(|e| AppError::Mcp(format!("MCP response stream failed: {e}")))?,
            );
            if buffer.len() > 16 * 1024 * 1024 {
                return Err(AppError::Mcp("MCP SSE event exceeds 16 MiB".into()));
            }
            loop {
                let boundary = buffer
                    .windows(2)
                    .position(|w| w == b"\n\n")
                    .map(|i| (i, 2))
                    .or_else(|| {
                        buffer
                            .windows(4)
                            .position(|w| w == b"\r\n\r\n")
                            .map(|i| (i, 4))
                    });
                let Some((end, delimiter_len)) = boundary else {
                    break;
                };
                let event = String::from_utf8(buffer.drain(..end + delimiter_len).collect())
                    .map_err(|e| AppError::Mcp(format!("Invalid SSE UTF-8: {e}")))?;
                let data = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() {
                    continue;
                }
                match serde_json::from_str::<crate::protocol::JsonRpcMessage>(&data)
                    .map_err(|e| AppError::Mcp(format!("Invalid MCP SSE message: {e}")))?
                {
                    crate::protocol::JsonRpcMessage::Response(response) => {
                        return Ok(Some(response))
                    }
                    crate::protocol::JsonRpcMessage::Notification(notification) => {
                        self.progress
                            .observe(&notification.method, notification.params.as_ref());
                        if let Some(callback) = self.notification_callback.read().clone() {
                            callback(notification);
                        }
                    }
                    crate::protocol::JsonRpcMessage::Request(request) => {
                        // Answered concurrently: the server may send more on
                        // this body meanwhile (e.g. `notifications/cancelled`
                        // for this very request), which must still be read.
                        let callback = self.request_callback.read().clone();
                        if let Some(callback) = callback {
                            let client = self.client.clone();
                            let url = self.url.clone();
                            let headers = self.headers.read().clone();
                            let session_id = self.session_id.read().clone();
                            let version = self.negotiated_version.read().clone();
                            tokio::spawn(async move {
                                let request_id = request.id.clone();
                                let response = callback(request).await;
                                let mut post = client
                                    .post(&url)
                                    .json(&response)
                                    .header("Accept", "application/json, text/event-stream");
                                for (key, value) in headers {
                                    post = post.header(key, value);
                                }
                                if let Some(id) = session_id {
                                    post = post.header("Mcp-Session-Id", id);
                                }
                                if let Some(version) = version {
                                    post = post.header("MCP-Protocol-Version", version);
                                }
                                match post.send().await.and_then(|r| r.error_for_status()) {
                                    Ok(_) => tracing::debug!(
                                        "Sent server→client response: request_id={:?}",
                                        request_id
                                    ),
                                    Err(e) => tracing::warn!(
                                        "Failed to answer server→client request {:?}: {}",
                                        request_id,
                                        e
                                    ),
                                }
                            });
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    /// Parse SSE event and extract event type and data
    ///
    /// SSE events have the format:
    /// ```text
    /// event: endpoint
    /// data: /messages
    /// ```
    ///
    /// Returns (event_type, data) where either can be None if not present.
    fn parse_sse_event(sse_text: &str) -> (Option<String>, Option<String>) {
        let mut event_type = None;
        let mut data = None;

        for line in sse_text.lines() {
            let line = line.trim();
            if line.starts_with("event:") {
                event_type = Some(line.strip_prefix("event:").unwrap_or("").trim().to_string());
            } else if line.starts_with("data:") {
                data = Some(line.strip_prefix("data:").unwrap_or("").trim().to_string());
            }
        }

        (event_type, data)
    }

    /// Create a new SSE transport
    ///
    /// # Arguments
    /// * `url` - Base URL of the MCP server
    /// * `headers` - Custom headers to include in requests
    ///
    /// # Returns
    /// * The transport instance
    ///
    /// # Errors
    /// * Returns an error if the HTTP client cannot be created
    /// * Returns an error if the server is not reachable or returns an error status
    pub async fn connect(url: String, headers: HashMap<String, String>) -> AppResult<Self> {
        Self::connect_with_auth(url, headers, None).await
    }

    pub async fn connect_with_auth(
        url: String,
        headers: HashMap<String, String>,
        auth_refresher: Option<AuthRefresher>,
    ) -> AppResult<Self> {
        let auth_refresher = Arc::new(RwLock::new(auth_refresher));
        tracing::info!("Connecting to MCP SSE server: {}", url);

        // Use shared HTTP client with connection pooling
        let client = HTTP_CLIENT.clone();

        // Do NOT send initialize during transport connect.
        // The gateway broadcasts the real initialize (with actual client capabilities
        // and current protocol version) after all transports are connected.
        // This aligns SSE with how stdio/websocket transports work.

        let pending = Arc::new(RwLock::new(HashMap::new()));
        let closed = Arc::new(RwLock::new(false));
        let stream_ready = Arc::new(RwLock::new(false));
        let last_error = Arc::new(RwLock::new(None::<String>));
        let stream_error = last_error.clone();
        let notification_callback = Arc::new(RwLock::new(None));
        let request_callback: Arc<RwLock<Option<crate::transport::RequestCallback>>> =
            Arc::new(RwLock::new(None));
        let message_endpoint = Arc::new(RwLock::new(None));
        let session_id = Arc::new(RwLock::new(None));
        let stream_session_id = session_id.clone();
        let session_initialized = Arc::new(tokio::sync::Notify::new());
        let stream_session_initialized = session_initialized.clone();
        let negotiated_version = Arc::new(RwLock::new(None));
        let stream_negotiated_version = negotiated_version.clone();
        let headers: SharedHeaders = Arc::new(RwLock::new(headers));
        let streams: StreamRegistry = Arc::new(RwLock::new(HashMap::new()));
        let stream_streams = streams.clone();

        // Start persistent SSE stream in background
        let stream_url = url.clone();
        let stream_headers = headers.clone();
        let stream_auth_refresher = auth_refresher.clone();
        let stream_pending = pending.clone();
        let stream_closed = closed.clone();
        let stream_ready_clone = stream_ready.clone();
        let stream_callback = notification_callback.clone();
        let stream_request_callback = request_callback.clone();
        let stream_client = STREAM_CLIENT.clone();
        let stream_message_endpoint = message_endpoint.clone();
        let progress: Arc<super::ProgressTimers> = Arc::default();
        let stream_progress = progress.clone();

        let mut stream_task = ConnectingStream(Some(tokio::spawn(async move {
            Self::sse_stream_task(
                stream_url,
                stream_headers,
                stream_client,
                stream_pending,
                stream_closed,
                stream_ready_clone,
                stream_callback,
                stream_request_callback,
                stream_message_endpoint,
                stream_session_id,
                stream_session_initialized,
                stream_negotiated_version,
                stream_error,
                stream_auth_refresher,
                stream_streams,
                stream_progress,
            )
            .await;
        })));

        // Wait for stream to be ready (with timeout)
        // This prevents race conditions where requests are sent before stream connects
        let ready_timeout = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if *stream_ready.read() {
                    break;
                }
                if *closed.read() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;

        // Check if the stream became ready
        let is_ready = *stream_ready.read();
        let is_closed = *closed.read();

        let failure_detail = last_error.read().clone().unwrap_or_else(|| {
            "GET event stream did not return response headers before the connection deadline".into()
        });
        let mut display_url = reqwest::Url::parse(&url).ok();
        if let Some(url) = display_url.as_mut() {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
        }
        let display_url = display_url
            .as_ref()
            .map_or("<invalid URL>", |url| url.as_str());

        if is_closed && !is_ready {
            // Stream task gave up (exhausted reconnect attempts or permanent error)
            return Err(AppError::Mcp(format!(
                "Failed to connect to MCP HTTP server at {display_url}: {failure_detail}"
            )));
        }

        if ready_timeout.is_err() && !is_ready && last_error.read().is_some() {
            // Close the stream task since we're giving up
            *closed.write() = true;
            return Err(AppError::Mcp(format!(
                "Failed to connect to MCP HTTP server at {display_url}: connection timed out after 10s; {failure_detail}"
            )));
        }

        // Streamable HTTP permits POST initialization without a GET stream.
        // Some servers do not flush GET headers until a notification arrives.
        // Keep that optional stream running, but do not block the real handshake
        // on it when the server has not returned an actual connection error.
        let transport = Self {
            url,
            message_endpoint,
            session_id,
            session_initialized,
            negotiated_version,
            client,
            headers,
            auth_refresher,
            pending,
            next_id: Arc::new(RwLock::new(1)),
            wire_ids: Arc::default(),
            progress,
            closed,
            notification_callback,
            request_callback,
            stream_task: Arc::new(RwLock::new(stream_task.0.take())),
            streams,
        };

        tracing::info!("MCP SSE transport connected successfully with persistent stream");

        Ok(transport)
    }

    /// Background task that maintains persistent SSE stream
    ///
    /// Reads from GET SSE endpoint and dispatches:
    /// - Endpoint events → message_endpoint for POST URL
    /// - Responses → pending request handlers
    /// - Notifications → notification callback
    ///
    /// Uses exponential backoff for reconnection with a maximum of 10 attempts.
    async fn sse_stream_task(
        url: String,
        headers: SharedHeaders,
        client: Client,
        pending: Arc<RwLock<HashMap<String, oneshot::Sender<JsonRpcResponse>>>>,
        closed: Arc<RwLock<bool>>,
        stream_ready: Arc<RwLock<bool>>,
        notification_callback: Arc<RwLock<Option<SseNotificationCallback>>>,
        request_callback: Arc<RwLock<Option<crate::transport::RequestCallback>>>,
        message_endpoint: Arc<RwLock<Option<String>>>,
        session_id: Arc<RwLock<Option<String>>>,
        session_initialized: Arc<tokio::sync::Notify>,
        negotiated_version: Arc<RwLock<Option<String>>>,
        last_error: Arc<RwLock<Option<String>>>,
        auth_refresher: Arc<RwLock<Option<AuthRefresher>>>,
        streams: StreamRegistry,
        progress: Arc<super::ProgressTimers>,
    ) {
        tracing::info!("Starting persistent SSE stream task for: {}", url);

        const MAX_RECONNECT_ATTEMPTS: u32 = 10;
        const BASE_DELAY_SECS: u64 = 1;
        const MAX_DELAY_SECS: u64 = 60;

        let mut reconnect_attempts = 0u32;
        let mut was_connected = false;
        let mut auth_refreshed = false;
        let mut utf8_buffer = Vec::new(); // Buffer for incomplete UTF-8 sequences

        loop {
            // Check if closed
            if *closed.read() {
                tracing::info!("SSE stream task shutting down");
                break;
            }

            // Check reconnection limit
            if reconnect_attempts >= MAX_RECONNECT_ATTEMPTS {
                tracing::error!(
                    "SSE stream exceeded maximum reconnection attempts ({}), giving up",
                    MAX_RECONNECT_ATTEMPTS
                );
                *closed.write() = true;
                break;
            }

            // Connect to GET SSE endpoint
            let mut request = client.get(&url);

            // Add headers
            for (key, value) in headers.read().clone() {
                request = request.header(key, value);
            }
            request = request.header("Accept", "text/event-stream");
            let request_session = session_id.read().clone();
            if let Some(id) = &request_session {
                request = request.header("Mcp-Session-Id", id);
            }

            if let Some(version) = negotiated_version.read().clone() {
                request = request.header("MCP-Protocol-Version", version);
            }

            // Send request and get streaming response
            let response = match request.send().await {
                Ok(resp) => resp,
                Err(e) => {
                    let category = if e.is_timeout() {
                        "network timeout"
                    } else if e.is_connect() {
                        "connection failure (DNS, TCP, TLS or proxy)"
                    } else {
                        "HTTP request failure"
                    };
                    let detail = format!("GET event stream {category}: {}", e.without_url());
                    *last_error.write() = Some(detail.clone());
                    reconnect_attempts += 1;
                    let delay = std::cmp::min(
                        BASE_DELAY_SECS * 2u64.saturating_pow(reconnect_attempts - 1),
                        MAX_DELAY_SECS,
                    );
                    tracing::warn!(
                        "Failed to connect to SSE stream (attempt {}/{}): {}. Retrying in {}s",
                        reconnect_attempts,
                        MAX_RECONNECT_ATTEMPTS,
                        detail,
                        delay
                    );
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    continue;
                }
            };

            // Check status
            if !response.status().is_success() {
                let status = response.status();

                // A Streamable HTTP server can require an initialized session
                // for GET. Allow POST initialization, then try GET with its ID.
                if request_session.is_none()
                    && matches!(
                        status,
                        reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::NOT_FOUND
                    )
                {
                    *stream_ready.write() = true;
                    session_initialized.notified().await;
                    continue;
                }

                // 405 Method Not Allowed means the server doesn't support GET SSE streams
                // This is a permanent failure - the server only supports POST (inline responses)
                // Mark as ready anyway so POST requests work, then exit the SSE stream task
                if status == reqwest::StatusCode::METHOD_NOT_ALLOWED
                    || status == reqwest::StatusCode::BAD_REQUEST
                {
                    tracing::info!(
                        "Server at {} doesn't support GET SSE stream (405). Transport will use inline responses only. Server-initiated notifications won't be received.",
                        url
                    );
                    *stream_ready.write() = true;
                    break;
                }

                if status == reqwest::StatusCode::NOT_FOUND {
                    *last_error.write() = Some("Upstream MCP session expired".into());
                    *closed.write() = true;
                    break;
                }

                // The refresher must be installed before connect: a rejected
                // initial GET used to terminate before the manager could set it.
                if status == reqwest::StatusCode::UNAUTHORIZED && !auth_refreshed {
                    let refresher = auth_refresher.read().clone();
                    if let Some(refresher) = refresher {
                        auth_refreshed = true;
                        if let Ok(new_headers) = refresher(true).await {
                            headers.write().extend(new_headers);
                            continue;
                        }
                    }
                }

                let hint = match status.as_u16() {
                    401 => "authentication rejected by the server",
                    403 => "access forbidden by the server",
                    429 => "server rate limit exceeded",
                    300..=399 => "redirect refused; configure the final MCP endpoint URL",
                    500..=599 => "upstream server error",
                    _ => "server rejected the event stream request",
                };
                *last_error.write() =
                    Some(format!("GET event stream returned HTTP {status}: {hint}"));
                // Retrying unchanged credentials or redirects cannot repair setup.
                // Keep retries for throttling, transient timeouts and server errors.
                if status.is_redirection()
                    || (status.is_client_error()
                        && status != reqwest::StatusCode::TOO_MANY_REQUESTS
                        && status != reqwest::StatusCode::REQUEST_TIMEOUT)
                {
                    *closed.write() = true;
                    break;
                }

                reconnect_attempts += 1;
                let delay = std::cmp::min(
                    BASE_DELAY_SECS * 2u64.saturating_pow(reconnect_attempts - 1),
                    MAX_DELAY_SECS,
                );
                tracing::warn!(
                    "SSE stream returned error status: {} (attempt {}/{}). Retrying in {}s",
                    status,
                    reconnect_attempts,
                    MAX_RECONNECT_ATTEMPTS,
                    delay
                );
                tokio::time::sleep(Duration::from_secs(delay)).await;
                continue;
            }

            // Reset reconnection counter on successful connection
            reconnect_attempts = 0;
            auth_refreshed = false;
            *last_error.write() = None;
            *stream_ready.write() = true;
            tracing::info!("Connected to persistent SSE stream");
            if was_connected {
                notify_catalogs_changed(&notification_callback);
            }
            was_connected = true;
            utf8_buffer.clear();

            // Read SSE events
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            // The server controls how much it sends before a blank line; cap
            // the pending-event buffer so a misbehaving server cannot grow
            // memory without bound (the inline POST path has the same cap).
            const MAX_PENDING_EVENT_BYTES: usize = 16 * 1024 * 1024;

            while let Some(chunk_result) = stream.next().await {
                // Check if closed
                if *closed.read() {
                    break;
                }

                match chunk_result {
                    Ok(chunk) => {
                        if buffer.len() + utf8_buffer.len() + chunk.len() > MAX_PENDING_EVENT_BYTES
                        {
                            tracing::error!(
                                "MCP SSE event from {} exceeds {} MiB without a terminator; dropping stream",
                                url,
                                MAX_PENDING_EVENT_BYTES / (1024 * 1024)
                            );
                            break;
                        }
                        // Proper UTF-8 handling: append chunk to byte buffer and decode
                        utf8_buffer.extend_from_slice(&chunk);

                        // Try to decode as much valid UTF-8 as possible
                        match String::from_utf8(utf8_buffer.clone()) {
                            Ok(text) => {
                                buffer.push_str(&text);
                                utf8_buffer.clear();
                            }
                            Err(e) => {
                                // Partial UTF-8 sequence at the end
                                let valid_up_to = e.utf8_error().valid_up_to();
                                if valid_up_to > 0 {
                                    // Decode the valid portion
                                    let valid_text =
                                        String::from_utf8_lossy(&utf8_buffer[..valid_up_to]);
                                    buffer.push_str(&valid_text);
                                    // Keep the incomplete sequence for next chunk
                                    utf8_buffer = utf8_buffer[valid_up_to..].to_vec();
                                }
                                // If valid_up_to is 0, we have an invalid sequence at the start
                                // Skip one byte and try again
                                if valid_up_to == 0 && !utf8_buffer.is_empty() {
                                    tracing::warn!("Invalid UTF-8 byte in SSE stream, skipping");
                                    utf8_buffer.remove(0);
                                }
                            }
                        }

                        // Process complete SSE events (separated by \n\n)
                        while let Some(event_end) = buffer.find("\n\n") {
                            let event_text = buffer[..event_end].to_string();
                            buffer = buffer[event_end + 2..].to_string();

                            // Parse SSE event type and data
                            let (event_type, event_data) = Self::parse_sse_event(&event_text);

                            // Handle "endpoint" event (MCP SSE transport spec)
                            if event_type.as_deref() == Some("endpoint") {
                                if let Some(endpoint_path) = event_data {
                                    // Resolve against the configured URL; only a
                                    // same-origin endpoint may receive our POSTs.
                                    match resolve_endpoint(&url, &endpoint_path) {
                                        Some(endpoint_url) => {
                                            tracing::info!(
                                                "Received MCP endpoint event: {} -> {}",
                                                endpoint_path,
                                                endpoint_url
                                            );
                                            *message_endpoint.write() = Some(endpoint_url);
                                        }
                                        None => {
                                            tracing::warn!(
                                                "Ignoring MCP endpoint event {:?}: not on the same origin as {}",
                                                endpoint_path,
                                                url
                                            );
                                        }
                                    }
                                }
                                continue;
                            }

                            // Parse SSE data as JSON
                            if let Ok(json_str) = Self::parse_sse_response(&event_text) {
                                // Try to parse as JSON-RPC message
                                if let Ok(message) =
                                    serde_json::from_str::<JsonRpcMessage>(&json_str)
                                {
                                    match message {
                                        JsonRpcMessage::Response(response) => {
                                            // Find pending request using normalized ID
                                            let id_str = Self::normalize_response_id(&response.id);
                                            let pending_keys: Vec<String> =
                                                pending.read().keys().cloned().collect();
                                            tracing::info!(
                                                "SSE transport received response: id={}, pending_keys={:?}",
                                                id_str,
                                                pending_keys
                                            );
                                            let sender = pending.write().remove(&id_str);
                                            if let Some(sender) = sender {
                                                if sender.send(response).is_err() {
                                                    tracing::warn!("Failed to send response to pending request: {}", id_str);
                                                }
                                            } else if let Some(stream) =
                                                rpc_stream::take_stream_for_response(
                                                    &streams, &response,
                                                )
                                            {
                                                stream.finish(response).await;
                                            } else {
                                                tracing::warn!(
                                                    "Received response for unknown request ID: {} (pending_keys={:?})",
                                                    id_str,
                                                    pending_keys
                                                );
                                            }
                                        }
                                        JsonRpcMessage::Notification(notification) => {
                                            progress.observe(
                                                &notification.method,
                                                notification.params.as_ref(),
                                            );
                                            if let Some(stream) =
                                                rpc_stream::stream_for_notification(
                                                    &streams,
                                                    &notification,
                                                )
                                            {
                                                if !stream.notify(notification).await {
                                                    streams.write().retain(|_, s| !s.is_closed());
                                                }
                                            } else if let Some(callback) =
                                                notification_callback.read().clone()
                                            {
                                                callback(notification);
                                            }
                                        }
                                        JsonRpcMessage::Request(request) => {
                                            // Handle server→client request (sampling, elicitation, etc.)
                                            tracing::info!(
                                                "Received server→client request: method={}, id={:?}",
                                                request.method,
                                                request.id
                                            );

                                            let callback = request_callback.read().clone();
                                            if let Some(callback) = callback {
                                                // Determine POST URL for sending response back
                                                let post_url = message_endpoint
                                                    .read()
                                                    .clone()
                                                    .unwrap_or_else(|| url.clone());
                                                let response_client = client.clone();
                                                let response_headers = headers.read().clone();
                                                let response_session = session_id.read().clone();
                                                let response_version =
                                                    negotiated_version.read().clone();

                                                tokio::spawn(async move {
                                                    let request_id = request.id.clone();
                                                    let response = callback(request).await;

                                                    // POST response back to the server
                                                    let mut req_builder = response_client
                                                        .post(&post_url)
                                                        .json(&response)
                                                        .header(
                                                            "Accept",
                                                            "application/json, text/event-stream",
                                                        );
                                                    for (key, value) in &response_headers {
                                                        req_builder =
                                                            req_builder.header(key, value);
                                                    }

                                                    if let Some(id) = response_session {
                                                        req_builder = req_builder
                                                            .header("Mcp-Session-Id", id);
                                                    }
                                                    if let Some(version) = response_version {
                                                        req_builder = req_builder.header(
                                                            "MCP-Protocol-Version",
                                                            version,
                                                        );
                                                    }
                                                    match req_builder.send().await {
                                                        Ok(resp) => {
                                                            if !resp.status().is_success() {
                                                                tracing::warn!(
                                                                    "Failed to POST server→client response (status={}): request_id={:?}",
                                                                    resp.status(),
                                                                    request_id
                                                                );
                                                            } else {
                                                                tracing::debug!(
                                                                    "Sent server→client response: request_id={:?}",
                                                                    request_id
                                                                );
                                                            }
                                                        }
                                                        Err(e) => {
                                                            tracing::error!(
                                                                "Failed to POST server→client response: request_id={:?}, error={}",
                                                                request_id,
                                                                e
                                                            );
                                                        }
                                                    }
                                                });
                                            } else {
                                                tracing::debug!(
                                                    "Received server→client request but no callback set: method={}",
                                                    request.method
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Error reading SSE stream: {}", e);
                        *stream_ready.write() = false;
                        break;
                    }
                }
            }

            // The legacy endpoint belongs to this SSE connection. A new GET
            // would allocate a new endpoint that still needs initialization.
            if message_endpoint.read().is_some() {
                *closed.write() = true;
                break;
            }

            // Connection lost - mark not ready and reconnect after delay
            *stream_ready.write() = false;
            reconnect_attempts += 1;
            let delay = std::cmp::min(
                BASE_DELAY_SECS * 2u64.saturating_pow(reconnect_attempts - 1),
                MAX_DELAY_SECS,
            );
            tracing::info!(
                "SSE stream connection lost, reconnecting in {}s (attempt {}/{})",
                delay,
                reconnect_attempts,
                MAX_RECONNECT_ATTEMPTS
            );
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }

        if *closed.read() {
            pending.write().clear();
        }
        tracing::info!("SSE stream task terminated");
    }

    /// Normalize response ID for pending map lookup
    ///
    /// Handles the case where server returns `id: null` by converting to a special key.
    /// For other values, converts to string representation.
    fn normalize_response_id(id: &Value) -> String {
        match id {
            Value::Null => "__null_id__".to_string(),
            Value::Number(n) => n.to_string(),
            Value::String(s) => format!("\"{}\"", s),
            _ => id.to_string(),
        }
    }

    /// Set the callback for server notifications. It receives every
    /// notification that is not part of an open RPC stream, whichever body
    /// carries it: the persistent GET (or legacy SSE) stream, or the SSE body
    /// answering a POST.
    pub fn set_notification_callback(&self, callback: SseNotificationCallback) {
        *self.notification_callback.write() = Some(callback);
    }

    /// Set a request callback for server-initiated requests (sampling, elicitation, etc.)
    ///
    /// # Arguments
    /// * `callback` - The callback to invoke when requests are received from the server
    pub fn set_request_callback(&self, callback: crate::transport::RequestCallback) {
        *self.request_callback.write() = Some(callback);
    }

    /// Generate the next request ID
    fn next_request_id(&self) -> u64 {
        let mut next_id = self.next_id.write();
        let id = *next_id;
        *next_id += 1;
        id
    }

    /// Install the callback used to refresh auth headers after a 401.
    pub fn set_auth_refresher(&self, refresher: AuthRefresher) {
        *self.auth_refresher.write() = Some(refresher);
    }

    /// Resolve current credentials before sending, or force a refresh after 401.
    async fn resolve_auth(&self, force: bool) -> AppResult<bool> {
        let Some(refresher) = self.auth_refresher.read().clone() else {
            return Ok(false);
        };
        let new_headers = refresher(force).await?;
        self.headers.write().extend(new_headers);
        Ok(true)
    }

    /// Check if the transport is healthy
    pub fn is_healthy(&self) -> bool {
        !*self.closed.read()
    }

    /// Close the transport
    pub async fn disconnect(&self) -> AppResult<()> {
        tracing::info!("Disconnecting MCP SSE transport");
        *self.closed.write() = true;

        // Stop the SSE stream task
        if let Some(task) = self.stream_task.write().take() {
            task.abort();
            tracing::debug!("SSE stream task aborted");
        }

        Ok(())
    }
}

impl Drop for SseTransport {
    fn drop(&mut self) {
        *self.closed.write() = true;
        if let Some(task) = self.stream_task.write().take() {
            task.abort();
        }
    }
}

#[async_trait]
impl Transport for SseTransport {
    async fn send_request(&self, mut request: JsonRpcRequest) -> AppResult<JsonRpcResponse> {
        let param_headers = super::param_headers::take(&mut request);
        self.wire_ids.translate_cancel(&mut request);
        if *self.closed.read() {
            return Err(AppError::Mcp("Transport is closed".to_string()));
        }

        // Long-lived transports must not retain a token after its saved expiry.
        // This also handles servers that return authentication errors inside
        // HTTP 200 tool results instead of issuing an HTTP 401 challenge.
        self.resolve_auth(false).await?;

        // Check if this is a notification (no ID, starts with "notifications/")
        // Notifications are fire-and-forget - no response expected
        let is_notification = request.id.is_none() && request.method.starts_with("notifications/");

        if is_notification {
            // For notifications: send without waiting for response
            tracing::debug!("SSE sending notification: {}", request.method);

            // Determine POST URL: use message_endpoint if available, otherwise fall back to base url
            let post_url = self
                .message_endpoint
                .read()
                .clone()
                .unwrap_or_else(|| self.url.clone());

            // Build POST request for notification (no ID added)
            let mut req_builder = self.client.post(&post_url).json(&request);
            if let Some(id) = self.session_id.read().clone() {
                req_builder = req_builder.header("Mcp-Session-Id", id);
            }
            req_builder = req_builder.header("Accept", "application/json, text/event-stream");
            for (key, value) in
                mcp_request_headers(&request, self.negotiated_version.read().as_deref())
            {
                req_builder = req_builder.header(key, value);
            }
            for (key, value) in &param_headers {
                req_builder = req_builder.header(key, value);
            }
            for (key, value) in self.headers.read().clone() {
                req_builder = req_builder.header(key, value);
            }

            // Send POST request (fire and forget)
            let post_response = req_builder
                .send()
                .await
                .map_err(|e| AppError::Mcp(format!("Failed to send notification: {}", e)))?;

            // Check status but don't wait for response body
            if !post_response.status().is_success() {
                tracing::warn!(
                    "SSE notification POST returned non-success status: {}",
                    post_response.status()
                );
            } else if request.method == "notifications/initialized"
                && self.session_id.read().is_some()
            {
                self.session_initialized.notify_one();
            }

            // Return empty success response for notifications
            return Ok(JsonRpcResponse {
                jsonrpc: "2.0".to_string(),
                id: Value::Null,
                result: Some(Value::Null),
                error: None,
            });
        }

        // For regular requests: assign ID and wait for response

        // Store the original request ID to restore in response
        let original_request_id = request.id.clone();

        // Generate unique internal request ID for tracking pending requests
        let request_id = {
            let id = self.next_request_id();
            request.id = Some(Value::Number(id.into()));
            id.to_string()
        };
        let _wire_id = original_request_id
            .as_ref()
            .zip(request.id.clone())
            .map(|(original, wire)| self.wire_ids.register(original, wire));

        tracing::info!(
            "SSE transport send_request: method={}, internal_id={}, original_id={:?}",
            request.method,
            request_id,
            original_request_id
        );

        // Create oneshot channel for response
        let (tx, rx) = oneshot::channel();

        // Register pending request
        self.pending.write().insert(request_id.clone(), tx);
        let _pending_guard = super::PendingRequestGuard::new(&self.pending, request_id.clone());
        let progress = self.progress.register(&request);
        // The shared client's 30 s deadline covers an inline answer's body;
        // a tool call gets its own budget
        let timeout = super::request_timeout(&request.method);

        // Determine POST URL: use message_endpoint if available, otherwise fall back to base url
        let post_url = self
            .message_endpoint
            .read()
            .clone()
            .unwrap_or_else(|| self.url.clone());

        // Send the POST; on 401 refresh auth once and retry (expired OAuth token)
        let mut auth_refreshed = false;
        let post_response = loop {
            let mut req_builder = self.client.post(&post_url).timeout(timeout).json(&request);
            if let Some(id) = self.session_id.read().clone() {
                req_builder = req_builder.header("Mcp-Session-Id", id);
            }

            // Add Accept header for content negotiation
            req_builder = req_builder.header("Accept", "application/json, text/event-stream");

            // Add standard MCP request headers (SEP-2243)
            for (key, value) in
                mcp_request_headers(&request, self.negotiated_version.read().as_deref())
            {
                req_builder = req_builder.header(key, value);
            }
            for (key, value) in &param_headers {
                req_builder = req_builder.header(key, value);
            }

            // Add custom headers
            let headers = self.headers.read().clone();
            tracing::debug!(
                "SSE POST request: url={}, method={}, header_names={:?}",
                post_url,
                request.method,
                headers.keys().collect::<Vec<_>>()
            );
            for (key, value) in headers {
                req_builder = req_builder.header(key, value);
            }

            let response = req_builder.send().await.map_err(|e| {
                // Remove from pending on error
                self.pending.write().remove(&request_id);
                AppError::Mcp(format!("Failed to send request: {}", e))
            })?;

            if response.status() == reqwest::StatusCode::UNAUTHORIZED
                && !auth_refreshed
                && self.resolve_auth(true).await?
            {
                auth_refreshed = true;
                continue;
            }
            break response;
        };

        // Check POST status (should be 202 Accepted or 200 OK)
        if !post_response.status().is_success() {
            self.pending.write().remove(&request_id);
            let status = post_response.status();
            if status == reqwest::StatusCode::NOT_FOUND && self.session_id.read().is_some() {
                return Err(AppError::McpSessionExpired);
            }
            let headers = post_response.headers().clone();
            let body = post_response.text().await.unwrap_or_default();
            tracing::error!(
                "SSE POST request failed: status={}, url={}, method={}, header_names={:?}, body of {} bytes",
                status,
                post_url,
                request.method,
                headers.keys().collect::<Vec<_>>(),
                body.len()
            );
            tracing::trace!("Body of the failed SSE POST: {body}");
            if let Ok(mut response) = serde_json::from_str::<JsonRpcResponse>(&body) {
                if response.error.is_some() {
                    response.id = original_request_id.clone().unwrap_or(Value::Null);
                    return Ok(response);
                }
            }
            return Err(AppError::Mcp(format!(
                "Server returned error status: {} - {}",
                status,
                if body.is_empty() {
                    "no body".to_string()
                } else {
                    body
                }
            )));
        }

        if request.method == "initialize" {
            if let Some(id) = post_response.headers().get("Mcp-Session-Id") {
                *self.session_id.write() = Some(
                    id.to_str()
                        .map_err(|e| AppError::Mcp(format!("Invalid MCP session ID: {e}")))?
                        .to_string(),
                );
            }
        }

        if let Some(mut response) = self.read_inline_response(post_response).await? {
            self.record_negotiated_version(&request, &response);
            response.id = original_request_id.clone().unwrap_or(Value::Null);
            return Ok(response);
        }

        // No inline response - wait for response from SSE stream; progress
        // restarts the timeout
        tracing::info!(
            "SSE transport waiting for SSE stream response (internal_id={}, timeout={:?})",
            request_id,
            timeout
        );

        let mut response = super::await_with_progress(
            rx,
            timeout,
            progress.as_ref().map(|guard| guard.notify.as_ref()),
        )
        .await
        .ok_or_else(|| {
            self.pending.write().remove(&request_id);
            tracing::error!(
                "SSE transport timeout waiting for response (internal_id={})",
                request_id
            );
            AppError::Mcp("Request timeout waiting for response".to_string())
        })?
        .map_err(|e| {
            tracing::error!(
                "SSE transport response channel error (internal_id={}): {}",
                request_id,
                e
            );
            AppError::Mcp("Response channel closed".to_string())
        })?;

        self.record_negotiated_version(&request, &response);

        // Restore original request ID in response
        response.id = original_request_id.unwrap_or(Value::Null);
        tracing::info!(
            "SSE transport received response via SSE stream (internal_id={}, restored_id={:?})",
            request_id,
            response.id
        );
        Ok(response)
    }

    async fn stream_request(
        &self,
        mut request: JsonRpcRequest,
    ) -> AppResult<Pin<Box<dyn Stream<Item = AppResult<StreamingChunk>> + Send>>> {
        let param_headers = super::param_headers::take(&mut request);
        if *self.closed.read() {
            return Err(AppError::Mcp("Transport is closed".to_string()));
        }

        self.resolve_auth(false).await?;

        // Generate unique request ID
        let request_id = {
            let id = self.next_request_id();
            request.id = Some(Value::Number(id.into()));
            id
        };

        // Add streaming parameter to request
        if let Some(params) = request.params.as_mut() {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("stream".to_string(), serde_json::json!(true));
            }
        } else {
            request.params = Some(serde_json::json!({"stream": true}));
        }

        let mut auth_refreshed = false;
        let response = loop {
            // Build POST request
            let mut req_builder = self.client.post(&self.url).json(&request);
            if let Some(id) = self.session_id.read().clone() {
                req_builder = req_builder.header("Mcp-Session-Id", id);
            }

            // Add standard MCP request headers (SEP-2243)
            for (key, value) in
                mcp_request_headers(&request, self.negotiated_version.read().as_deref())
            {
                req_builder = req_builder.header(key, value);
            }
            for (key, value) in &param_headers {
                req_builder = req_builder.header(key, value);
            }

            // Add headers
            for (key, value) in self.headers.read().clone() {
                req_builder = req_builder.header(key, value);
            }
            req_builder = req_builder.header("Accept", "text/event-stream");

            let response = req_builder.send().await.map_err(|e| {
                AppError::Mcp(format!(
                    "Failed to send streaming request: {}",
                    e.without_url()
                ))
            })?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED
                && !auth_refreshed
                && self.resolve_auth(true).await?
            {
                auth_refreshed = true;
                continue;
            }
            break response;
        };
        if !response.status().is_success() {
            if response.status() == reqwest::StatusCode::NOT_FOUND
                && self.session_id.read().is_some()
            {
                return Err(AppError::McpSessionExpired);
            }
            return Err(AppError::Mcp(format!(
                "Server returned error status: {}",
                response.status()
            )));
        }

        // Create async stream from response
        let mut byte_stream = response.bytes_stream();
        let mut buffer = String::new();
        let mut utf8_buffer = Vec::new(); // Buffer for incomplete UTF-8 sequences
        let mut chunk_index = 0u32;

        let stream = async_stream::stream! {
            loop {
                match byte_stream.next().await {
                    Some(Ok(chunk)) => {
                        // Proper UTF-8 handling: append chunk to byte buffer and decode
                        utf8_buffer.extend_from_slice(&chunk);

                        // Try to decode as much valid UTF-8 as possible
                        match String::from_utf8(utf8_buffer.clone()) {
                            Ok(text) => {
                                buffer.push_str(&text);
                                utf8_buffer.clear();
                            }
                            Err(e) => {
                                // Partial UTF-8 sequence at the end
                                let valid_up_to = e.utf8_error().valid_up_to();
                                if valid_up_to > 0 {
                                    let valid_text = String::from_utf8_lossy(&utf8_buffer[..valid_up_to]);
                                    buffer.push_str(&valid_text);
                                    utf8_buffer = utf8_buffer[valid_up_to..].to_vec();
                                }
                                if valid_up_to == 0 && !utf8_buffer.is_empty() {
                                    tracing::warn!("Invalid UTF-8 byte in streaming response, skipping");
                                    utf8_buffer.remove(0);
                                }
                            }
                        }

                        // Process complete SSE events
                        while let Some(event_end) = buffer.find("\n\n") {
                            let event_text = buffer[..event_end].to_string();
                            buffer = buffer[event_end + 2..].to_string();

                            // Parse SSE event
                            if let Ok(json_str) = Self::parse_sse_response(&event_text) {
                                // Try to parse as StreamingChunk
                                if let Ok(chunk) = serde_json::from_str::<StreamingChunk>(&json_str) {
                                    let is_final = chunk.is_final;
                                    yield Ok(chunk);

                                    if is_final {
                                        return;
                                    }
                                    chunk_index += 1;
                                } else {
                                    // Fallback: wrap as chunk
                                    let data: Value = serde_json::from_str(&json_str).unwrap_or(serde_json::json!(null));
                                    yield Ok(StreamingChunk::new(
                                        Value::Number(request_id.into()),
                                        chunk_index,
                                        false,
                                        data,
                                    ));
                                    chunk_index += 1;
                                }
                            }
                        }
                    }
                    Some(Err(e)) => {
                        yield Err(AppError::Mcp(format!("Stream error: {}", e)));
                        return;
                    }
                    None => {
                        // Stream ended
                        return;
                    }
                }
            }
        };

        Ok(Box::pin(stream))
    }

    async fn open_rpc_stream(
        &self,
        mut request: JsonRpcRequest,
        buffer: usize,
    ) -> AppResult<RpcStream> {
        let param_headers = super::param_headers::take(&mut request);
        if *self.closed.read() {
            return Err(AppError::Mcp("Transport is closed".to_string()));
        }
        self.resolve_auth(false).await?;

        let original_id = request.id.clone().unwrap_or(Value::Null);
        let wire_id = self.next_request_id();
        request.id = Some(Value::Number(wire_id.into()));
        let key = wire_id.to_string();
        let (mut stream, sink) = RpcStream::channel(original_id, buffer, None);
        self.streams.write().insert(key.clone(), sink.clone());

        let post_url = self
            .message_endpoint
            .read()
            .clone()
            .unwrap_or_else(|| self.url.clone());

        // The stream client has no total deadline: the response body stays
        // open for as long as the subscription does.
        let mut auth_refreshed = false;
        let response = loop {
            let mut builder = STREAM_CLIENT
                .post(&post_url)
                .json(&request)
                .header("Accept", "application/json, text/event-stream");
            if let Some(id) = self.session_id.read().clone() {
                builder = builder.header("Mcp-Session-Id", id);
            }
            for (key, value) in
                mcp_request_headers(&request, self.negotiated_version.read().as_deref())
            {
                builder = builder.header(key, value);
            }
            for (key, value) in &param_headers {
                builder = builder.header(key, value);
            }
            for (key, value) in self.headers.read().clone() {
                builder = builder.header(key, value);
            }
            let response = match builder.send().await {
                Ok(response) => response,
                Err(e) => {
                    self.streams.write().remove(&key);
                    return Err(AppError::Mcp(format!(
                        "Failed to send streaming request: {}",
                        e.without_url()
                    )));
                }
            };
            if response.status() == reqwest::StatusCode::UNAUTHORIZED && !auth_refreshed {
                match self.resolve_auth(true).await {
                    Ok(true) => {
                        auth_refreshed = true;
                        continue;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        self.streams.write().remove(&key);
                        return Err(e);
                    }
                }
            }
            break response;
        };

        let status = response.status();
        if !status.is_success() {
            self.streams.write().remove(&key);
            if status == reqwest::StatusCode::NOT_FOUND && self.session_id.read().is_some() {
                return Err(AppError::McpSessionExpired);
            }
            let body = response.text().await.unwrap_or_default();
            if let Ok(error) = serde_json::from_str::<JsonRpcResponse>(&body) {
                if error.error.is_some() {
                    sink.finish(error).await;
                    return Ok(stream);
                }
            }
            return Err(AppError::Mcp(format!(
                "Server returned error status: {status}"
            )));
        }

        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));

        if !is_sse {
            let text = response
                .text()
                .await
                .map_err(|e| AppError::Mcp(format!("Failed to read MCP response: {e}")))?;
            if let Some(json) = Self::inline_response_json(&text) {
                self.streams.write().remove(&key);
                let response: JsonRpcResponse = serde_json::from_str(&json)
                    .map_err(|e| AppError::Mcp(format!("Invalid MCP JSON response: {e}")))?;
                sink.finish(response).await;
                return Ok(stream);
            }
            // Acknowledged only: a legacy server answers on the GET stream,
            // which routes through the registry.
            let streams = self.streams.clone();
            stream.set_cancel(Box::new(move || {
                streams.write().remove(&key);
            }));
            return Ok(stream);
        }

        let streams = self.streams.clone();
        let notification_callback = self.notification_callback.clone();
        let request_callback = self.request_callback.clone();
        let reply_headers = self.headers.clone();
        let session_id = self.session_id.clone();
        let negotiated_version = self.negotiated_version.clone();
        let task_key = key.clone();
        let reader = tokio::spawn(async move {
            let mut body = response.bytes_stream();
            let mut splitter = SseEventSplitter::default();
            while let Some(chunk) = body.next().await {
                let Ok(chunk) = chunk else {
                    break;
                };
                let Ok(events) = splitter.push(&chunk) else {
                    break;
                };
                for data in events {
                    let Ok(message) = serde_json::from_str::<JsonRpcMessage>(&data) else {
                        tracing::debug!("Ignoring unparseable event on MCP stream");
                        continue;
                    };
                    match message {
                        JsonRpcMessage::Response(response)
                            if rpc_stream::id_key(&response.id) == task_key =>
                        {
                            streams.write().remove(&task_key);
                            sink.finish(response).await;
                            return;
                        }
                        JsonRpcMessage::Response(response) => {
                            tracing::debug!(
                                "Ignoring response {} on the stream of request {}",
                                response.id,
                                task_key
                            );
                        }
                        JsonRpcMessage::Notification(notification) => {
                            if let Some(target) =
                                rpc_stream::stream_for_notification(&streams, &notification)
                            {
                                if !target.notify(notification).await {
                                    streams.write().retain(|_, s| !s.is_closed());
                                    if sink.is_closed() {
                                        return;
                                    }
                                }
                            } else if let Some(callback) = notification_callback.read().clone() {
                                callback(notification);
                            }
                        }
                        JsonRpcMessage::Request(server_request) => {
                            let Some(callback) = request_callback.read().clone() else {
                                continue;
                            };
                            let reply = callback(server_request).await;
                            let mut post = HTTP_CLIENT
                                .post(&post_url)
                                .json(&reply)
                                .header("Accept", "application/json, text/event-stream");
                            for (key, value) in reply_headers.read().clone() {
                                post = post.header(key, value);
                            }
                            if let Some(id) = session_id.read().clone() {
                                post = post.header("Mcp-Session-Id", id);
                            }
                            if let Some(version) = negotiated_version.read().clone() {
                                post = post.header("MCP-Protocol-Version", version);
                            }
                            if let Err(e) = post.send().await {
                                tracing::warn!("Failed to answer MCP server request: {}", e);
                            }
                        }
                    }
                }
            }
            // The body ended without a final result: dropping the sinks ends
            // the consumer's stream with an error.
            streams.write().remove(&task_key);
        });
        let streams = self.streams.clone();
        let abort = reader.abort_handle();
        stream.set_cancel(Box::new(move || {
            streams.write().remove(&key);
            abort.abort();
        }));
        Ok(stream)
    }

    fn supports_rpc_streams(&self) -> bool {
        true
    }

    fn set_protocol_revision(&self, revision: crate::protocol::ProtocolRevision) {
        if !revision.is_stateless() {
            return;
        }
        // Modern MCP uses an explicitly filtered POST stream instead of GET.
        if let Some(task) = self.stream_task.write().take() {
            task.abort();
        }
        *self.session_id.write() = None;
        let url = self.url.clone();
        let headers = self.headers.clone();
        let callback = self.notification_callback.clone();
        let closed = self.closed.clone();
        let next_id = self.next_id.clone();
        let task = tokio::spawn(async move {
            let mut was_connected = false;
            loop {
                if *closed.read() {
                    return;
                }
                let id = {
                    let mut id = next_id.write();
                    let result = *id;
                    *id += 1;
                    result
                };
                let request = JsonRpcRequest::with_id(
                    id,
                    "subscriptions/listen".into(),
                    Some(serde_json::json!({
                        "notifications": { "toolsListChanged": true, "promptsListChanged": true, "resourcesListChanged": true },
                        "_meta": {
                            crate::protocol::meta_keys::PROTOCOL_VERSION: crate::protocol::MCP_PROTOCOL_VERSION_STATELESS,
                            crate::protocol::meta_keys::CLIENT_CAPABILITIES: {},
                            crate::protocol::meta_keys::CLIENT_INFO: { "name": "LocalRouter MCP Gateway", "version": env!("CARGO_PKG_VERSION") }
                        }
                    })),
                );
                let mut post = STREAM_CLIENT
                    .post(&url)
                    .json(&request)
                    .header("Accept", "application/json, text/event-stream");
                for (key, value) in headers.read().clone() {
                    post = post.header(key, value);
                }
                for (key, value) in mcp_request_headers(&request, None) {
                    post = post.header(key, value);
                }
                let response = match post.send().await {
                    Ok(response) if response.status().is_success() => response,
                    Ok(response)
                        if matches!(
                            response.status(),
                            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
                        ) =>
                    {
                        *closed.write() = true;
                        return;
                    }
                    Ok(response) if response.status().is_client_error() => return, // unsupported
                    _ => {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                };
                if !response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("text/event-stream"))
                {
                    return;
                }
                if was_connected {
                    notify_catalogs_changed(&callback);
                }
                was_connected = true;
                let mut stream = response.bytes_stream();
                let mut buffer = Vec::new();
                while let Some(Ok(chunk)) = stream.next().await {
                    buffer.extend_from_slice(&chunk);
                    if buffer.len() > 16 * 1024 * 1024 {
                        return;
                    }
                    loop {
                        let boundary = buffer
                            .windows(2)
                            .position(|w| w == b"\n\n")
                            .map(|i| (i, 2))
                            .or_else(|| {
                                buffer
                                    .windows(4)
                                    .position(|w| w == b"\r\n\r\n")
                                    .map(|i| (i, 4))
                            });
                        let Some((end, size)) = boundary else {
                            break;
                        };
                        let event = String::from_utf8_lossy(
                            &buffer.drain(..end + size).collect::<Vec<_>>(),
                        )
                        .to_string();
                        let data = event
                            .lines()
                            .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
                            .collect::<Vec<_>>()
                            .join("\n");
                        if let Ok(crate::protocol::JsonRpcMessage::Notification(notification)) =
                            serde_json::from_str(&data)
                        {
                            if let Some(callback) = callback.read().clone() {
                                callback(notification);
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        *self.stream_task.write() = Some(task);
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn is_healthy(&self) -> bool {
        self.is_healthy()
    }

    async fn close(&self) -> AppResult<()> {
        self.disconnect().await
    }

    fn set_notification_callback(&self, callback: super::NotificationCallback) {
        *self.notification_callback.write() = Some(callback);
    }

    fn set_request_callback(&self, callback: super::RequestCallback) {
        *self.request_callback.write() = Some(callback);
    }
}

// There is no replay on a freshly opened notification stream. Let each
// downstream session re-list to pick up catalog changes it may have missed.
fn notify_catalogs_changed(callback: &RwLock<Option<SseNotificationCallback>>) {
    if let Some(callback) = callback.read().clone() {
        for family in ["tools", "resources", "prompts"] {
            callback(JsonRpcNotification {
                jsonrpc: "2.0".into(),
                method: format!("notifications/{family}/list_changed"),
                params: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mcp_name_header_uses_the_base64_sentinel_when_needed() {
        use base64::Engine;
        let request = |name: &str| {
            crate::protocol::JsonRpcRequest::new(
                Some(serde_json::json!(1)),
                "events/stream".into(),
                Some(serde_json::json!({"name": name})),
            )
        };
        let name_header = |name: &str| {
            super::mcp_request_headers(&request(name), Some("2026-07-28"))
                .into_iter()
                .find(|(k, _)| *k == "Mcp-Name")
                .map(|(_, v)| v)
                .unwrap()
        };
        assert_eq!(name_header("message.received"), "message.received");
        for name in ["zpráva.přijata", " padded", "=?base64?x?="] {
            let header = name_header(name);
            let encoded = header
                .strip_prefix("=?base64?")
                .and_then(|h| h.strip_suffix("?="))
                .unwrap_or_else(|| panic!("{name:?} sent as {header:?}"));
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            assert_eq!(String::from_utf8(decoded).unwrap(), name);
            assert!(reqwest::header::HeaderValue::from_str(&header).is_ok());
        }
    }

    #[tokio::test]
    async fn connection_reports_http_rejection_without_leaking_secrets() {
        use axum::{http::StatusCode, routing::get, Router};
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::FOUND,
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!(
                "http://{}/mcp?token=query-secret",
                listener.local_addr().unwrap()
            );
            let app = Router::new().route(
                "/mcp",
                get(move || async move { (status, "private response body") }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                SseTransport::connect(url, HashMap::new()),
            )
            .await
            .expect("permanent rejection should fail promptly");
            let error = match result {
                Err(error) => error.to_string(),
                Ok(_) => panic!("expected rejection"),
            };
            assert!(error.contains(&format!("HTTP {status}")), "{error}");
            assert!(!error.contains("query-secret"), "{error}");
            assert!(!error.contains("private response body"), "{error}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn initial_get_authentication_can_refresh_before_connect_finishes() {
        use axum::{
            http::{HeaderMap, StatusCode},
            routing::get,
            Router,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/mcp",
            get(|headers: HeaderMap| async move {
                if headers.get("authorization").and_then(|h| h.to_str().ok())
                    == Some("Bearer refreshed")
                {
                    StatusCode::METHOD_NOT_ALLOWED
                } else {
                    StatusCode::UNAUTHORIZED
                }
            }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        let refresher: AuthRefresher = Arc::new(move |_force| {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(async {
                Ok(HashMap::from([(
                    "Authorization".into(),
                    "Bearer refreshed".into(),
                )]))
            })
        });
        let transport = SseTransport::connect_with_auth(url, HashMap::new(), Some(refresher))
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        transport.disconnect().await.unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn connection_timeout_preserves_last_server_error() {
        use axum::{http::StatusCode, routing::get, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route("/mcp", get(|| async { StatusCode::SERVICE_UNAVAILABLE }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let error = match SseTransport::connect(url, HashMap::new()).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("expected rejection"),
        };
        assert!(error.contains("timed out after 10s"), "{error}");
        assert!(error.contains("HTTP 503 Service Unavailable"), "{error}");
        server.abort();
    }

    #[tokio::test]
    async fn connection_keeps_inline_fallback_for_unsupported_get() {
        use axum::{http::StatusCode, routing::get, Router};
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::NOT_FOUND,
            StatusCode::METHOD_NOT_ALLOWED,
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/mcp", listener.local_addr().unwrap());
            let app = Router::new().route("/mcp", get(move || async move { status }));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
            transport.disconnect().await.unwrap();
            server.abort();
        }
    }

    #[tokio::test]
    async fn silent_optional_get_does_not_block_post_initialization() {
        use axum::{routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/mcp",
            get(|| async { std::future::pending::<&'static str>().await }).post(
                |Json(request): Json<JsonRpcRequest>| async move {
                    assert_eq!(request.method, "initialize");
                    Json(serde_json::json!({"jsonrpc":"2.0", "id":request.id,
                "result":{"protocolVersion":"2025-06-18", "capabilities":{},
                "serverInfo":{"name":"silent-get-server","version":"1"}}}))
                },
            ),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let response = transport
            .send_request(JsonRpcRequest::with_id(
                1,
                "initialize".into(),
                Some(serde_json::json!({"protocolVersion":"2025-06-18"})),
            ))
            .await
            .unwrap();
        assert!(response.error.is_none());
        assert_eq!(
            response.result.unwrap()["serverInfo"]["name"],
            "silent-get-server"
        );
        assert!(transport.is_healthy());
        transport.disconnect().await.unwrap();
        server.abort();
    }

    #[test]
    fn endpoint_event_must_stay_on_the_servers_origin() {
        let base = "https://mcp.example.com:8443/sse";
        assert_eq!(
            super::resolve_endpoint(base, "/messages?sessionId=abc").as_deref(),
            Some("https://mcp.example.com:8443/messages?sessionId=abc")
        );
        assert_eq!(
            super::resolve_endpoint(base, "messages").as_deref(),
            Some("https://mcp.example.com:8443/messages")
        );
        assert_eq!(
            super::resolve_endpoint(base, "https://mcp.example.com:8443/other").as_deref(),
            Some("https://mcp.example.com:8443/other")
        );
        // Different host, scheme or port: credentials must not go there.
        assert!(super::resolve_endpoint(base, "https://evil.example.com/messages").is_none());
        assert!(super::resolve_endpoint(base, "http://mcp.example.com:8443/messages").is_none());
        assert!(super::resolve_endpoint(base, "https://mcp.example.com/messages").is_none());
        assert!(super::resolve_endpoint(base, "http://127.0.0.1:9/admin").is_none());
        assert!(super::resolve_endpoint(base, "//evil.example.com/messages").is_none());
        assert!(super::resolve_endpoint("not a url", "/messages").is_none());
    }

    use super::*;
    use serde_json::json;

    /// Server that accepts only `Bearer fresh`, like an OAuth resource
    /// server after the access token expired.
    async fn spawn_token_checking_server() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use axum::{http::HeaderMap, response::IntoResponse, routing::post, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let rejected = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rejected_count = rejected.clone();
        let app = Router::new().route(
            "/mcp",
            post(
                move |headers: HeaderMap, Json(request): Json<JsonRpcRequest>| {
                    let rejected_count = rejected_count.clone();
                    async move {
                        let auth = headers
                            .get("Authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default();
                        if auth != "Bearer fresh" {
                            rejected_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            return axum::http::StatusCode::UNAUTHORIZED.into_response();
                        }
                        Json(json!({"jsonrpc": "2.0", "id": request.id, "result": {"tools": []}}))
                            .into_response()
                    }
                },
            ),
        );
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (url, rejected)
    }

    #[tokio::test]
    async fn unauthorized_request_refreshes_auth_and_retries_once() {
        let (url, rejected) = spawn_token_checking_server().await;
        let headers = HashMap::from([("Authorization".to_string(), "Bearer stale".to_string())]);
        let transport = SseTransport::connect(url, headers).await.unwrap();
        let refreshes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let refresh_count = refreshes.clone();
        transport.set_auth_refresher(Arc::new(move |force| {
            if !force {
                return Box::pin(async { Ok(HashMap::new()) });
            }
            refresh_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                Ok(HashMap::from([(
                    "Authorization".to_string(),
                    "Bearer fresh".to_string(),
                )]))
            })
        }));

        let response = transport
            .send_request(JsonRpcRequest::with_id(1, "tools/list".into(), None))
            .await
            .unwrap();
        assert!(response.error.is_none());
        assert_eq!(refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(rejected.load(std::sync::atomic::Ordering::SeqCst), 1);

        // The refreshed header sticks: no further refresh or rejection
        transport
            .send_request(JsonRpcRequest::with_id(2, "tools/list".into(), None))
            .await
            .unwrap();
        assert_eq!(refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(rejected.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn current_credentials_are_resolved_before_every_request_without_401() {
        let (url, rejected) = spawn_token_checking_server().await;
        let transport = SseTransport::connect(
            url,
            HashMap::from([("Authorization".into(), "Bearer stale".into())]),
        )
        .await
        .unwrap();
        let resolutions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = resolutions.clone();
        transport.set_auth_refresher(Arc::new(move |force| {
            assert!(
                !force,
                "expiry must be handled before the upstream rejects it"
            );
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                Ok(HashMap::from([(
                    "Authorization".into(),
                    "Bearer fresh".into(),
                )]))
            })
        }));
        for id in 1..=2 {
            transport
                .send_request(JsonRpcRequest::with_id(id, "tools/list".into(), None))
                .await
                .unwrap();
        }
        assert_eq!(resolutions.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(rejected.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn streaming_request_refreshes_rejected_credentials_once() {
        let (url, rejected) = spawn_token_checking_server().await;
        let transport = SseTransport::connect(
            url,
            HashMap::from([("Authorization".into(), "Bearer stale".into())]),
        )
        .await
        .unwrap();
        let refreshes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = refreshes.clone();
        transport.set_auth_refresher(Arc::new(move |force| {
            if !force {
                return Box::pin(async { Ok(HashMap::new()) });
            }
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                Ok(HashMap::from([(
                    "Authorization".into(),
                    "Bearer fresh".into(),
                )]))
            })
        }));
        let _stream = transport
            .stream_request(JsonRpcRequest::with_id(1, "tools/call".into(), None))
            .await
            .unwrap();
        assert_eq!(refreshes.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(rejected.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unauthorized_without_refresher_fails() {
        let (url, _rejected) = spawn_token_checking_server().await;
        let headers = HashMap::from([("Authorization".to_string(), "Bearer stale".to_string())]);
        let transport = SseTransport::connect(url, headers).await.unwrap();
        let err = transport
            .send_request(JsonRpcRequest::with_id(1, "tools/list".into(), None))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("401"), "{err}");
    }

    #[tokio::test]
    async fn failed_refresh_does_not_loop() {
        let (url, rejected) = spawn_token_checking_server().await;
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        transport.set_auth_refresher(Arc::new(|force| {
            if !force {
                return Box::pin(async { Ok(HashMap::new()) });
            }
            Box::pin(async {
                Ok(HashMap::from([(
                    "Authorization".to_string(),
                    "Bearer still-bad".to_string(),
                )]))
            })
        }));
        assert!(transport
            .send_request(JsonRpcRequest::with_id(1, "tools/list".into(), None))
            .await
            .is_err());
        // Original attempt + exactly one retry
        assert_eq!(rejected.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn http_uses_server_negotiated_version_for_tools_and_notifications() {
        use axum::{http::HeaderMap, response::IntoResponse, routing::post, Json, Router};
        for version in ["2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"] {
            for sse in [false, true] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}/mcp", listener.local_addr().unwrap());
                let notifications = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let received = notifications.clone();
                let app = Router::new().route("/mcp", post(move |headers: HeaderMap, Json(request): Json<JsonRpcRequest>| {
                    let received = received.clone();
                    async move {
                        if request.method == "initialize" {
                            assert!(headers.get("MCP-Protocol-Version").is_none());
                            assert_eq!(request.params.as_ref().unwrap()["protocolVersion"], crate::protocol::MCP_PROTOCOL_VERSION);
                            let body = json!({"jsonrpc":"2.0", "id":request.id, "result": {
                                "protocolVersion": version, "capabilities":{"tools":{}},
                                "serverInfo":{"name":"older-server","version":"1"}
                            }});
                            return if sse {
                                ([("Content-Type", "text/event-stream")], format!("data: {body}\n\n")).into_response()
                            } else {
                                Json(body).into_response()
                            };
                        }
                        if headers.get("MCP-Protocol-Version").and_then(|h| h.to_str().ok()) != Some(version) {
                            return (axum::http::StatusCode::BAD_REQUEST, Json(json!({
                                "jsonrpc":"2.0", "id":request.id,
                                "error":{"code":-32000,"message":"Unsupported protocol version"}
                            }))).into_response();
                        }
                        if request.method == "notifications/initialized" {
                            received.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            return axum::http::StatusCode::ACCEPTED.into_response();
                        }
                        Json(json!({"jsonrpc":"2.0", "id":request.id, "result":{"tools":[]}})).into_response()
                    }
                }));
                let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
                let initialize = JsonRpcRequest::with_id(
                    1,
                    "initialize".into(),
                    Some(json!({
                        "protocolVersion": crate::protocol::MCP_PROTOCOL_VERSION,
                        "capabilities":{}, "clientInfo":{"name":"test","version":"1"}
                    })),
                );
                let response = transport.send_request(initialize.clone()).await.unwrap();
                assert!(response.error.is_none());
                transport
                    .send_request(JsonRpcRequest::new(
                        None,
                        "notifications/initialized".into(),
                        None,
                    ))
                    .await
                    .unwrap();
                assert_eq!(notifications.load(std::sync::atomic::Ordering::SeqCst), 1);
                let response = transport
                    .send_request(JsonRpcRequest::with_id(2, "tools/list".into(), None))
                    .await
                    .unwrap();
                assert!(response.error.is_none(), "{version}: {:?}", response.error);
                assert_eq!(response.result.unwrap()["tools"], json!([]));
                transport.disconnect().await.unwrap();
                server.abort();
            }
        }
    }

    #[tokio::test]
    async fn legacy_sse_initialize_records_version_from_persistent_stream() {
        use axum::{http::HeaderMap, response::IntoResponse, routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/sse", listener.local_addr().unwrap());
        let (messages, _) = tokio::sync::broadcast::channel::<String>(16);
        let outgoing = messages.clone();
        let app = Router::new().route("/sse", get(move || {
            let mut incoming = messages.subscribe();
            async move {
                let stream = async_stream::stream! {
                    yield Ok::<_, std::convert::Infallible>("event: endpoint\ndata: /sse\n\n".to_string());
                    while let Ok(message) = incoming.recv().await {
                        yield Ok(format!("event: message\ndata: {message}\n\n"));
                    }
                };
                ([("Content-Type", "text/event-stream")], axum::body::Body::from_stream(stream))
            }
        }).post(move |headers: HeaderMap, Json(request): Json<JsonRpcRequest>| {
            let outgoing = outgoing.clone();
            async move {
                let result = if request.method == "initialize" {
                    if request.params.as_ref().is_some_and(|p| p["reject"] == true) {
                        outgoing.send(json!({"jsonrpc":"2.0", "id":request.id,
                            "error":{"code":-32000,"message":"rejected initialization"}
                        }).to_string()).unwrap();
                        return axum::http::StatusCode::ACCEPTED.into_response();
                    }
                    json!({"protocolVersion":"2025-06-18"})
                } else {
                    assert_eq!(headers.get("MCP-Protocol-Version").unwrap(), "2025-06-18");
                    json!({"tools":[]})
                };
                outgoing.send(json!({"jsonrpc":"2.0", "id":request.id, "result":result}).to_string()).unwrap();
                axum::http::StatusCode::ACCEPTED.into_response()
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            let response = transport
                .send_request(JsonRpcRequest::with_id(
                    1,
                    "initialize".into(),
                    Some(json!({
                        "protocolVersion": crate::protocol::MCP_PROTOCOL_VERSION
                    })),
                ))
                .await
                .unwrap();
            assert!(response.error.is_none());
            let rejected = transport
                .send_request(JsonRpcRequest::with_id(
                    2,
                    "initialize".into(),
                    Some(json!({"reject":true})),
                ))
                .await
                .unwrap();
            assert!(rejected.error.is_some());
            let response = transport
                .send_request(JsonRpcRequest::with_id(3, "tools/list".into(), None))
                .await
                .unwrap();
            assert_eq!(response.result.unwrap()["tools"], json!([]));
        })
        .await
        .expect("legacy SSE handshake and subsequent requests should complete");
        transport.disconnect().await.unwrap();
        server.abort();
    }

    #[test]
    fn explicit_stateless_metadata_overrides_legacy_negotiation() {
        let request = JsonRpcRequest::with_id(
            1,
            "tools/list".into(),
            Some(json!({
                "_meta": {crate::protocol::meta_keys::PROTOCOL_VERSION: crate::protocol::MCP_PROTOCOL_VERSION_STATELESS}
            })),
        );
        let headers = mcp_request_headers(&request, Some("2025-06-18"));
        assert!(headers.contains(&(
            "MCP-Protocol-Version",
            crate::protocol::MCP_PROTOCOL_VERSION_STATELESS.to_string()
        )));
    }

    #[tokio::test]
    async fn streamable_http_get_uses_the_session_after_initialize_and_detects_expiry() {
        use axum::{
            http::{HeaderMap, StatusCode},
            response::IntoResponse,
            routing::get,
            Json, Router,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let session_gets = Arc::new(AtomicUsize::new(0));
        let drop_stream = Arc::new(tokio::sync::Notify::new());
        let app = Router::new().route("/mcp", get({
            let session_gets = session_gets.clone();
            let drop_stream = drop_stream.clone();
            move |headers: HeaderMap| {
                let session_gets = session_gets.clone();
                let drop_stream = drop_stream.clone();
                async move {
                    if !headers.contains_key("mcp-session-id") {
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                    assert_eq!(headers["mcp-session-id"], "upstream-session");
                    assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
                    if session_gets.fetch_add(1, Ordering::SeqCst) > 0 {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    let body = async_stream::stream! {
                        yield Ok::<_, std::convert::Infallible>(
                            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
                        );
                        drop_stream.notified().await;
                    };
                    ([("content-type", "text/event-stream")], axum::body::Body::from_stream(body)).into_response()
                }
            }
        }).post(|Json(request): Json<JsonRpcRequest>| async move {
            if request.method == "initialize" {
                return ([("Mcp-Session-Id", "upstream-session")], Json(json!({
                    "jsonrpc":"2.0", "id":request.id, "result":{"protocolVersion":"2025-11-25"}
                }))).into_response();
            }
            assert_eq!(request.method, "notifications/initialized");
            StatusCode::ACCEPTED.into_response()
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let (tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
        transport.set_notification_callback(Arc::new(move |notice| {
            let _ = tx.send(notice);
        }));

        transport
            .send_request(JsonRpcRequest::with_id(1, "initialize".into(), None))
            .await
            .unwrap();
        assert_eq!(session_gets.load(Ordering::SeqCst), 0);
        transport
            .send_request(JsonRpcRequest::new(
                None,
                "notifications/initialized".into(),
                None,
            ))
            .await
            .unwrap();
        let notice = tokio::time::timeout(Duration::from_secs(3), notices.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notice.method, "notifications/tools/list_changed");
        assert!(transport.is_healthy());

        drop_stream.notify_one();
        tokio::time::timeout(Duration::from_secs(4), async {
            while transport.is_healthy() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("expired upstream session must be eligible for recovery");
        assert_eq!(session_gets.load(Ordering::SeqCst), 2);
        transport.disconnect().await.unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn legacy_http_preserves_session_and_query_and_reads_open_sse() {
        use axum::{
            extract::Query, http::HeaderMap, response::IntoResponse, routing::post, Json, Router,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v2/mcp?toolsets=ddsql",
            listener.local_addr().unwrap()
        );
        let app = Router::new().route("/v2/mcp", post(
            |Query(query): Query<HashMap<String, String>>, headers: HeaderMap, Json(request): Json<JsonRpcRequest>| async move {
                assert_eq!(query.get("toolsets").map(String::as_str), Some("ddsql"));
                if request.method == "initialize" {
                    return ([("Mcp-Session-Id", "session-123")], Json(serde_json::json!({
                        "jsonrpc":"2.0", "id":request.id, "result": {"protocolVersion":"2025-11-25"}
                    }))).into_response();
                }
                assert_eq!(headers.get("Mcp-Session-Id").unwrap(), "session-123");
                if request.method == "notifications/initialized" {
                    return axum::http::StatusCode::ACCEPTED.into_response();
                }
                let stream = async_stream::stream! {
                    yield Ok::<_, std::convert::Infallible>("event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\r\n\r\n".to_string());
                    yield Ok(format!("event: message\r\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[]}}}}\r\n\r\n", request.id.unwrap()));
                    std::future::pending::<()>().await;
                };
                ([("Content-Type", "text/event-stream")], axum::body::Body::from_stream(stream)).into_response()
            }
        ));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let notifications = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let received = notifications.clone();
        transport.set_notification_callback(Arc::new(move |_| {
            received.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        transport
            .send_request(JsonRpcRequest::with_id(
                10,
                "initialize".into(),
                Some(json!({})),
            ))
            .await
            .unwrap();
        transport
            .send_request(JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: None,
                method: "notifications/initialized".into(),
                params: None,
            })
            .await
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            transport.send_request(JsonRpcRequest::with_id(
                42,
                "tools/call".into(),
                Some(json!({"name":"test"})),
            )),
        )
        .await
        .expect("return final result without waiting for stream closure")
        .unwrap();
        assert_eq!(result.id, json!(42));
        assert_eq!(notifications.load(std::sync::atomic::Ordering::SeqCst), 1);
        transport.disconnect().await.unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn modern_http_preserves_errors_and_receives_post_subscriptions() {
        use axum::{
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route("/mcp", get(|| async { axum::http::StatusCode::BAD_REQUEST }).merge(post(
            |Json(request): Json<JsonRpcRequest>| async move {
                if request.method == "subscriptions/listen" {
                    assert_eq!(request.params.as_ref().unwrap()["notifications"]["toolsListChanged"], true);
                    let stream = async_stream::stream! {
                        yield Ok::<_, std::convert::Infallible>("data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/subscriptions/acknowledged\",\"params\":{}}\n\n");
                        yield Ok("data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\",\"params\":{}}\n\n");
                        std::future::pending::<()>().await;
                    };
                    return ([("Content-Type", "text/event-stream")], axum::body::Body::from_stream(stream)).into_response();
                }
                (axum::http::StatusCode::BAD_REQUEST, Json(json!({
                    "jsonrpc":"2.0", "id":request.id,
                    "error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2026-07-28"]}}
                }))).into_response()
            }
        )));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let response = transport
            .send_request(JsonRpcRequest::with_id(
                42,
                "server/discover".into(),
                Some(json!({})),
            ))
            .await
            .unwrap();
        assert_eq!(response.id, json!(42));
        assert_eq!(response.error.unwrap().code, -32022);
        let received = Arc::new(tokio::sync::Notify::new());
        let signal = received.clone();
        transport.set_notification_callback(Arc::new(move |notification| {
            if notification.method == "notifications/tools/list_changed" {
                signal.notify_one();
            }
        }));
        transport.set_protocol_revision(crate::protocol::ProtocolRevision::V2026_07_28);
        tokio::time::timeout(Duration::from_secs(2), received.notified())
            .await
            .unwrap();
        transport.disconnect().await.unwrap();
        task.abort();
    }

    async fn next_stream_message(
        stream: &mut RpcStream,
    ) -> crate::transport::rpc_stream::RpcStreamMessage {
        tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("stream message in time")
            .expect("stream not ended")
            .expect("stream message ok")
    }

    /// Signals when the server's response body is dropped (client went away).
    struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    /// Streamable HTTP: one POST answered with an SSE body carrying several
    /// correlated notifications before the final result. Uncorrelated
    /// notifications reach the generic callback.
    #[tokio::test]
    async fn rpc_stream_reads_many_results_from_post_sse() {
        use crate::transport::rpc_stream::RpcStreamMessage;
        use axum::{
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/mcp",
            get(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }).merge(post(
                |Json(request): Json<JsonRpcRequest>| async move {
                    assert_eq!(request.method, "events/stream");
                    let id = request.id.clone().unwrap();
                    let tag = json!({ "io.modelcontextprotocol/subscriptionId": id });
                    let events = vec![
                        json!({"jsonrpc":"2.0","method":"notifications/events/active","params":{"_meta":tag}}),
                        json!({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info"}}),
                        json!({"jsonrpc":"2.0","method":"notifications/events/event","params":{"n":1,"_meta":tag}}),
                        json!({"jsonrpc":"2.0","method":"notifications/events/heartbeat","params":{"_meta":tag}}),
                        json!({"jsonrpc":"2.0","id":id,"result":{"resultType":"complete"}}),
                    ];
                    let stream = async_stream::stream! {
                        for event in events {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            yield Ok::<_, std::convert::Infallible>(format!("event: message\ndata: {event}\n\n"));
                        }
                    };
                    ([("Content-Type", "text/event-stream")], axum::body::Body::from_stream(stream))
                        .into_response()
                },
            )),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let generic = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = generic.clone();
        transport.set_notification_callback(Arc::new(move |n: JsonRpcNotification| {
            seen.lock().push(n.method)
        }));

        let mut stream = transport
            .open_rpc_stream(
                JsonRpcRequest::with_id(5, "events/stream".into(), Some(json!({}))),
                8,
            )
            .await
            .unwrap();
        let mut methods = Vec::new();
        loop {
            match next_stream_message(&mut stream).await {
                RpcStreamMessage::Notification(n) => {
                    assert_eq!(
                        crate::transport::rpc_stream::subscription_id(&n),
                        Some(&json!(5))
                    );
                    methods.push(n.method);
                }
                RpcStreamMessage::Result(r) => {
                    assert_eq!(r.id, json!(5));
                    assert_eq!(r.result, Some(json!({"resultType": "complete"})));
                    break;
                }
            }
        }
        assert_eq!(
            methods,
            vec![
                "notifications/events/active",
                "notifications/events/event",
                "notifications/events/heartbeat"
            ]
        );
        assert!(stream.next().await.is_none());
        assert_eq!(*generic.lock(), vec!["notifications/message".to_string()]);
        transport.disconnect().await.unwrap();
        task.abort();
    }

    /// Dropping the stream drops the HTTP response body, which is how a
    /// Streamable HTTP request is cancelled.
    #[tokio::test]
    async fn dropping_rpc_stream_closes_the_http_body() {
        use axum::{
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        let closed_tx = Arc::new(parking_lot::Mutex::new(Some(closed_tx)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/mcp",
            get(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }).merge(post(
                move |Json(request): Json<JsonRpcRequest>| {
                    let closed_tx = closed_tx.clone();
                    async move {
                        let id = request.id.clone().unwrap();
                        let guard = DropSignal(closed_tx.lock().take());
                        let stream = async_stream::stream! {
                            let _guard = guard;
                            yield Ok::<_, std::convert::Infallible>(format!(
                                "data: {}\n\n",
                                json!({"jsonrpc":"2.0","method":"notifications/events/active",
                                       "params":{"_meta":{"io.modelcontextprotocol/subscriptionId":id}}})
                            ));
                            std::future::pending::<()>().await;
                        };
                        ([("Content-Type", "text/event-stream")], axum::body::Body::from_stream(stream))
                            .into_response()
                    }
                },
            )),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let mut stream = transport
            .open_rpc_stream(JsonRpcRequest::with_id(1, "events/stream".into(), None), 4)
            .await
            .unwrap();
        next_stream_message(&mut stream).await;
        drop(stream);
        tokio::time::timeout(Duration::from_secs(5), closed_rx)
            .await
            .expect("server saw the body closed")
            .unwrap();
        assert!(transport.streams.read().is_empty());
        transport.disconnect().await.unwrap();
        task.abort();
    }

    /// Legacy servers acknowledge the POST and deliver the stream's messages
    /// on the persistent GET stream.
    #[tokio::test]
    async fn rpc_stream_routes_messages_from_the_get_stream() {
        use crate::transport::rpc_stream::RpcStreamMessage;
        use axum::{
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };
        let (events_tx, _) = tokio::sync::broadcast::channel::<String>(16);
        let get_events = events_tx.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/mcp",
            get(move || {
                let mut rx = get_events.subscribe();
                async move {
                    let stream = async_stream::stream! {
                        yield Ok::<_, std::convert::Infallible>(": open\n\n".to_string());
                        while let Ok(event) = rx.recv().await {
                            yield Ok(format!("data: {event}\n\n"));
                        }
                    };
                    ([("Content-Type", "text/event-stream")], axum::body::Body::from_stream(stream))
                        .into_response()
                }
            })
            .merge(post(move |Json(request): Json<JsonRpcRequest>| {
                let events_tx = events_tx.clone();
                async move {
                    let id = request.id.clone().unwrap();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        let tag = json!({ "io.modelcontextprotocol/subscriptionId": id });
                        let _ = events_tx.send(json!({"jsonrpc":"2.0","method":"notifications/events/event","params":{"_meta":tag}}).to_string());
                        let _ = events_tx.send(json!({"jsonrpc":"2.0","id":id,"result":{"resultType":"complete"}}).to_string());
                    });
                    (axum::http::StatusCode::ACCEPTED, "Accepted").into_response()
                }
            })),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let mut stream = transport
            .open_rpc_stream(
                JsonRpcRequest::new(Some(json!("s-1")), "events/stream".into(), None),
                4,
            )
            .await
            .unwrap();
        match next_stream_message(&mut stream).await {
            RpcStreamMessage::Notification(n) => {
                assert_eq!(n.method, "notifications/events/event");
                assert_eq!(
                    crate::transport::rpc_stream::subscription_id(&n),
                    Some(&json!("s-1"))
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        match next_stream_message(&mut stream).await {
            RpcStreamMessage::Result(r) => assert_eq!(r.id, json!("s-1")),
            other => panic!("unexpected {other:?}"),
        }
        transport.disconnect().await.unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn test_request_id_generation() {
        let transport = SseTransport {
            url: "http://localhost:3000".to_string(),
            message_endpoint: Arc::new(RwLock::new(None)),
            session_id: Arc::new(RwLock::new(None)),
            session_initialized: Arc::default(),
            negotiated_version: Arc::new(RwLock::new(None)),
            client: Client::new(),
            headers: Arc::new(RwLock::new(HashMap::new())),
            auth_refresher: Arc::new(RwLock::new(None)),
            pending: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(RwLock::new(1)),
            wire_ids: Arc::default(),
            progress: Arc::default(),
            closed: Arc::new(RwLock::new(false)),
            notification_callback: Arc::new(RwLock::new(None)),
            request_callback: Arc::new(RwLock::new(None)),
            stream_task: Arc::new(RwLock::new(None)),
            streams: Arc::new(RwLock::new(HashMap::new())),
        };

        assert_eq!(transport.next_request_id(), 1);
        assert_eq!(transport.next_request_id(), 2);
        assert_eq!(transport.next_request_id(), 3);
    }

    /// A legacy SSE server may acknowledge a POST with a plain-text body (the
    /// TypeScript SDK answers 202 "Accepted") and send the result on the
    /// stream; that must not be treated as a malformed inline response.
    #[test]
    fn inline_response_json_ignores_plain_acknowledgements() {
        assert_eq!(SseTransport::inline_response_json("Accepted"), None);
        assert_eq!(SseTransport::inline_response_json("  \n"), None);
        assert_eq!(
            SseTransport::inline_response_json("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}")
                .as_deref(),
            Some("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}")
        );
        assert_eq!(
            SseTransport::inline_response_json(
                "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n"
            )
            .as_deref(),
            Some("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}")
        );
    }

    #[test]
    fn test_parse_sse_response_plain_json() {
        // Test plain JSON (not wrapped in SSE format)
        let plain_json = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let result = SseTransport::parse_sse_response(plain_json);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), plain_json);
    }

    #[test]
    fn test_parse_sse_response_sse_format() {
        // Test SSE format
        let sse_text = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
        let result = SseTransport::parse_sse_response(sse_text);
        assert!(result.is_ok());
        assert!(result.unwrap().contains("jsonrpc"));
    }

    #[test]
    fn test_normalize_response_id() {
        // Test null ID
        assert_eq!(
            SseTransport::normalize_response_id(&Value::Null),
            "__null_id__"
        );

        // Test numeric ID
        assert_eq!(SseTransport::normalize_response_id(&json!(42)), "42");

        // Test string ID
        assert_eq!(
            SseTransport::normalize_response_id(&json!("abc")),
            "\"abc\""
        );
    }

    #[test]
    fn test_json_rpc_request_serialization() {
        let request = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(1)),
            method: "test_method".to_string(),
            params: Some(json!({"key": "value"})),
        };

        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"jsonrpc\":\"2.0\""));
        assert!(json.contains("\"method\":\"test_method\""));
    }

    /// A server→client request inside a POST's SSE body is answered while
    /// the body keeps being read: a notification sent after the request
    /// (here the server cancelling it) arrives before the answer is posted.
    #[tokio::test]
    async fn post_sse_request_is_answered_while_the_body_is_still_read() {
        use axum::{
            body::Bytes,
            response::IntoResponse,
            routing::{get, post},
            Router,
        };
        let answered = Arc::new(tokio::sync::Notify::new());
        let answered_server = answered.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/mcp",
            get(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }).merge(post(
                move |body: Bytes| {
                    let answered = answered_server.clone();
                    async move {
                        let message: Value = serde_json::from_slice(&body).unwrap();
                        if message.get("method").is_none() {
                            assert_eq!(message["id"], "s1");
                            answered.notify_one();
                            return axum::http::StatusCode::ACCEPTED.into_response();
                        }
                        let id = message["id"].clone();
                        let stream = async_stream::stream! {
                            yield Ok::<_, std::convert::Infallible>(
                                "data: {\"jsonrpc\":\"2.0\",\"id\":\"s1\",\"method\":\"sampling/createMessage\",\"params\":{}}\n\n".to_string());
                            yield Ok("data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":\"s1\"}}\n\n".to_string());
                            answered.notified().await;
                            yield Ok(format!("data: {}\n\n", json!({"jsonrpc":"2.0","id":id,"result":{"content":[]}})));
                        };
                        (
                            [("Content-Type", "text/event-stream")],
                            axum::body::Body::from_stream(stream),
                        )
                            .into_response()
                    }
                },
            )),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        let cancelled = Arc::new(tokio::sync::Notify::new());
        let signal = cancelled.clone();
        transport.set_notification_callback(Arc::new(move |notification| {
            if notification.method == "notifications/cancelled" {
                signal.notify_one();
            }
        }));
        let wait = cancelled.clone();
        crate::transport::Transport::set_request_callback(
            &transport,
            Arc::new(move |request: JsonRpcRequest| {
                let wait = wait.clone();
                Box::pin(async move {
                    // Answer only once the later notification was read.
                    wait.notified().await;
                    JsonRpcResponse::success(request.id.unwrap(), json!({}))
                })
            }),
        );
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            transport.send_request(JsonRpcRequest::with_id(
                7,
                "tools/call".into(),
                Some(json!({"name": "t"})),
            )),
        )
        .await
        .expect("the request callback must not block reading the body")
        .unwrap();
        assert_eq!(response.id, json!(7));
        transport.disconnect().await.unwrap();
        task.abort();
    }

    /// A request carrying the reserved `_meta` key (as the Push Relay
    /// attaches it) next to an ordinary `_meta` entry.
    fn with_param_headers(id: Option<i64>, method: &str) -> JsonRpcRequest {
        let mut params = json!({"name": "t", "_meta": {"progressToken": "p"}});
        crate::transport::param_headers::attach(
            &mut params,
            &[("Mcp-Param-Region".to_string(), "eu".to_string())],
        );
        JsonRpcRequest::new(id.map(Value::from), method.to_string(), Some(params))
    }

    /// What an upstream received: the `Mcp-Param-Region` header and the body.
    type Received = Arc<parking_lot::Mutex<Vec<(Option<String>, Value)>>>;

    async fn wait_for_received(received: &Received, expected: usize) {
        for _ in 0..250 {
            if received.lock().len() >= expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn assert_reserved_key_never_sent(received: &Received, expected: usize) {
        let received = received.lock();
        assert_eq!(received.len(), expected, "{received:?}");
        for (header, body) in received.iter() {
            assert!(
                !body
                    .to_string()
                    .contains(crate::transport::param_headers::PARAM_HEADERS_META),
                "reserved key reached the upstream: {body}"
            );
            assert_eq!(body["params"]["_meta"]["progressToken"], "p", "{body}");
            assert_eq!(header.as_deref(), Some("eu"), "sent as a header instead");
        }
    }

    /// Streamable HTTP: `send_request` (request and notification),
    /// `stream_request` and `open_rpc_stream` all send the computed headers
    /// and never the reserved key.
    #[tokio::test]
    async fn streamable_http_never_sends_the_reserved_meta_key() {
        use axum::{
            http::HeaderMap,
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let received: Received = Arc::default();
        let seen = received.clone();
        let app = Router::new().route(
            "/mcp",
            get(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }).merge(post(
                move |headers: HeaderMap, Json(body): Json<Value>| {
                    let seen = seen.clone();
                    async move {
                        let header = headers
                            .get("Mcp-Param-Region")
                            .and_then(|h| h.to_str().ok())
                            .map(str::to_string);
                        let id = body["id"].clone();
                        seen.lock().push((header, body));
                        if id.is_null() {
                            return axum::http::StatusCode::ACCEPTED.into_response();
                        }
                        let answer = json!({"jsonrpc": "2.0", "id": id, "result": {}});
                        (
                            [("Content-Type", "text/event-stream")],
                            format!("data: {answer}\n\n"),
                        )
                            .into_response()
                    }
                },
            )),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();

        transport
            .send_request(with_param_headers(Some(1), "tools/call"))
            .await
            .unwrap();
        transport
            .send_request(with_param_headers(None, "notifications/progress"))
            .await
            .unwrap();
        let mut chunks = transport
            .stream_request(with_param_headers(Some(2), "tools/call"))
            .await
            .unwrap();
        while tokio::time::timeout(Duration::from_secs(5), chunks.next())
            .await
            .expect("stream chunk in time")
            .is_some()
        {}
        let mut stream = transport
            .open_rpc_stream(with_param_headers(Some(3), "events/stream"), 4)
            .await
            .unwrap();
        while !matches!(
            next_stream_message(&mut stream).await,
            crate::transport::rpc_stream::RpcStreamMessage::Result(_)
        ) {}
        // A notification's POST may still be in flight
        wait_for_received(&received, 4).await;
        assert_reserved_key_never_sent(&received, 4);
        transport.disconnect().await.unwrap();
        task.abort();
    }

    /// Legacy HTTP+SSE: the POSTs to the endpoint the stream named carry the
    /// headers and never the reserved key.
    #[tokio::test]
    async fn legacy_sse_never_sends_the_reserved_meta_key() {
        use axum::{http::HeaderMap, response::IntoResponse, routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/sse", listener.local_addr().unwrap());
        let (messages, _) = tokio::sync::broadcast::channel::<String>(16);
        let outgoing = messages.clone();
        let received: Received = Arc::default();
        let seen = received.clone();
        let app = Router::new().route(
            "/sse",
            get(move || {
                let mut incoming = messages.subscribe();
                async move {
                    let stream = async_stream::stream! {
                        yield Ok::<_, std::convert::Infallible>("event: endpoint\ndata: /sse\n\n".to_string());
                        while let Ok(message) = incoming.recv().await {
                            yield Ok(format!("event: message\ndata: {message}\n\n"));
                        }
                    };
                    (
                        [("Content-Type", "text/event-stream")],
                        axum::body::Body::from_stream(stream),
                    )
                }
            })
            .post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let outgoing = outgoing.clone();
                let seen = seen.clone();
                async move {
                    let id = body["id"].clone();
                    if body["method"] != "initialize" {
                        let header = headers
                            .get("Mcp-Param-Region")
                            .and_then(|h| h.to_str().ok())
                            .map(str::to_string);
                        seen.lock().push((header, body));
                    }
                    if !id.is_null() {
                        let result = json!({"protocolVersion": "2024-11-05"});
                        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
                        outgoing.send(answer.to_string()).unwrap();
                    }
                    axum::http::StatusCode::ACCEPTED.into_response()
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let transport = SseTransport::connect(url, HashMap::new()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            transport
                .send_request(JsonRpcRequest::with_id(
                    1,
                    "initialize".into(),
                    Some(json!({"protocolVersion": "2024-11-05"})),
                ))
                .await
                .unwrap();
            transport
                .send_request(with_param_headers(Some(2), "tools/call"))
                .await
                .unwrap();
            transport
                .send_request(with_param_headers(None, "notifications/progress"))
                .await
                .unwrap();
        })
        .await
        .expect("legacy requests complete");
        wait_for_received(&received, 2).await;
        assert_reserved_key_never_sent(&received, 2);
        transport.disconnect().await.unwrap();
        task.abort();
    }
}
