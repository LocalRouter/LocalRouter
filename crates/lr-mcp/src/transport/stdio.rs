//! STDIO transport for MCP
//!
//! Spawns a subprocess and communicates via stdin/stdout using JSON-RPC 2.0.
//! This is the most common transport type for MCP servers.

use crate::protocol::{JsonRpcMessage, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse};
use crate::transport::process_tree::ProcessTree;
use crate::transport::rpc_stream::{self, RpcStream, StreamRegistry};
use crate::transport::Transport;
use async_trait::async_trait;
use lr_types::{AppError, AppResult};
use lr_utils::sandbox;
use parking_lot::RwLock;
use serde_json::Value;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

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

/// Notification callback type for STDIO transport
pub type StdioNotificationCallback = Arc<dyn Fn(JsonRpcNotification) + Send + Sync>;

/// Request callback type for STDIO transport (for server-initiated requests like sampling/elicitation)
/// Returns a future that resolves to the response
pub type StdioRequestCallback = Arc<
    dyn Fn(
            JsonRpcRequest,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JsonRpcResponse> + Send>>
        + Send
        + Sync,
>;

/// The file `program` names on Windows, where only `.exe` is implied when a
/// process is started by a bare name: `npx` and most tools installed by a
/// package manager exist only as `.cmd`. Looked up in the PATH the server
/// gets. A name that is not found is returned as it is, for the error of the
/// spawn.
#[cfg(windows)]
fn resolve_program(
    program: &str,
    env: &HashMap<String, String>,
    cwd: Option<&std::path::Path>,
) -> String {
    if std::path::Path::new(program).components().count() != 1 {
        return program.to_string();
    }
    let path = env
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| std::ffi::OsString::from(value))
        .or_else(|| std::env::var_os("PATH"));
    let cwd = cwd
        .map(std::path::Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    which::which_in(program, path, cwd)
        .ok()
        .and_then(|found| found.into_os_string().into_string().ok())
        .unwrap_or_else(|| program.to_string())
}

/// Largest single JSON-RPC line accepted from a child process (16 MiB).
const MAX_STDIO_LINE_BYTES: usize = 16 * 1024 * 1024;

/// The write side of the child's stdin, one JSON-RPC message per line.
#[derive(Clone)]
struct StdinWriter {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    /// Cancelled when the transport is closed: gives up unfinished writes.
    closing: CancellationToken,
}

impl StdinWriter {
    fn new(stdin: Option<ChildStdin>) -> Self {
        Self {
            stdin: Arc::new(Mutex::new(stdin)),
            closing: CancellationToken::new(),
        }
    }

    /// Write one message as a line.
    ///
    /// A server that is busy may read nothing for a while, so a message
    /// larger than the pipe takes as long to write. The line is written by a
    /// task of its own: neither a caller that is cancelled nor one that stops
    /// waiting after `timeout` leaves half a line behind, which would swallow
    /// the next message. After a timeout the message is still delivered once
    /// the server reads it.
    async fn write(
        &self,
        message: &impl serde::Serialize,
        timeout: std::time::Duration,
    ) -> AppResult<()> {
        let mut line = serde_json::to_string(message)
            .map_err(|e| AppError::Mcp(format!("Failed to serialize message: {}", e)))?;
        line.push('\n');
        let writer = self.clone();
        let write = tokio::spawn(async move {
            let write = async {
                let mut guard = writer.stdin.lock().await;
                let stdin = guard
                    .as_mut()
                    .ok_or_else(|| AppError::Mcp("Stdin not available".to_string()))?;
                stdin
                    .write_all(line.as_bytes())
                    .await
                    .map_err(|e| AppError::Mcp(format!("Failed to write to stdin: {}", e)))?;
                stdin
                    .flush()
                    .await
                    .map_err(|e| AppError::Mcp(format!("Failed to flush stdin: {}", e)))
            };
            writer
                .closing
                .run_until_cancelled(write)
                .await
                .unwrap_or_else(|| Err(AppError::Mcp("Transport is closed".to_string())))
        });
        match tokio::time::timeout(timeout, write).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AppError::Mcp("Stdin writer stopped".to_string())),
            Err(_) => Err(AppError::McpRequestTimeout(
                "Request timeout: the MCP server does not read its input".to_string(),
            )),
        }
    }

    /// Give up unfinished writes and close the child's stdin.
    async fn close(&self) {
        self.closing.cancel();
        self.stdin.lock().await.take();
    }
}

/// STDIO transport implementation
///
/// Manages a subprocess with JSON-RPC communication over stdin/stdout.
/// Supports concurrent requests with request/response correlation.
/// Supports notification handling for server-initiated messages.
pub struct StdioTransport {
    /// The server process and what it started; `None` once it was stopped
    child: RwLock<Option<ProcessTree>>,

    /// Writes messages to the server's stdin
    stdin: StdinWriter,

    /// Pending requests waiting for responses
    /// Maps request ID to response sender
    pending: Arc<RwLock<HashMap<String, oneshot::Sender<JsonRpcResponse>>>>,

    /// Next request ID
    next_id: Arc<RwLock<u64>>,
    /// Wire ids of in-flight requests, for cancellations.
    wire_ids: Arc<super::WireIds>,
    /// Progress tokens of in-flight requests, for their timeouts.
    progress: Arc<super::ProgressTimers>,

    /// Whether the transport is closed
    closed: Arc<RwLock<bool>>,

    /// Notification callback (optional)
    notification_callback: Arc<RwLock<Option<StdioNotificationCallback>>>,

    /// Request callback for server-initiated requests like sampling/elicitation (optional)
    request_callback: Arc<RwLock<Option<StdioRequestCallback>>>,

    /// Background reader task handle (for cancellation)
    reader_task: RwLock<Option<JoinHandle<()>>>,

    /// Open long-lived requests (see [`Transport::open_rpc_stream`])
    streams: StreamRegistry,
}

impl StdioTransport {
    /// Spawn a new MCP server process with STDIO transport
    ///
    /// # Arguments
    /// * `command` - The command to execute (e.g., "npx")
    /// * `args` - Command arguments (e.g., ["-y", "@modelcontextprotocol/server-everything"])
    /// * `env` - Environment variables to set
    ///
    /// The process inherits LocalRouter's own working directory. Prefer
    /// [`Self::spawn_in`] for configured servers, which pins an explicit one.
    ///
    /// # Returns
    /// * The transport instance with the running process
    pub async fn spawn(
        command: String,
        args: Vec<String>,
        env: HashMap<String, String>,
    ) -> AppResult<Self> {
        Self::spawn_in(command, args, env, None).await
    }

    /// Spawn a new MCP server process in an explicit working directory.
    ///
    /// `cwd` of `None` inherits LocalRouter's working directory, which on a GUI
    /// launch is `/` — callers with a config should pass
    /// `McpTransportConfig::resolve_stdio_cwd()` instead.
    pub async fn spawn_in(
        command: String,
        args: Vec<String>,
        env: HashMap<String, String>,
        cwd: Option<std::path::PathBuf>,
    ) -> AppResult<Self> {
        tracing::debug!(
            "Spawning MCP STDIO process: {} {:?} (cwd: {:?})",
            command,
            args,
            cwd
        );

        // Fail with a directed message rather than the opaque OS error the
        // spawn would otherwise produce for a missing/!dir working directory.
        //
        // Skipped when proxying to the host: inside a Flatpak sandbox the path
        // is resolved on the *host*, and a directory outside our exported
        // filesystem is invisible here even though the host process can enter
        // it. Let the host report the failure instead of rejecting it wrongly.
        if let Some(dir) = &cwd {
            if !sandbox::current().needs_host_proxy() && !dir.is_dir() {
                return Err(AppError::Mcp(format!(
                    "Working directory for MCP process '{}' is not an existing directory: {}",
                    command,
                    dir.display()
                )));
            }
        }

        // Assemble the final environment before handing it to the sandbox
        // helper: under Flatpak `flatpak-spawn` hands it to the host process,
        // so it has to be complete by then.
        let mut env = env;
        if let Some(dir) = &cwd {
            // The child inherits our environment, so a stale inherited `PWD`
            // would disagree with the directory we just set — shells and
            // scripts read `$PWD` rather than calling getcwd(). An explicitly
            // configured PWD still wins, as with every other env var.
            if !env.contains_key("PWD") {
                if let Some(dir_str) = dir.to_str() {
                    env.insert("PWD".to_string(), dir_str.to_string());
                }
            }
        }

        // MCP servers (`npx`, `uvx`, …) live on the host. Inside a Flatpak
        // sandbox they are not on our filesystem at all, so this rewrites the
        // invocation to proxy through `flatpak-spawn --host`. From a Snap or
        // AppImage they run without the package's libraries.
        #[cfg(windows)]
        let program = resolve_program(&command, &env, cwd.as_deref());
        #[cfg(not(windows))]
        let program = command.clone();
        let invocation = sandbox::host_invocation(&program, env, cwd.as_deref());

        // Spawn the child process
        let mut cmd = Command::from(invocation.into_command());
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()); // Discard stderr to prevent pipe buffer deadlock
                                    // Under Flatpak the working directory travels as `--directory=`; the
                                    // host path is meaningless to the `flatpak-spawn` process itself.
        if !sandbox::current().needs_host_proxy() {
            if let Some(dir) = &cwd {
                cmd.current_dir(dir);
            }
        }
        let mut process = ProcessTree::spawn(&mut cmd).map_err(|e| {
            AppError::Mcp(format!("Failed to spawn MCP process '{}': {}", command, e))
        })?;

        // Take stdin and stdout handles
        let child = process.child_mut();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppError::Mcp("Failed to capture stdin of MCP process".to_string()))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::Mcp("Failed to capture stdout of MCP process".to_string()))?;

        // Create transport instance
        let pending = Arc::new(RwLock::new(HashMap::new()));
        let closed = Arc::new(RwLock::new(false));
        let notification_callback = Arc::new(RwLock::new(None));
        let request_callback = Arc::new(RwLock::new(None));
        let stdin = StdinWriter::new(Some(stdin));
        let streams: StreamRegistry = Arc::new(RwLock::new(HashMap::new()));

        // Start reading stdout in background
        let progress: Arc<super::ProgressTimers> = Arc::default();
        let reader_task = Self::start_stdout_reader(
            stdout,
            pending.clone(),
            closed.clone(),
            notification_callback.clone(),
            request_callback.clone(),
            stdin.clone(),
            streams.clone(),
            progress.clone(),
        );

        let transport = Self {
            child: RwLock::new(Some(process)),
            stdin,
            pending,
            next_id: Arc::new(RwLock::new(1)),
            wire_ids: Arc::default(),
            progress,
            closed,
            notification_callback,
            request_callback,
            reader_task: RwLock::new(Some(reader_task)),
            streams,
        };

        tracing::debug!("MCP STDIO process spawned successfully");

        Ok(transport)
    }

    /// Set a notification callback
    ///
    /// # Arguments
    /// * `callback` - The callback to invoke when notifications are received
    pub fn set_notification_callback(&self, callback: StdioNotificationCallback) {
        *self.notification_callback.write() = Some(callback);
    }

    /// Set a request callback for server-initiated requests (sampling, elicitation, etc.)
    ///
    /// # Arguments
    /// * `callback` - The callback to invoke when requests are received from the server
    pub fn set_request_callback(&self, callback: StdioRequestCallback) {
        *self.request_callback.write() = Some(callback);
    }

    /// Start background task to read stdout and dispatch responses/notifications/requests
    ///
    /// Returns a JoinHandle that can be used to cancel the task.
    fn start_stdout_reader(
        stdout: ChildStdout,
        pending: Arc<RwLock<HashMap<String, oneshot::Sender<JsonRpcResponse>>>>,
        closed: Arc<RwLock<bool>>,
        notification_callback: Arc<RwLock<Option<StdioNotificationCallback>>>,
        request_callback: Arc<RwLock<Option<StdioRequestCallback>>>,
        stdin: StdinWriter,
        streams: StreamRegistry,
        progress: Arc<super::ProgressTimers>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            tracing::debug!("STDIO stdout reader task started");

            loop {
                line.clear();

                // Bound a single JSON-RPC line: the child process decides when
                // to send a newline, so read through a `take` so one endless
                // line cannot grow memory without bound.
                let read = (&mut reader)
                    .take(MAX_STDIO_LINE_BYTES as u64 + 1)
                    .read_line(&mut line)
                    .await;
                match read {
                    Ok(n) if n > MAX_STDIO_LINE_BYTES => {
                        tracing::error!(
                            "MCP STDIO message exceeds {} MiB; closing transport",
                            MAX_STDIO_LINE_BYTES / (1024 * 1024)
                        );
                        *closed.write() = true;
                        break;
                    }
                    Ok(0) => {
                        // EOF - process terminated
                        tracing::debug!("MCP STDIO process stdout closed (EOF)");
                        *closed.write() = true;
                        break;
                    }
                    Ok(n) => {
                        tracing::debug!("STDIO stdout received {} bytes", n);
                        // Parse JSON-RPC message (could be response, notification, or request)
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }

                        match serde_json::from_str::<JsonRpcMessage>(trimmed) {
                            Ok(JsonRpcMessage::Response(response)) => {
                                // Handle response using normalized ID
                                let id_str = normalize_response_id(&response.id);
                                let sender = pending.write().remove(&id_str);
                                if let Some(sender) = sender {
                                    // Send response to waiting caller
                                    if sender.send(response).is_err() {
                                        tracing::warn!(
                                            "Failed to send response for request ID: {} (receiver dropped)",
                                            id_str
                                        );
                                    }
                                } else if let Some(stream) =
                                    rpc_stream::take_stream_for_response(&streams, &response)
                                {
                                    stream.finish(response).await;
                                } else {
                                    tracing::warn!(
                                        "Received response for unknown request ID: {}",
                                        id_str
                                    );
                                }
                            }
                            Ok(JsonRpcMessage::Notification(notification)) => {
                                // Handle notification
                                tracing::debug!("Received notification: {}", notification.method);
                                progress
                                    .observe(&notification.method, notification.params.as_ref());
                                if let Some(stream) =
                                    rpc_stream::stream_for_notification(&streams, &notification)
                                {
                                    // Waiting here is the backpressure: a full
                                    // consumer buffer stops reading the pipe.
                                    if !stream.notify(notification).await {
                                        streams.write().retain(|_, s| !s.is_closed());
                                    }
                                } else if let Some(callback) = notification_callback.read().clone()
                                {
                                    callback(notification);
                                }
                            }
                            Ok(JsonRpcMessage::Request(request)) => {
                                // Handle server-initiated request (sampling, elicitation, roots/list)
                                tracing::info!(
                                    "Received request from server: method={}, id={:?}",
                                    request.method,
                                    request.id
                                );

                                // Get the callback if registered
                                let callback = request_callback.read().clone();
                                if let Some(callback) = callback {
                                    let stdin_clone = stdin.clone();
                                    let request_id = request.id.clone();

                                    // Spawn a task to handle the request asynchronously
                                    tokio::spawn(async move {
                                        // Call the handler and get the response
                                        let response = callback(request).await;

                                        // Send response back to the server via stdin
                                        match stdin_clone
                                            .write(&response, super::REQUEST_TIMEOUT)
                                            .await
                                        {
                                            Ok(()) => tracing::debug!(
                                                "Sent response for server request {:?}",
                                                request_id
                                            ),
                                            Err(e) => tracing::error!(
                                                "Failed to answer server request {:?}: {}",
                                                request_id,
                                                e
                                            ),
                                        }
                                    });
                                } else {
                                    tracing::warn!(
                                        "No request callback registered, ignoring server request: {}",
                                        request.method
                                    );
                                }
                            }
                            Err(e) => {
                                tracing::error!(
                                    "The MCP server wrote a line of {} bytes to stdout that is no JSON-RPC message ({}); the trace log level shows it",
                                    trimmed.len(),
                                    lr_types::errors::json_error_place(&e)
                                );
                                tracing::trace!("Line that is no JSON-RPC message: {trimmed}");
                            }
                        }
                    }
                    Err(e) => {
                        tracing::error!("Error reading from MCP process stdout: {}", e);
                        *closed.write() = true;
                        break;
                    }
                }
            }

            // Nobody can answer what is still being written
            stdin.closing.cancel();
            // Clean up pending requests on shutdown
            let mut pending = pending.write();
            for (id, _sender) in pending.drain() {
                tracing::warn!("Request ID {} terminated without response", id);
            }
            // Dropping the sinks ends each open stream with an error
            streams.write().clear();
        })
    }

    /// Generate the next request ID
    fn next_request_id(&self) -> u64 {
        let mut next_id = self.next_id.write();
        let id = *next_id;
        *next_id += 1;
        id
    }

    /// Tell the server that nobody waits for `request` any more, so one that
    /// is busy does not work through stale requests later.
    fn cancel_timed_out(&self, request: &JsonRpcRequest) {
        // MCP forbids cancelling `initialize`
        if request.method == "initialize" {
            return;
        }
        let cancelled = JsonRpcRequest::new(
            None,
            "notifications/cancelled".to_string(),
            Some(serde_json::json!({
                "requestId": request.id,
                "reason": "Request timed out",
            })),
        );
        let stdin = self.stdin.clone();
        tokio::spawn(async move {
            if let Err(e) = stdin.write(&cancelled, super::REQUEST_TIMEOUT).await {
                tracing::debug!("Could not cancel a timed-out MCP request: {}", e);
            }
        });
    }

    /// Check if the process is still running
    pub fn is_alive(&self) -> bool {
        if *self.closed.read() {
            return false;
        }

        let mut child = self.child.write();
        let Some(process) = child.as_mut() else {
            return false;
        };
        match process.has_exited() {
            Ok(false) => true,
            Ok(true) => {
                // End what the process left running, right away: its id is
                // only certain to name its group until that is empty.
                if let Some(process) = child.take() {
                    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                        runtime.spawn(process.stop());
                    }
                }
                false
            }
            Err(e) => {
                tracing::error!("Error checking process status: {}", e);
                false
            }
        }
    }

    /// Stop the server, with every process it started, and cancel the reader
    /// task. The server gets a moment to exit by itself when its stdin closes.
    pub async fn kill(&self) -> AppResult<()> {
        tracing::info!("Stopping MCP STDIO process");

        *self.closed.write() = true;

        // Abort the reader task first
        if let Some(task) = self.reader_task.write().take() {
            task.abort();
            tracing::debug!("STDIO reader task aborted");
        }
        // The aborted reader never runs its cleanup: wake the waiters here
        // (dropped senders fail them now instead of at their timeout) and end
        // the open streams with an error.
        self.pending.write().clear();
        self.streams.write().clear();

        self.stdin.close().await;
        let process = self.child.write().take();
        if let Some(process) = process {
            process.stop().await;
        }

        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        // The process, if not stopped before, is killed when its
        // `ProcessTree` drops with this. A write still waiting for the
        // server and the reader hold parts of the transport: end them.
        self.stdin.closing.cancel();
        if let Some(task) = self.reader_task.get_mut().take() {
            task.abort();
        }
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn send_request(&self, mut request: JsonRpcRequest) -> AppResult<JsonRpcResponse> {
        // Mcp-Param-* headers exist only on Streamable HTTP
        let _ = super::param_headers::take(&mut request);
        self.wire_ids.translate_cancel(&mut request);
        if *self.closed.read() {
            return Err(AppError::Mcp("Transport is closed".to_string()));
        }

        // Check if this is a notification (no ID, starts with "notifications/")
        // Notifications are fire-and-forget - no response expected
        let is_notification = request.id.is_none() && request.method.starts_with("notifications/");

        if is_notification {
            // For notifications: don't add ID, don't wait for response
            tracing::debug!("STDIO sending notification: {}", request.method);
            self.stdin.write(&request, super::REQUEST_TIMEOUT).await?;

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

        // Always generate a unique request ID to avoid collisions
        // This prevents race conditions when concurrent requests might have the same ID
        let request_id = {
            let id = self.next_request_id();
            request.id = Some(Value::Number(id.into()));
            id.to_string()
        };
        let _wire_id = original_request_id
            .as_ref()
            .zip(request.id.clone())
            .map(|(original, wire)| self.wire_ids.register(original, wire));

        // Create channel for response
        let (tx, rx) = oneshot::channel();

        // Register pending request
        self.pending.write().insert(request_id.clone(), tx);
        let _pending_guard = super::PendingRequestGuard::new(&self.pending, request_id.clone());
        let progress = self.progress.register(&request);
        // Closing fails the requests it finds registered. One registered just
        // after that would wait for its whole timeout.
        if *self.closed.read() {
            return Err(AppError::Mcp("Transport is closed".to_string()));
        }

        // A tool call may have to wait for another one before the server
        // reads it, so writing gets the same time as answering
        let timeout = super::request_timeout(&request.method);
        if let Err(e) = self.stdin.write(&request, timeout).await {
            if matches!(e, AppError::McpRequestTimeout(_)) {
                self.cancel_timed_out(&request);
            }
            return Err(e);
        }

        // Wait for response: progress restarts the timeout
        let wait_start = std::time::Instant::now();
        let mut response = super::await_with_progress(
            rx,
            timeout,
            progress.as_ref().map(|guard| guard.notify.as_ref()),
        )
        .await
        .ok_or_else(|| {
            tracing::warn!(
                "STDIO request timeout ({:?} without progress): method={}, id={}",
                timeout,
                request.method,
                request_id
            );
            self.cancel_timed_out(&request);
            AppError::McpRequestTimeout(format!("Request timeout for ID: {}", request_id))
        })?
        .map_err(|_| {
            tracing::warn!(
                "STDIO response channel closed: method={}, id={}, elapsed={:?}",
                request.method,
                request_id,
                wait_start.elapsed()
            );
            AppError::Mcp(format!("Response channel closed for ID: {}", request_id))
        })?;
        tracing::debug!(
            "STDIO response: method={}, id={}, elapsed={:?}",
            request.method,
            request_id,
            wait_start.elapsed()
        );

        // Restore original request ID in response
        response.id = original_request_id.unwrap_or(Value::Null);
        Ok(response)
    }

    async fn open_rpc_stream(
        &self,
        mut request: JsonRpcRequest,
        buffer: usize,
    ) -> AppResult<RpcStream> {
        let _ = super::param_headers::take(&mut request);
        if *self.closed.read() {
            return Err(AppError::Mcp("Transport is closed".to_string()));
        }
        let original_id = request.id.clone().unwrap_or(Value::Null);
        let wire_id = self.next_request_id();
        request.id = Some(Value::Number(wire_id.into()));
        let key = wire_id.to_string();

        let (mut stream, sink) = RpcStream::channel(original_id, buffer, None);
        self.streams.write().insert(key.clone(), sink);

        let streams = self.streams.clone();
        let stdin = self.stdin.clone();
        let closed = self.closed.clone();
        let cancel_key = key.clone();
        stream.set_cancel(Box::new(move || {
            // Already finished or never sent: nothing to cancel upstream
            if streams.write().remove(&cancel_key).is_none() || *closed.read() {
                return;
            }
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                return;
            };
            runtime.spawn(async move {
                let cancelled = JsonRpcRequest::new(
                    None,
                    "notifications/cancelled".to_string(),
                    Some(serde_json::json!({
                        "requestId": wire_id,
                        "reason": "Stream closed by LocalRouter",
                    })),
                );
                if let Err(e) = stdin.write(&cancelled, super::REQUEST_TIMEOUT).await {
                    tracing::debug!("Could not cancel MCP stream {}: {}", wire_id, e);
                }
            });
        }));

        tracing::debug!(
            "STDIO opening stream: method={}, id={}",
            request.method,
            wire_id
        );
        if let Err(e) = self.stdin.write(&request, super::REQUEST_TIMEOUT).await {
            self.streams.write().remove(&key);
            if matches!(e, AppError::McpRequestTimeout(_)) {
                self.cancel_timed_out(&request);
            }
            return Err(e);
        }
        // Closing ends the streams it finds registered
        if *self.closed.read() {
            self.streams.write().remove(&key);
        }
        Ok(stream)
    }

    fn supports_rpc_streams(&self) -> bool {
        true
    }

    async fn is_healthy(&self) -> bool {
        self.is_alive()
    }

    async fn close(&self) -> AppResult<()> {
        self.kill().await
    }

    fn set_notification_callback(&self, callback: super::NotificationCallback) {
        *self.notification_callback.write() = Some(callback);
    }

    fn set_request_callback(&self, callback: super::RequestCallback) {
        *self.request_callback.write() = Some(callback);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    #[ignore] // Requires npx to be installed
    async fn test_stdio_spawn() {
        // Test with a simple echo server (if available)
        // This test is ignored by default as it requires external dependencies
        let result = StdioTransport::spawn(
            "npx".to_string(),
            vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-everything".to_string(),
            ],
            HashMap::new(),
        )
        .await;

        if let Ok(transport) = result {
            assert!(transport.is_alive());
            transport.kill().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert!(!transport.is_alive());
        }
    }

    /// A missing working directory must fail with a message naming the
    /// directory, not the opaque OS error the raw spawn would produce.
    #[tokio::test]
    async fn test_spawn_in_missing_cwd_reports_directory() {
        let missing = std::path::PathBuf::from("/definitely/not/a/real/directory-12345");
        let result = StdioTransport::spawn_in(
            "echo".to_string(),
            vec!["hi".to_string()],
            HashMap::new(),
            Some(missing.clone()),
        )
        .await;

        // StdioTransport isn't Debug, so match rather than unwrap_err().
        let msg = match result {
            Ok(_) => panic!("spawn should fail for a missing working directory"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("Working directory"),
            "unexpected error: {}",
            msg
        );
        assert!(
            msg.contains(&missing.display().to_string()),
            "error should name the directory: {}",
            msg
        );
    }

    /// The child really is started in the requested directory: it writes its
    /// own `pwd` to a relative path, which can only land in `cwd`.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_spawn_in_uses_requested_cwd() {
        // Resolve symlinks (/tmp -> /private/tmp on macOS) so the path the
        // child reports matches the one we asked for.
        let dir = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("lr-mcp-cwd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let transport = StdioTransport::spawn_in(
            "sh".to_string(),
            // Keep the process alive after writing so the transport stays up.
            vec!["-c".to_string(), "pwd > where.txt; sleep 30".to_string()],
            HashMap::new(),
            Some(dir.clone()),
        )
        .await
        .expect("spawn should succeed");

        // Give the child a moment to write before reading.
        let marker = dir.join("where.txt");
        let mut recorded = None;
        for _ in 0..50 {
            if let Ok(contents) = std::fs::read_to_string(&marker) {
                if !contents.trim().is_empty() {
                    recorded = Some(contents.trim().to_string());
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        transport.kill().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            recorded.as_deref(),
            Some(dir.to_str().unwrap()),
            "child should have run in the requested directory"
        );
    }

    /// Spawn `sh -c script` as a fake MCP server.
    #[cfg(unix)]
    async fn fake_server(script: &str) -> StdioTransport {
        StdioTransport::spawn(
            "sh".to_string(),
            vec!["-c".to_string(), script.to_string()],
            HashMap::new(),
        )
        .await
        .expect("spawn fake server")
    }

    #[cfg(unix)]
    async fn next_message(stream: &mut RpcStream) -> rpc_stream::RpcStreamMessage {
        use futures_util::StreamExt;
        tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
            .await
            .expect("stream message in time")
            .expect("stream not ended")
            .expect("stream message ok")
    }

    /// One request yields every correlated notification and then its result;
    /// uncorrelated notifications keep going to the generic callback, and an
    /// ordinary request on the same transport is answered in between.
    #[cfg(unix)]
    #[tokio::test]
    async fn rpc_stream_delivers_many_results_alongside_requests() {
        use rpc_stream::RpcStreamMessage;
        let transport = fake_server(
            r#"read stream_request
read plain_request
echo '{"jsonrpc":"2.0","method":"notifications/events/active","params":{"_meta":{"io.modelcontextprotocol/subscriptionId":1}}}'
echo '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info"}}'
echo '{"jsonrpc":"2.0","id":2,"result":{"plain":true}}'
echo '{"jsonrpc":"2.0","method":"notifications/events/event","params":{"name":"e","_meta":{"io.modelcontextprotocol/subscriptionId":1}}}'
echo '{"jsonrpc":"2.0","method":"notifications/events/event","params":{"name":"other","_meta":{"io.modelcontextprotocol/subscriptionId":99}}}'
echo '{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete"}}'
sleep 30"#,
        )
        .await;
        let generic = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = generic.clone();
        Transport::set_notification_callback(
            &transport,
            Arc::new(move |n: JsonRpcNotification| seen.lock().push(n.method)),
        );

        let mut stream = transport
            .open_rpc_stream(
                JsonRpcRequest::with_id(7, "events/stream".into(), Some(json!({}))),
                8,
            )
            .await
            .unwrap();
        assert_eq!(stream.request_id(), &json!(7));
        let plain = transport
            .send_request(JsonRpcRequest::with_id(8, "tools/list".into(), None))
            .await
            .unwrap();
        assert_eq!(plain.id, json!(8));
        assert_eq!(plain.result, Some(json!({"plain": true})));

        match next_message(&mut stream).await {
            RpcStreamMessage::Notification(n) => {
                assert_eq!(n.method, "notifications/events/active");
                assert_eq!(rpc_stream::subscription_id(&n), Some(&json!(7)));
            }
            other => panic!("unexpected {other:?}"),
        }
        match next_message(&mut stream).await {
            RpcStreamMessage::Notification(n) => {
                assert_eq!(n.params.unwrap()["name"], "e")
            }
            other => panic!("unexpected {other:?}"),
        }
        match next_message(&mut stream).await {
            RpcStreamMessage::Result(r) => {
                assert_eq!(r.id, json!(7));
                assert_eq!(r.result, Some(json!({"resultType": "complete"})));
            }
            other => panic!("unexpected {other:?}"),
        }
        {
            use futures_util::StreamExt;
            assert!(stream.next().await.is_none());
        }
        let generic = generic.lock().clone();
        assert!(generic.contains(&"notifications/message".to_string()));
        assert!(generic.contains(&"notifications/events/event".to_string()));
        assert_eq!(generic.len(), 2, "{generic:?}");
        transport.kill().await.unwrap();
    }

    /// Dropping a stream before its result sends `notifications/cancelled`
    /// for the wire id of the request.
    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_rpc_stream_cancels_upstream() {
        let transport = fake_server(
            r#"read stream_request
echo '{"jsonrpc":"2.0","method":"notifications/events/active","params":{"_meta":{"io.modelcontextprotocol/subscriptionId":1}}}'
read cancellation
printf '{"jsonrpc":"2.0","method":"notifications/echo","params":{"line":%s}}
' "$cancellation"
sleep 30"#,
        )
        .await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        Transport::set_notification_callback(
            &transport,
            Arc::new(move |n: JsonRpcNotification| {
                let _ = tx.send(n);
            }),
        );
        let mut stream = transport
            .open_rpc_stream(JsonRpcRequest::with_id(1, "events/stream".into(), None), 4)
            .await
            .unwrap();
        next_message(&mut stream).await;
        drop(stream);

        let echoed = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(echoed.method, "notifications/echo");
        let line = &echoed.params.unwrap()["line"];
        assert_eq!(line["method"], "notifications/cancelled");
        assert_eq!(line["params"]["requestId"], json!(1));
        transport.kill().await.unwrap();
    }

    /// A process that exits mid-stream ends the stream with an error, not a
    /// result, so the consumer knows to reconnect.
    #[cfg(unix)]
    #[tokio::test]
    async fn rpc_stream_errors_when_process_exits() {
        use futures_util::StreamExt;
        let transport = fake_server(
            r#"read stream_request
echo '{"jsonrpc":"2.0","method":"notifications/events/active","params":{"_meta":{"io.modelcontextprotocol/subscriptionId":1}}}'"#,
        )
        .await;
        let mut stream = transport
            .open_rpc_stream(JsonRpcRequest::with_id(1, "events/stream".into(), None), 4)
            .await
            .unwrap();
        next_message(&mut stream).await;
        let end = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert!(end.is_err());
    }

    /// The reserved `_meta` key (computed `Mcp-Param-*` headers) never
    /// reaches a stdio server, on `send_request` or `open_rpc_stream`; other
    /// `_meta` entries do.
    #[cfg(unix)]
    #[tokio::test]
    async fn reserved_meta_key_never_reaches_a_stdio_server() {
        use rpc_stream::RpcStreamMessage;
        // Echo each request line back inside the result of its wire id
        let transport = fake_server(
            r#"read a
printf '{"jsonrpc":"2.0","id":1,"result":{"line":%s}}
' "$a"
read b
printf '{"jsonrpc":"2.0","id":2,"result":{"line":%s}}
' "$b"
sleep 30"#,
        )
        .await;
        let request = |id: u64| {
            let mut params = json!({"name": "t", "_meta": {"progressToken": "p"}});
            super::super::param_headers::attach(
                &mut params,
                &[("Mcp-Param-Region".to_string(), "eu".to_string())],
            );
            JsonRpcRequest::with_id(id, "tools/call".into(), Some(params))
        };
        let check = |line: &Value| {
            assert!(
                !line
                    .to_string()
                    .contains(super::super::param_headers::PARAM_HEADERS_META),
                "{line}"
            );
            assert_eq!(line["params"]["_meta"]["progressToken"], "p", "{line}");
        };
        let response = transport.send_request(request(10)).await.unwrap();
        check(&response.result.unwrap()["line"]);
        let mut stream = transport.open_rpc_stream(request(11), 4).await.unwrap();
        match next_message(&mut stream).await {
            RpcStreamMessage::Result(result) => check(&result.result.unwrap()["line"]),
            other => panic!("unexpected {other:?}"),
        }
        transport.kill().await.unwrap();
    }

    /// A caller's `notifications/cancelled` for a request in flight reaches
    /// the server with the request's wire id, not the caller's id.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_names_the_wire_id() {
        let transport = Arc::new(
            fake_server(
                r#"read a
read b
printf '{"jsonrpc":"2.0","method":"notifications/echo","params":{"line":%s}}
' "$b"
echo '{"jsonrpc":"2.0","id":1,"result":{}}'
sleep 30"#,
            )
            .await,
        );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        Transport::set_notification_callback(
            transport.as_ref(),
            Arc::new(move |n: JsonRpcNotification| {
                let _ = tx.send(n);
            }),
        );
        let calling = transport.clone();
        let call = tokio::spawn(async move {
            calling
                .send_request(JsonRpcRequest::with_id(70, "tools/call".into(), None))
                .await
        });
        while transport.pending.read().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        transport
            .send_request(JsonRpcRequest::new(
                None,
                "notifications/cancelled".into(),
                Some(json!({"requestId": 70, "reason": "user"})),
            ))
            .await
            .unwrap();
        let echoed = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            echoed.params.unwrap()["line"]["params"]["requestId"],
            json!(1)
        );
        assert_eq!(call.await.unwrap().unwrap().id, json!(70));
        transport.kill().await.unwrap();
    }

    /// Killing the transport fails a request still waiting for its answer
    /// at once rather than at its timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_fails_waiting_requests_at_once() {
        let transport = Arc::new(fake_server("read a\nsleep 30").await);
        let waiting = transport.clone();
        let request = tokio::spawn(async move {
            waiting
                .send_request(JsonRpcRequest::with_id(1, "tools/call".into(), None))
                .await
        });
        while transport.pending.read().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        transport.kill().await.unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), request)
            .await
            .expect("the waiter is woken by kill")
            .unwrap();
        assert!(result.is_err());
    }

    /// Whether a process with this id exists.
    #[cfg(unix)]
    fn exists(pid: i32) -> bool {
        // SAFETY: signal 0 only checks for the process.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// A folder of its own for a test, removed afterwards.
    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lr-mcp-stdio-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Spawn a wrapper that starts `server` as its child, as `npx` does, and
    /// wait for the child's pid.
    #[cfg(unix)]
    async fn wrapped_server(dir: &TestDir, server: &str) -> (StdioTransport, i32) {
        let transport = StdioTransport::spawn_in(
            "sh".to_string(),
            vec![
                "-c".to_string(),
                format!("sh -c '{server}' & echo $! > pid.tmp; mv pid.tmp pid; wait"),
            ],
            HashMap::new(),
            Some(dir.0.clone()),
        )
        .await
        .unwrap();
        for _ in 0..500 {
            if let Ok(pid) = std::fs::read_to_string(dir.0.join("pid")) {
                return (transport, pid.trim().parse().unwrap());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the server never started");
    }

    #[cfg(unix)]
    async fn assert_gone(pid: i32) {
        for _ in 0..200 {
            if !exists(pid) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Not left behind by the failed test either
        unsafe { libc::kill(pid, libc::SIGKILL) };
        panic!("the server behind the wrapper still runs");
    }

    /// The server a wrapper started ends with it, also when it ignores both
    /// the end of its input and SIGTERM.
    #[cfg(unix)]
    #[tokio::test]
    async fn closing_ends_the_server_behind_a_wrapper() {
        for server in ["sleep 300", "trap \"\" TERM; while :; do sleep 1; done"] {
            let dir = TestDir::new();
            let (transport, pid) = wrapped_server(&dir, server).await;
            assert!(exists(pid));
            transport.kill().await.unwrap();
            assert_gone(pid).await;
            assert!(!transport.is_alive());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_ends_the_server_behind_a_wrapper() {
        let dir = TestDir::new();
        let (transport, pid) = wrapped_server(&dir, "sleep 300").await;
        drop(transport);
        assert_gone(pid).await;
    }

    /// A wrapper that exits first does not leave its server behind.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_server_outliving_its_wrapper_is_ended() {
        let dir = TestDir::new();
        let (transport, pid) = wrapped_server(&dir, "sleep 300").await;
        let wrapper = transport.child.write().as_mut().unwrap().child_mut().id();
        unsafe { libc::kill(wrapper.unwrap() as i32, libc::SIGKILL) };
        while transport.is_alive() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_gone(pid).await;
    }

    /// A server that exits when its stdin closes can clean up before.
    #[cfg(unix)]
    #[tokio::test]
    async fn closing_lets_the_server_clean_up() {
        let dir = TestDir::new();
        let transport = StdioTransport::spawn_in(
            "sh".to_string(),
            vec![
                "-c".to_string(),
                "read line; sleep 0.2; echo done > cleaned".to_string(),
            ],
            HashMap::new(),
            Some(dir.0.clone()),
        )
        .await
        .unwrap();
        transport.kill().await.unwrap();
        assert!(dir.0.join("cleaned").exists());
    }

    /// Cancelling a request while its message is half written does not run
    /// the next message into it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_write_leaves_no_partial_line() {
        // Reads nothing at first, then reports the length of each line
        let transport = fake_server(
            r#"sleep 1
read -r a
read -r b
printf '{"jsonrpc":"2.0","id":2,"result":{"first":%s,"second":%s}}
' "${#a}" "$b"
sleep 30"#,
        )
        .await;
        let big = JsonRpcRequest::with_id(
            1,
            "tools/call".into(),
            Some(json!({"data": "x".repeat(1024 * 1024)})),
        );
        let cancelled = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            transport.send_request(big),
        )
        .await;
        assert!(
            cancelled.is_err(),
            "cancelled while the server reads nothing"
        );
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            transport.send_request(JsonRpcRequest::with_id(5, "tools/list".into(), None)),
        )
        .await
        .expect("the second request is not swallowed by the first")
        .unwrap();
        let result = response.result.unwrap();
        assert!(result["first"].as_u64().unwrap() > 1024 * 1024);
        assert_eq!(result["second"]["method"], "tools/list");
        transport.kill().await.unwrap();
    }

    /// A tool call waits as long for a busy server to read it as it waits
    /// for the answer; it would run later although it was reported failed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_tool_call_waits_its_whole_budget_to_be_read() {
        let transport = fake_server("sleep 300").await;
        // Time jumps to the next deadline whenever nothing else is to be done
        tokio::time::pause();
        for method in ["tools/call", "resources/read"] {
            let params = json!({"data": "x".repeat(1024 * 1024)});
            let started = tokio::time::Instant::now();
            let error = transport
                .send_request(JsonRpcRequest::with_id(1, method.into(), Some(params)))
                .await
                .unwrap_err();
            assert!(matches!(error, AppError::McpRequestTimeout(_)), "{error}");
            let waited = started.elapsed();
            assert!(waited >= super::super::request_timeout(method), "{method}");
            assert!(waited < super::super::request_timeout(method) * 2);
        }
    }

    /// A server that closed its output can answer nothing: a message it does
    /// not read is given up then, not at its timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_end_of_the_output_ends_an_unfinished_write() {
        let transport = fake_server("sleep 0.5; exec 1>&-; sleep 300 >/dev/null").await;
        let params = json!({"data": "x".repeat(1024 * 1024)});
        let request = JsonRpcRequest::with_id(1, "tools/call".into(), Some(params));
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            transport.send_request(request),
        )
        .await
        .expect("the write is given up");
        assert!(result.is_err());
        transport.kill().await.unwrap();
    }

    /// Another tool call may keep the server from reading a message for
    /// long. The writer waits only as long as it was told to, and the message
    /// arrives nevertheless.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_message_is_delivered_after_its_writer_stopped_waiting() {
        let transport = fake_server(
            r#"sleep 1
read -r a
printf '{"jsonrpc":"2.0","method":"notifications/echo","params":{"length":%s}}
' "${#a}"
sleep 30"#,
        )
        .await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        Transport::set_notification_callback(
            &transport,
            Arc::new(move |n: JsonRpcNotification| {
                let _ = tx.send(n);
            }),
        );
        let big = json!({"data": "x".repeat(1024 * 1024)});
        let written = transport
            .stdin
            .write(&big, std::time::Duration::from_millis(200))
            .await;
        assert!(matches!(written, Err(AppError::McpRequestTimeout(_))));
        let echoed = tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(echoed.params.unwrap()["length"].as_u64().unwrap() > 1024 * 1024);
        transport.kill().await.unwrap();
    }

    /// Closing does not wait for a server that never reads its input.
    #[cfg(unix)]
    #[tokio::test]
    async fn closing_gives_up_an_unfinished_write() {
        let transport = Arc::new(fake_server("sleep 300").await);
        let writing = transport.clone();
        let call = tokio::spawn(async move {
            let params = json!({"data": "x".repeat(1024 * 1024)});
            writing
                .send_request(JsonRpcRequest::with_id(
                    1,
                    "tools/call".into(),
                    Some(params),
                ))
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), transport.kill())
            .await
            .expect("not held up by the write")
            .unwrap();
        assert!(call.await.unwrap().is_err());
    }

    /// `npx` exists on Windows only as `npx.cmd`, beside a shell script
    /// without an extension that Windows cannot run.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_runs_a_cmd_file_named_without_its_extension() {
        let dir = TestDir::new();
        std::fs::write(dir.0.join("npx"), "#!/bin/sh\n").unwrap();
        std::fs::write(
            dir.0.join("npx.cmd"),
            "@echo off\r\nset /p request=\r\necho {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"arg\":\"%1\"}}\r\n",
        )
        .unwrap();
        let env = HashMap::from([("Path".to_string(), dir.0.to_str().unwrap().to_string())]);
        let resolved = resolve_program("npx", &env, None);
        assert!(resolved.to_lowercase().ends_with("npx.cmd"), "{resolved}");
        let transport = StdioTransport::spawn("npx".into(), vec!["-y".into()], env)
            .await
            .unwrap();
        let response = transport
            .send_request(JsonRpcRequest::with_id(1, "tools/list".into(), None))
            .await
            .unwrap();
        assert_eq!(response.result, Some(json!({"arg": "-y"})));
        transport.kill().await.unwrap();
    }

    #[tokio::test]
    async fn test_request_id_generation() {
        let transport = StdioTransport {
            child: RwLock::new(None),
            stdin: StdinWriter::new(None),
            pending: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(RwLock::new(1)),
            wire_ids: Arc::default(),
            progress: Arc::default(),
            closed: Arc::new(RwLock::new(false)),
            notification_callback: Arc::new(RwLock::new(None)),
            request_callback: Arc::new(RwLock::new(None)),
            reader_task: RwLock::new(None),
            streams: Arc::new(RwLock::new(HashMap::new())),
        };

        assert_eq!(transport.next_request_id(), 1);
        assert_eq!(transport.next_request_id(), 2);
        assert_eq!(transport.next_request_id(), 3);
    }

    #[test]
    fn test_normalize_response_id() {
        use serde_json::json;

        // Test null ID
        assert_eq!(normalize_response_id(&Value::Null), "__null_id__");

        // Test numeric ID
        assert_eq!(normalize_response_id(&json!(42)), "42");

        // Test string ID
        assert_eq!(normalize_response_id(&json!("abc")), "\"abc\"");
    }

    #[test]
    fn test_json_rpc_serialization() {
        let request =
            JsonRpcRequest::with_id(1, "test_method".to_string(), Some(json!({"key": "value"})));
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"jsonrpc\":\"2.0\""));
        assert!(json.contains("\"method\":\"test_method\""));
    }
}
