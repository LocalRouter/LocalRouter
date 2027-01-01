//! Server state management
//!
//! Shared state for the web server including router, API key manager,
//! rate limiter, and generation tracking.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use lr_clients::{ClientManager, TokenStore};
use lr_config::ConfigManager;
use lr_mcp::protocol::{JsonRpcNotification, JsonRpcRequest, JsonRpcResponse};
use lr_mcp::{McpGateway, McpServerManager};
use lr_mcp_via_llm::McpViaLlmManager;
use lr_monitoring::logger::AccessLogger;
use lr_monitoring::mcp_logger::McpAccessLogger;
use lr_monitoring::metrics::MetricsCollector;
use lr_providers::health_cache::HealthCacheManager;
use lr_providers::registry::ProviderRegistry;
use lr_router::{RateLimiterManager, Router};
use lr_types::TokenRecorder;

use super::types::{CostDetails, GenerationDetailsResponse, ProviderHealthSnapshot, TokenUsage};

/// Message types that can be sent through the SSE stream
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SseMessage {
    /// JSON-RPC response to a request
    Response(JsonRpcResponse),
    /// JSON-RPC notification from server
    Notification(JsonRpcNotification),
    /// JSON-RPC request from server (sampling, elicitation, etc.)
    Request(JsonRpcRequest),
    /// Endpoint information (sent on SSE connection)
    Endpoint { endpoint: String },
}

/// A stateless (2026-07-28) client's in-flight gateway request that returned
/// `resultType: "input_required"` and awaits the client's retry carrying
/// `inputResponses` (MRTR, SEP-2322).
pub struct ParkedMrtrCall {
    /// The still-running gateway request task.
    pub task: tokio::task::JoinHandle<lr_types::AppResult<JsonRpcResponse>>,
    /// The downstream client that owns this parked call.
    pub client_id: String,
    /// Ids of the input requests the client was given for this call.
    pub offered: Vec<String>,
    /// When the call was parked.
    pub parked_at: std::time::Instant,
}

/// Parked MRTR calls keyed by the opaque `requestState` handed to the client.
#[derive(Default)]
pub struct MrtrManager {
    pending: DashMap<String, ParkedMrtrCall>,
}

impl MrtrManager {
    /// Calls parked longer than this are dropped; the underlying task keeps
    /// running to completion on its own (elicitation timeouts unblock it),
    /// only the handle is discarded.
    const MAX_PARK: std::time::Duration = std::time::Duration::from_secs(600);

    pub fn new() -> Self {
        Self::default()
    }

    /// Park an in-flight call under the given request state id.
    pub fn park(&self, state_id: String, call: ParkedMrtrCall) {
        self.sweep();
        self.pending.insert(state_id, call);
    }

    /// Take a parked call for resumption. The call is only released to the
    /// client that parked it.
    pub fn resume(&self, state_id: &str, client_id: &str) -> Option<ParkedMrtrCall> {
        self.sweep();
        self.pending
            .remove_if(state_id, |_, call| call.client_id == client_id)
            .map(|(_, call)| call)
    }

    fn sweep(&self) {
        self.pending
            .retain(|_, call| call.parked_at.elapsed() < Self::MAX_PARK);
    }
}

/// Identifies one registration of an SSE connection (see
/// [`SseConnectionManager::register_tracked`]). Holds no sender, so a stream
/// that keeps it still ends when its registration is replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SseConnectionHandle(u64);

/// Manages active SSE connections for MCP clients
///
/// Each client can have one active SSE connection. When a client sends
/// a POST request, the response is routed through their SSE connection.
pub struct SseConnectionManager {
    /// Map of connection key -> (connection id, response sender). The map
    /// holds the only sender of a stream's channel, so replacing or removing
    /// the entry ends that stream. Unbounded so POST handlers never block.
    connections: DashMap<String, (u64, tokio::sync::mpsc::UnboundedSender<SseMessage>)>,
    /// Source of connection ids (see [`SseConnectionHandle`]).
    next_connection_id: std::sync::atomic::AtomicU64,
    /// Map of (connection key, request_id) -> response sender for server-initiated requests
    /// Used to match responses from clients to pending server requests.
    /// Entries go when answered, when their waiter gave up (pruned on the
    /// next request) and when the connection they were sent on goes.
    pending_server_requests:
        DashMap<String, (String, tokio::sync::oneshot::Sender<JsonRpcResponse>)>,
    /// Abort handles for spawned gateway tasks per client.
    /// Used to cancel old tasks when a new request arrives for the same client,
    /// preventing lock contention on the gateway session.
    gateway_task_handles: DashMap<String, tokio::task::AbortHandle>,
    /// Sink for connection events (optional)
    events: lr_events::EventSlot,
}

impl SseConnectionManager {
    pub fn new() -> Self {
        Self {
            connections: DashMap::new(),
            next_connection_id: std::sync::atomic::AtomicU64::new(1),
            pending_server_requests: DashMap::new(),
            gateway_task_handles: DashMap::new(),
            events: lr_events::EventSlot::new(),
        }
    }

    /// Register a spawned gateway task for a client, aborting any previous task.
    /// Returns the JoinHandle for the new task.
    pub fn register_gateway_task(&self, client_id: &str, handle: tokio::task::AbortHandle) {
        if let Some((_, old_handle)) = self.gateway_task_handles.remove(client_id) {
            tracing::info!("Aborting previous gateway task for client {}", client_id);
            old_handle.abort();
        }
        self.gateway_task_handles
            .insert(client_id.to_string(), handle);
    }

    /// Attach the sink for connection events
    pub fn set_event_sink(&self, sink: lr_events::SharedEventSink) {
        self.events.set(sink);
    }

    /// Emit an event if a sink is attached
    fn emit_event(&self, event: &str, payload: impl serde::Serialize) {
        self.events.emit(event, &payload);
    }

    /// Get list of all active connection client IDs
    pub fn get_active_connections(&self) -> Vec<String> {
        self.connections.iter().map(|e| e.key().clone()).collect()
    }

    /// Register an SSE connection for a client
    /// Returns a receiver that the SSE handler should listen on
    pub fn register(&self, client_id: &str) -> tokio::sync::mpsc::UnboundedReceiver<SseMessage> {
        self.register_tracked(client_id).0
    }

    /// Register a connection and keep a handle that identifies it, so a
    /// stream that was replaced by a reconnect can leave its successor alone
    /// (see [`Self::unregister_if_current`]).
    ///
    /// A connection already registered under `key` is replaced: its sender is
    /// dropped, which ends that stream, and requests still waiting for an
    /// answer on it stay pending (the client may answer them by POST).
    pub fn register_tracked(
        &self,
        key: &str,
    ) -> (
        tokio::sync::mpsc::UnboundedReceiver<SseMessage>,
        SseConnectionHandle,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let id = self
            .next_connection_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.connections.insert(key.to_string(), (id, tx)).is_some() {
            tracing::info!("Replaced existing SSE connection {}", key);
        }
        tracing::info!(
            "Registered SSE connection {} (active_connections={})",
            key,
            self.connections.len()
        );
        self.emit_event("sse-connection-opened", key.to_string());
        (rx, SseConnectionHandle(id))
    }

    /// Unregister `key` only while it is still the connection `handle`
    /// identifies.
    pub fn unregister_if_current(&self, key: &str, handle: &SseConnectionHandle) {
        if self
            .connections
            .remove_if(key, |_, (id, _)| *id == handle.0)
            .is_some()
        {
            self.forget_connection(key);
            tracing::debug!("Unregistered SSE connection {}", key);
            self.emit_event("sse-connection-closed", key.to_string());
        }
    }

    /// Unregister an SSE connection
    pub fn unregister(&self, client_id: &str) {
        if self.connections.remove(client_id).is_some() {
            self.forget_connection(client_id);
            tracing::debug!("Unregistered SSE connection for client {}", client_id);
            // Emit connection closed event
            self.emit_event("sse-connection-closed", client_id.to_string());
        }
    }

    /// Drop what belonged to a connection that is gone: its gateway task
    /// handle, and pending server-initiated requests nobody waits for any
    /// more. Requests still awaited stay: a Streamable HTTP client answers by
    /// POST, which does not need the stream it was asked on.
    fn forget_connection(&self, key: &str) {
        self.prune_abandoned_requests();
        self.gateway_task_handles.remove(key);
    }

    /// Remove pending server-initiated requests whose waiter gave up
    /// (timed out or cancelled).
    fn prune_abandoned_requests(&self) {
        self.pending_server_requests
            .retain(|_, (_, waiter)| !waiter.is_closed());
    }

    /// Pending server-initiated requests (tests).
    pub fn pending_server_request_count(&self) -> usize {
        self.pending_server_requests.len()
    }

    /// Send a response to a client's SSE stream
    /// Returns true if the message was sent, false if no connection exists
    pub fn send_response(&self, client_id: &str, response: JsonRpcResponse) -> bool {
        let response_id = response.id.clone();

        if let Some(entry) = self.connections.get(client_id) {
            match entry.1.send(SseMessage::Response(response)) {
                Ok(_) => {
                    tracing::debug!(
                        "SSE response sent: client={}, response_id={:?}",
                        client_id,
                        response_id
                    );
                    true
                }
                Err(e) => {
                    tracing::warn!(
                        "SSE channel closed for client {}: {} (response_id={:?})",
                        client_id,
                        e,
                        response_id
                    );
                    false
                }
            }
        } else {
            // Normal for non-SSE (HTTP POST) clients
            false
        }
    }

    /// Send a server-initiated request to a client's SSE stream
    /// Returns a receiver that will receive the response when the client responds
    pub fn send_request(
        &self,
        client_id: &str,
        request: JsonRpcRequest,
    ) -> Option<tokio::sync::oneshot::Receiver<JsonRpcResponse>> {
        let request_id = request.id.clone().unwrap_or(serde_json::Value::Null);
        let key = format!("{}:{}", client_id, request_id);

        if let Some(entry) = self.connections.get(client_id) {
            self.prune_abandoned_requests();
            let (response_tx, response_rx) = tokio::sync::oneshot::channel();
            self.pending_server_requests
                .insert(key.clone(), (client_id.to_string(), response_tx));

            match entry.1.send(SseMessage::Request(request)) {
                Ok(_) => {
                    tracing::info!(
                        "Sent server-initiated request to client {} (request_id={:?})",
                        client_id,
                        request_id
                    );
                    Some(response_rx)
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to send request to client {} - channel closed: {}",
                        client_id,
                        e
                    );
                    // Clean up the pending request
                    self.pending_server_requests.remove(&key);
                    None
                }
            }
        } else {
            tracing::warn!(
                "No SSE connection for client {} - cannot send request",
                client_id
            );
            None
        }
    }

    /// Resolve a pending server-initiated request with a response from the client
    /// Returns true if the response was matched with a pending request
    pub fn resolve_server_request(&self, client_id: &str, response: JsonRpcResponse) -> bool {
        let key = format!("{}:{}", client_id, response.id);

        if let Some((_, (_, tx))) = self.pending_server_requests.remove(&key) {
            match tx.send(response) {
                Ok(_) => {
                    tracing::info!(
                        "Resolved server-initiated request for client {} (request_id={})",
                        client_id,
                        key
                    );
                    true
                }
                Err(_) => {
                    tracing::warn!(
                        "Failed to resolve server request - receiver dropped (key={})",
                        key
                    );
                    false
                }
            }
        } else {
            tracing::debug!(
                "No pending server request for key {} - this might be a client-initiated response",
                key
            );
            false
        }
    }

    /// Check if a client has an active SSE connection
    pub fn has_connection(&self, client_id: &str) -> bool {
        self.connections.contains_key(client_id)
    }
}

impl Default for SseConnectionManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Tracks time-based guardrail bypasses per client
///
/// When a user clicks "Allow for 1 Hour" on a guardrail popup,
/// the bypass is stored here and checked before scanning.
#[derive(Clone, Default)]
pub struct GuardrailApprovalTracker {
    /// Map of client_id -> expiry_instant
    bypasses: Arc<DashMap<String, Instant>>,
}

impl GuardrailApprovalTracker {
    pub fn new() -> Self {
        Self {
            bypasses: Arc::new(DashMap::new()),
        }
    }

    /// Check if a client has a valid time-based guardrail bypass
    pub fn has_valid_bypass(&self, client_id: &str) -> bool {
        if let Some(entry) = self.bypasses.get(client_id) {
            if *entry > Instant::now() {
                return true;
            }
            // Expired, remove it
            drop(entry);
            self.bypasses.remove(client_id);
        }
        false
    }

    /// Add a time-based bypass for a client
    pub fn add_bypass(&self, client_id: &str, duration: Duration) {
        let expiry = Instant::now() + duration;
        self.bypasses.insert(client_id.to_string(), expiry);
        tracing::info!(
            "Added guardrail bypass: client={}, duration={}s",
            client_id,
            duration.as_secs(),
        );
    }

    /// Add a 1-minute bypass
    pub fn add_1_minute_bypass(&self, client_id: &str) {
        self.add_bypass(client_id, Duration::from_secs(60));
    }

    /// Add a 1-hour bypass
    pub fn add_1_hour_bypass(&self, client_id: &str) {
        self.add_bypass(client_id, Duration::from_secs(3600));
    }

    /// Clean up expired bypasses
    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let expired: Vec<_> = self
            .bypasses
            .iter()
            .filter(|entry| *entry.value() <= now)
            .map(|entry| entry.key().clone())
            .collect();

        let count = expired.len();
        for key in expired {
            self.bypasses.remove(&key);
        }
        count
    }
}

/// Tracks time-based guardrail denial bypasses per client
///
/// When a user clicks "Deny All for 1 Hour" on a guardrail popup,
/// the denial is stored here and checked before scanning.
/// While active, flagged content is auto-denied without a popup.
#[derive(Clone, Default)]
pub struct GuardrailDenialTracker {
    /// Map of client_id -> expiry_instant
    denials: Arc<DashMap<String, Instant>>,
}

impl GuardrailDenialTracker {
    pub fn new() -> Self {
        Self {
            denials: Arc::new(DashMap::new()),
        }
    }

    /// Check if a client has a valid time-based guardrail denial
    pub fn has_valid_denial(&self, client_id: &str) -> bool {
        if let Some(entry) = self.denials.get(client_id) {
            if *entry > Instant::now() {
                return true;
            }
            // Expired, remove it
            drop(entry);
            self.denials.remove(client_id);
        }
        false
    }

    /// Add a time-based denial for a client
    pub fn add_denial(&self, client_id: &str, duration: Duration) {
        let expiry = Instant::now() + duration;
        self.denials.insert(client_id.to_string(), expiry);
        tracing::info!(
            "Added guardrail denial: client={}, duration={}s",
            client_id,
            duration.as_secs(),
        );
    }

    /// Add a 1-hour denial
    pub fn add_1_hour_denial(&self, client_id: &str) {
        self.add_denial(client_id, Duration::from_secs(3600));
    }

    /// Clean up expired denials
    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let expired: Vec<_> = self
            .denials
            .iter()
            .filter(|entry| *entry.value() <= now)
            .map(|entry| entry.key().clone())
            .collect();

        let count = expired.len();
        for key in expired {
            self.denials.remove(&key);
        }
        count
    }
}

/// Tracks time-based secret scan bypasses per client
///
/// When a user clicks "Allow for 1 Hour" on a secret scan popup,
/// the bypass is stored here and checked before scanning.
#[derive(Clone, Default)]
pub struct SecretScanApprovalTracker {
    /// Map of client_id -> expiry_instant
    bypasses: Arc<DashMap<String, Instant>>,
}

impl SecretScanApprovalTracker {
    pub fn new() -> Self {
        Self {
            bypasses: Arc::new(DashMap::new()),
        }
    }

    /// Check if a client has a valid time-based secret scan bypass
    pub fn has_valid_bypass(&self, client_id: &str) -> bool {
        if let Some(entry) = self.bypasses.get(client_id) {
            if *entry > Instant::now() {
                return true;
            }
            drop(entry);
            self.bypasses.remove(client_id);
        }
        false
    }

    /// Add a time-based bypass for a client
    pub fn add_bypass(&self, client_id: &str, duration: Duration) {
        let expiry = Instant::now() + duration;
        self.bypasses.insert(client_id.to_string(), expiry);
        tracing::info!(
            "Added secret scan bypass: client={}, duration={}s",
            client_id,
            duration.as_secs(),
        );
    }

    /// Add a 1-hour bypass
    pub fn add_1_hour_bypass(&self, client_id: &str) {
        self.add_bypass(client_id, Duration::from_secs(3600));
    }

    /// Clean up expired bypasses
    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let expired: Vec<_> = self
            .bypasses
            .iter()
            .filter(|entry| *entry.value() <= now)
            .map(|entry| entry.key().clone())
            .collect();

        let count = expired.len();
        for key in expired {
            self.bypasses.remove(&key);
        }
        count
    }
}

/// Tracks time-based model approvals for the model firewall
///
/// When a user clicks "Allow for 1 Hour" on a model permission popup,
/// the approval is stored here and checked before triggering new popups.
#[derive(Clone, Default)]
pub struct ModelApprovalTracker {
    /// Map of (client_id, provider__model_id) -> expiry_instant
    approvals: Arc<DashMap<(String, String), Instant>>,
}

impl ModelApprovalTracker {
    pub fn new() -> Self {
        Self {
            approvals: Arc::new(DashMap::new()),
        }
    }

    /// Check if a model has a valid time-based approval
    pub fn has_valid_approval(&self, client_id: &str, provider: &str, model_id: &str) -> bool {
        let key = (client_id.to_string(), format!("{}__{}", provider, model_id));
        if let Some(entry) = self.approvals.get(&key) {
            if *entry > Instant::now() {
                return true;
            }
            // Expired, remove it
            drop(entry);
            self.approvals.remove(&key);
        }
        false
    }

    /// Add a time-based approval for a model (default: 1 hour)
    pub fn add_approval(
        &self,
        client_id: &str,
        provider: &str,
        model_id: &str,
        duration: Duration,
    ) {
        let key = (client_id.to_string(), format!("{}__{}", provider, model_id));
        let expiry = Instant::now() + duration;
        self.approvals.insert(key, expiry);
        tracing::info!(
            "Added model approval: client={}, model={}__{}",
            client_id,
            provider,
            model_id,
        );
    }

    /// Add a 1-minute approval
    pub fn add_1_minute_approval(&self, client_id: &str, provider: &str, model_id: &str) {
        self.add_approval(client_id, provider, model_id, Duration::from_secs(60));
    }

    /// Add a 1-hour approval
    pub fn add_1_hour_approval(&self, client_id: &str, provider: &str, model_id: &str) {
        self.add_approval(client_id, provider, model_id, Duration::from_secs(3600));
    }

    /// Clean up expired approvals
    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let expired: Vec<_> = self
            .approvals
            .iter()
            .filter(|entry| *entry.value() <= now)
            .map(|entry| entry.key().clone())
            .collect();

        let count = expired.len();
        for key in expired {
            self.approvals.remove(&key);
        }
        count
    }
}

/// Tracks time-based free-tier fallback approvals
///
/// When a user clicks "Allow for 1 Hour" on a free-tier fallback popup,
/// the approval is stored here and checked before triggering new popups.
/// Keyed only by client_id (not per-model, since it's a blanket "allow paid" approval).
#[derive(Clone, Default)]
pub struct FreeTierApprovalTracker {
    /// Map of client_id -> expiry_instant
    approvals: Arc<DashMap<String, Instant>>,
}

impl FreeTierApprovalTracker {
    pub fn new() -> Self {
        Self {
            approvals: Arc::new(DashMap::new()),
        }
    }

    /// Check if a client has a valid time-based free-tier fallback approval
    pub fn has_valid_approval(&self, client_id: &str) -> bool {
        if let Some(entry) = self.approvals.get(client_id) {
            if *entry > Instant::now() {
                return true;
            }
            drop(entry);
            self.approvals.remove(client_id);
        }
        false
    }

    /// Add a time-based approval for free-tier fallback
    pub fn add_approval(&self, client_id: &str, duration: Duration) {
        let expiry = Instant::now() + duration;
        self.approvals.insert(client_id.to_string(), expiry);
        tracing::info!(
            "Added free-tier fallback approval: client={}, duration={}s",
            client_id,
            duration.as_secs(),
        );
    }

    /// Add a 1-minute approval for free-tier fallback
    pub fn add_1_minute_approval(&self, client_id: &str) {
        self.add_approval(client_id, Duration::from_secs(60));
    }

    /// Add a 1-hour approval for free-tier fallback
    pub fn add_1_hour_approval(&self, client_id: &str) {
        self.add_approval(client_id, Duration::from_secs(3600));
    }

    /// Clean up expired approvals
    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let expired: Vec<_> = self
            .approvals
            .iter()
            .filter(|entry| *entry.value() <= now)
            .map(|entry| entry.key().clone())
            .collect();

        let count = expired.len();
        for key in expired {
            self.approvals.remove(&key);
        }
        count
    }
}

/// Time-based auto-router approval tracker.
///
/// When auto-routing permission is "Ask", the user can grant a time-limited approval
/// (1 minute or 1 hour) to auto-route requests without further popups.
/// Keyed by client_id.
#[derive(Clone, Default)]
pub struct AutoRouterApprovalTracker {
    approvals: Arc<DashMap<String, Instant>>,
}

impl AutoRouterApprovalTracker {
    pub fn new() -> Self {
        Self {
            approvals: Arc::new(DashMap::new()),
        }
    }

    pub fn has_valid_approval(&self, client_id: &str) -> bool {
        if let Some(entry) = self.approvals.get(client_id) {
            if *entry > Instant::now() {
                return true;
            }
            drop(entry);
            self.approvals.remove(client_id);
        }
        false
    }

    pub fn add_approval(&self, client_id: &str, duration: Duration) {
        let expiry = Instant::now() + duration;
        self.approvals.insert(client_id.to_string(), expiry);
        tracing::info!(
            "Added auto-router approval: client={}, duration={}s",
            client_id,
            duration.as_secs(),
        );
    }

    pub fn add_1_minute_approval(&self, client_id: &str) {
        self.add_approval(client_id, Duration::from_secs(60));
    }

    pub fn add_1_hour_approval(&self, client_id: &str) {
        self.add_approval(client_id, Duration::from_secs(3600));
    }

    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let expired: Vec<_> = self
            .approvals
            .iter()
            .filter(|entry| *entry.value() <= now)
            .map(|entry| entry.key().clone())
            .collect();

        let count = expired.len();
        for key in expired {
            self.approvals.remove(&key);
        }
        count
    }
}

/// Server state shared across all handlers
#[derive(Clone)]
pub struct AppState {
    /// Private owned files and durable native batch state; lazy, no startup IO.
    pub batch_store: Arc<lr_batches::BatchStore>,
    /// Stored `/v1/responses` conversations; opened by the first request.
    pub responses_store: Arc<parking_lot::Mutex<crate::routes::responses::ResponsesStoreSlot>>,
    pub realtime_tickets: Arc<crate::realtime::tickets::Tickets>,
    pub video_io: Arc<tokio::sync::Semaphore>,
    pub batch_runtime: Arc<crate::batch_jobs::BatchRuntime>,
    pub file_upload_slots: Arc<tokio::sync::Semaphore>,
    /// Router for intelligent model selection and routing
    pub router: Arc<Router>,

    /// Unified client manager for authentication (replaces api_key_manager and oauth_client_manager)
    pub client_manager: Arc<ClientManager>,

    /// OAuth token store for short-lived access tokens
    pub token_store: Arc<TokenStore>,

    /// MCP server manager
    pub mcp_server_manager: Arc<McpServerManager>,

    /// MCP unified gateway
    pub mcp_gateway: Arc<McpGateway>,

    /// Rate limiter manager
    pub rate_limiter: Arc<RateLimiterManager>,

    /// Provider registry for listing models
    pub provider_registry: Arc<ProviderRegistry>,

    /// Configuration manager for accessing client routing configs
    pub config_manager: Arc<ConfigManager>,

    /// Generation tracking for /v1/generation endpoint
    pub generation_tracker: Arc<GenerationTracker>,

    /// Metrics collector for tracking usage
    pub metrics_collector: Arc<MetricsCollector>,

    /// Access logger for persistent request logging
    pub access_logger: Arc<AccessLogger>,

    /// MCP access logger for persistent MCP request logging
    pub mcp_access_logger: Arc<McpAccessLogger>,

    /// Sink for UI events (attached after host initialization)
    pub events: lr_events::EventSlot,

    /// Transient secret for internal UI testing (never persisted, regenerated on startup)
    /// Used to allow the Tauri frontend to bypass API key restrictions when testing models
    pub internal_test_secret: Arc<String>,

    /// Tray graph manager for real-time token visualization (optional, only in UI mode)
    /// Behind RwLock to allow setting it after AppState creation during Tauri setup
    pub tray_graph_manager: Arc<RwLock<Option<Arc<dyn TokenRecorder>>>>,

    /// Broadcast channel for MCP server notifications
    /// Allows multiple clients to subscribe to real-time notifications from MCP servers
    /// Format: (server_id, notification)
    pub mcp_notification_broadcast:
        Arc<tokio::sync::broadcast::Sender<(String, JsonRpcNotification)>>,

    /// SSE connection manager for MCP HTTP+SSE transport
    /// Tracks active SSE connections and routes responses to the correct stream
    pub sse_connection_manager: Arc<SseConnectionManager>,

    /// Parked MRTR calls for stateless (2026-07-28) MCP clients
    /// (in-flight gateway requests that returned input_required, SEP-2322)
    pub mrtr_manager: Arc<MrtrManager>,

    /// Track which MCP servers have notification handlers registered (to prevent duplicates)
    pub mcp_notification_handlers_registered: Arc<DashMap<String, bool>>,

    /// Centralized health cache for providers and MCP servers
    pub health_cache: Arc<HealthCacheManager>,

    /// Time-based model approval tracker for model firewall
    pub model_approval_tracker: Arc<ModelApprovalTracker>,

    /// Time-based guardrail bypass tracker (allow for 1 hour)
    pub guardrail_approval_tracker: Arc<GuardrailApprovalTracker>,

    /// Time-based guardrail denial tracker (deny for 1 hour)
    pub guardrail_denial_tracker: Arc<GuardrailDenialTracker>,

    /// Time-based free-tier fallback approval tracker
    pub free_tier_approval_tracker: Arc<FreeTierApprovalTracker>,

    /// Time-based auto-router approval tracker
    pub auto_router_approval_tracker: Arc<AutoRouterApprovalTracker>,

    /// Time-based secret scan bypass tracker (allow for 1 hour)
    pub secret_scan_approval_tracker: Arc<SecretScanApprovalTracker>,

    /// Secret scanning engine (swappable at runtime)
    pub secret_scanner: Arc<RwLock<Option<Arc<lr_secret_scanner::SecretScanEngine>>>>,

    /// Why the last scanner build failed, so requests forwarded without
    /// scanning can say so. `None` after a successful build.
    pub secret_scanner_error: Arc<RwLock<Option<String>>>,

    /// Secrets that are redacted for every client, whatever its Secret Scan
    /// action: passwords fetched from a password manager, and values the user
    /// marked as always to redact.
    pub known_secrets: Arc<lr_secret_scanner::KnownSecrets>,

    /// Which clients may use the references to passwords that others got. Set
    /// once the password managers are started.
    pub password_sharing:
        Arc<std::sync::OnceLock<Arc<dyn lr_secret_scanner::placeholders::Sharing>>>,

    /// Memoized "has the user permanently ignored this secret?" verdicts.
    /// The digest KDF is deliberately slow, and a dismissed secret recurs on
    /// every later request carrying it, so verdicts must not be recomputed
    /// per request.
    pub secret_dismissal_cache: Arc<lr_secret_scanner::dismissal::DismissalCache>,

    /// Safety engine for LLM-based content inspection (swappable at runtime)
    pub safety_engine: Arc<RwLock<Option<Arc<lr_guardrails::SafetyEngine>>>>,

    /// Prompt compression service (LLMLingua-2 via Candle)
    pub compression_service: Arc<RwLock<Option<Arc<lr_compression::CompressionService>>>>,

    /// Memory service for persistent conversation memory (native FTS5)
    pub memory_service: Arc<RwLock<Option<Arc<lr_memory::MemoryService>>>>,

    /// Embedding service for semantic vector search (all-MiniLM-L6-v2)
    pub embedding_service: Arc<RwLock<Option<Arc<lr_embeddings::EmbeddingService>>>>,

    /// MCP via LLM agentic orchestrator (experimental)
    pub mcp_via_llm_manager: Arc<McpViaLlmManager>,

    /// Sampling approval manager for Ask-mode sampling requests
    pub sampling_approval_manager: Arc<lr_mcp::gateway::sampling_approval::SamplingApprovalManager>,

    /// In-memory monitor event store for real-time traffic inspection
    pub monitor_store: Arc<lr_monitor::MonitorEventStore>,

    /// Push Relay (set up by [`Self::with_mcp`]).
    pub push_relay: Option<Arc<lr_mcp::gateway::push_relay::PushRelay>>,
}

impl AppState {
    /// Build the secret scanner from the current config, or clear it when
    /// secret scanning is off for every client. A build failure is recorded
    /// in [`Self::secret_scanner_error`] and leaves no scanner installed.
    pub fn rebuild_secret_scanner(&self) -> Result<(), String> {
        let config = self.config_manager.get();
        let ss_config = &config.secret_scanning;
        if !ss_config.enabled_for_any_client(&config.clients) {
            *self.secret_scanner.write() = None;
            *self.secret_scanner_error.write() = None;
            tracing::info!("Secret scanning disabled");
            return Ok(());
        }
        let engine_config = lr_secret_scanner::SecretScanEngineConfig {
            entropy_threshold: ss_config.entropy_threshold,
            allowlist: ss_config.allowlist.clone(),
            scan_system_messages: ss_config.scan_system_messages,
        };
        match lr_secret_scanner::SecretScanEngine::new(&engine_config) {
            Ok(engine) => {
                *self.secret_scanner.write() = Some(Arc::new(engine));
                *self.secret_scanner_error.write() = None;
                tracing::info!("Secret scanner initialized");
                Ok(())
            }
            Err(e) => {
                tracing::error!("Failed to initialize secret scanner: {}", e);
                *self.secret_scanner.write() = None;
                *self.secret_scanner_error.write() = Some(e.to_string());
                Err(format!("Failed to initialize secret scanner: {}", e))
            }
        }
    }

    /// Why no scanner is installed, for warnings on unscanned requests.
    pub fn secret_scanner_unavailable_reason(&self) -> String {
        match self.secret_scanner_error.read().as_deref() {
            Some(error) => format!("Secret scanner failed to initialize ({error})"),
            None => "Secret scanner is not initialized".to_string(),
        }
    }

    pub fn new(
        router: Arc<Router>,
        rate_limiter: Arc<RateLimiterManager>,
        provider_registry: Arc<ProviderRegistry>,
        config_manager: Arc<ConfigManager>,
        client_manager: Arc<ClientManager>,
        token_store: Arc<TokenStore>,
        metrics_collector: Arc<MetricsCollector>,
        health_cache: Option<Arc<HealthCacheManager>>,
    ) -> Self {
        // Generate a random bearer token for internal UI testing
        // This is regenerated on every app start and never persisted
        let internal_test_secret = lr_utils::crypto::generate_api_key()
            .unwrap_or_else(|_| format!("lr-internal-{}", Uuid::new_v4().simple()));

        // Get logging config (retention and enabled status)
        let logging_config = &config_manager.get().logging;
        let retention_days = logging_config.retention_days;
        let access_log_enabled = logging_config.enable_access_log;

        // Initialize access logger with configured retention and enabled status
        let access_logger =
            AccessLogger::new(retention_days, access_log_enabled).unwrap_or_else(|e| {
                tracing::error!("Failed to initialize access logger: {}", e);
                panic!("Access logger initialization failed");
            });

        // Initialize MCP access logger with configured retention and enabled status
        let mcp_access_logger = McpAccessLogger::new(retention_days, access_log_enabled)
            .unwrap_or_else(|e| {
                tracing::error!("Failed to initialize MCP access logger: {}", e);
                panic!("MCP access logger initialization failed");
            });

        // Create broadcast channel for MCP notifications
        // Capacity of 1000 messages - old messages dropped if no subscribers are reading fast enough
        let (notification_tx, _rx) = tokio::sync::broadcast::channel(1000);

        // Create broadcast channel for per-client permission change notifications

        // Create placeholder MCP manager and gateway (will be replaced by with_mcp)
        let mcp_server_manager = Arc::new(McpServerManager::new());
        let mcp_gateway = Arc::new(McpGateway::new(
            mcp_server_manager.clone(),
            lr_mcp::gateway::GatewayConfig::default(),
            router.clone(),
        ));

        // Read config before moving config_manager into struct
        let mcp_via_llm_config = config_manager.get().mcp_via_llm.clone();
        let context_management_config = config_manager.get().context_management.clone();

        // Wrap notification_tx in Arc before struct init so it can be shared
        let notification_broadcast = Arc::new(notification_tx);

        let batch_root = config_manager.config_path().with_extension("batch-store");
        let batch_store = Arc::new(lr_batches::BatchStore::new(batch_root));
        rate_limiter.set_batch_store(batch_store.clone());
        let known_secrets = Arc::new(lr_secret_scanner::KnownSecrets::open(
            config_manager
                .config_path()
                .with_file_name("known-secrets.db"),
            lr_api_keys::keychain_trait::lazy_credential_storage(),
        ));
        let result = Self {
            batch_store,
            responses_store: Default::default(),
            realtime_tickets: Arc::new(crate::realtime::tickets::Tickets::default()),
            video_io: Arc::new(tokio::sync::Semaphore::new(4)),
            batch_runtime: Arc::new(crate::batch_jobs::BatchRuntime::default()),
            file_upload_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            router,
            client_manager,
            token_store,
            mcp_server_manager,
            mcp_gateway,
            rate_limiter,
            provider_registry,
            config_manager,
            generation_tracker: Arc::new(GenerationTracker::new()),
            metrics_collector,
            access_logger: Arc::new(access_logger),
            mcp_access_logger: Arc::new(mcp_access_logger),
            events: lr_events::EventSlot::new(),
            internal_test_secret: Arc::new(internal_test_secret),
            tray_graph_manager: Arc::new(RwLock::new(None)),
            mcp_notification_broadcast: notification_broadcast.clone(),
            sse_connection_manager: Arc::new(SseConnectionManager::new()),
            mrtr_manager: Arc::new(MrtrManager::new()),
            mcp_notification_handlers_registered: Arc::new(DashMap::new()),
            health_cache: health_cache.unwrap_or_else(|| Arc::new(HealthCacheManager::new())),
            model_approval_tracker: Arc::new(ModelApprovalTracker::new()),
            guardrail_approval_tracker: Arc::new(GuardrailApprovalTracker::new()),
            guardrail_denial_tracker: Arc::new(GuardrailDenialTracker::new()),
            free_tier_approval_tracker: Arc::new(FreeTierApprovalTracker::new()),
            auto_router_approval_tracker: Arc::new(AutoRouterApprovalTracker::new()),
            secret_scan_approval_tracker: Arc::new(SecretScanApprovalTracker::new()),
            secret_scanner: Arc::new(RwLock::new(None)),
            secret_scanner_error: Arc::new(RwLock::new(None)),
            known_secrets,
            password_sharing: Arc::default(),
            secret_dismissal_cache: Arc::new(lr_secret_scanner::dismissal::DismissalCache::new()),
            safety_engine: Arc::new(RwLock::new(None)),
            compression_service: Arc::new(RwLock::new(None)),
            memory_service: Arc::new(RwLock::new(None)),
            embedding_service: Arc::new(RwLock::new(None)),
            mcp_via_llm_manager: {
                let manager = McpViaLlmManager::new(mcp_via_llm_config);
                manager.update_context_management_config(context_management_config);
                // Monitor callback is wired after monitor_store is available (see below)
                Arc::new(manager)
            },
            sampling_approval_manager: Arc::new(
                lr_mcp::gateway::sampling_approval::SamplingApprovalManager::new_with_broadcast(
                    120,
                    notification_broadcast.clone(),
                ),
            ),
            monitor_store: Arc::new(lr_monitor::MonitorEventStore::new(1000)),
            push_relay: None,
        };

        // Before the server accepts requests: a request arriving while the
        // scanner is missing is forwarded without secret detection.
        let _ = result.rebuild_secret_scanner();

        let capture_config = result.config_manager.clone();
        result.monitor_store.set_payload_policy(move |client| {
            client.is_some_and(|id| capture_config.client_privacy(id).redact_payloads())
        });

        // Wire MCP via LLM monitor callbacks
        let monitor = result.monitor_store.clone();
        result.mcp_via_llm_manager.set_monitor_emit(Arc::new(
            move |event_type, client_id, client_name, session_id, data, status, duration_ms| {
                monitor.push(
                    event_type,
                    client_id,
                    client_name,
                    session_id,
                    data,
                    status,
                    duration_ms,
                )
            },
        ));
        let monitor = result.monitor_store.clone();
        result
            .mcp_via_llm_manager
            .set_monitor_update(Arc::new(move |id, updater| {
                monitor.update(id, updater);
            }));

        result
    }

    /// Replace the safety engine at runtime (e.g. after downloading models)
    pub fn replace_safety_engine(&self, engine: Arc<lr_guardrails::SafetyEngine>) {
        *self.safety_engine.write() = Some(engine);
    }

    /// Add MCP manager to the state
    pub fn with_mcp(self, mcp_server_manager: Arc<McpServerManager>) -> Self {
        mcp_server_manager.set_health_cache(self.health_cache.clone());
        // Build gateway config from global MCP gateway settings
        let mcp_gateway_settings = self.config_manager.get().mcp_gateway.clone();
        let gateway_config = lr_mcp::gateway::GatewayConfig {
            sampling: mcp_gateway_settings.sampling,
            elicitation_mode: mcp_gateway_settings.elicitation_mode,
            ..lr_mcp::gateway::GatewayConfig::default()
        };

        // Create gateway with the actual MCP server manager and notification broadcast
        let mcp_gateway = Arc::new(McpGateway::new_with_broadcast(
            mcp_server_manager.clone(),
            gateway_config,
            self.router.clone(),
            Some(self.mcp_notification_broadcast.clone()),
        ));

        // Share the same approval manager between gateway and server
        mcp_gateway.set_sampling_approval_manager(self.sampling_approval_manager.clone());

        let live_clients = self.client_manager.clone();
        mcp_gateway.set_client_source(Arc::new(move |id| live_clients.get_client(id)));

        // Per-client sampling limits, read from the live client config
        let limits_clients = self.client_manager.clone();
        mcp_gateway.set_sampling_limits_source(Arc::new(move |client_id| {
            limits_clients
                .get_client(client_id)
                .map(|client| {
                    lr_mcp::gateway::sampling_limits::SamplingLimits::from_client(&client)
                })
                .unwrap_or_default()
        }));

        // Push Relay settings, and remembered upstream capabilities written
        // back to the config as derived state (no config-changed event)
        mcp_gateway.update_push_relay_config(&self.config_manager.get().push_relay);
        let snapshot_config = self.config_manager.clone();
        mcp_gateway.set_capability_snapshot_persister(Arc::new(move |snapshots| {
            let config_manager = snapshot_config.clone();
            Box::pin(async move {
                match config_manager.record_capability_snapshots(&snapshots) {
                    Ok(true) => {
                        if let Err(e) = config_manager.save().await {
                            tracing::warn!("Failed to save remembered MCP capabilities: {}", e);
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!("Failed to record remembered MCP capabilities: {}", e)
                    }
                }
            })
        }));

        // Push Relay: relays upstream push to clients. It reads clients from
        // the client manager and writes permanent decisions to the config.
        // Try it out's internal test sessions are not in the manager; they
        // get a stand-in client that inherits the global default permission.
        let client_manager = self.client_manager.clone();
        let push_relay = lr_mcp::gateway::push_relay::PushRelay::new(
            mcp_gateway.as_ref().clone(),
            self.config_manager.get().push_relay,
            Arc::new(move |client_id| {
                client_manager.get_client(client_id).or_else(|| {
                    crate::routes::helpers::is_internal_client(client_id)
                        .then(crate::routes::helpers::internal_push_client)
                })
            }),
        );
        let persist_config = self.config_manager.clone();
        push_relay.set_persister(Arc::new(move |client_id, change| {
            let config_manager = persist_config.clone();
            Box::pin(async move {
                config_manager
                    .update(|cfg| {
                        if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                            apply_push_config_change(client, &change);
                        }
                    })
                    .map_err(|e| e.to_string())?;
                config_manager.save().await.map_err(|e| e.to_string())
            })
        }));
        mcp_gateway.set_push_relay(push_relay.clone());
        mcp_gateway.register_virtual_server(push_relay.tools_server());

        // Wire passthrough: forward server→client requests via SSE connection manager
        let sse_mgr = self.sse_connection_manager.clone();
        mcp_gateway.set_client_request_sender(move |client_id, request| {
            sse_mgr.send_request(client_id, request)
        });

        // Wire context management savings to the metrics database
        let mc = self.metrics_collector.clone();
        mcp_gateway.set_on_context_saved(move |bytes_saved| {
            // Rough estimate: ~4 chars per token
            let tokens_saved = bytes_saved / 4;
            mc.record_feature_event("feature_context_mgmt", tokens_saved, 0.0);
        });

        // Wire MCP monitor events to the monitor store. Requests that finish
        // (a pending event turning complete or error, or one emitted already
        // finished) are also recorded in the MCP traffic metrics.
        let monitor = self.monitor_store.clone();
        let metrics = self.metrics_collector.clone();
        mcp_gateway.set_on_monitor_event(
            move |event_type, client_id, client_name, session_id, data, status, duration_ms| {
                let id = monitor.push(
                    event_type,
                    client_id,
                    client_name,
                    session_id,
                    data,
                    status,
                    duration_ms,
                );
                if status != lr_monitor::EventStatus::Pending {
                    if let Some(finished) = monitor
                        .get(&id)
                        .as_ref()
                        .and_then(crate::mcp_request_metrics::finished_mcp_request)
                    {
                        metrics.mcp().record(&finished.as_metrics());
                    }
                }
                id
            },
        );

        // Wire MCP gateway monitor update to the monitor store
        let monitor = self.monitor_store.clone();
        let metrics = self.metrics_collector.clone();
        mcp_gateway.set_on_monitor_update(Arc::new(move |id, updater| {
            let mut finished = None;
            monitor.update(id, |event| {
                let was_pending = event.status == lr_monitor::EventStatus::Pending;
                updater(event);
                if was_pending {
                    finished = crate::mcp_request_metrics::finished_mcp_request(event);
                }
            });
            if let Some(finished) = finished {
                metrics.mcp().record(&finished.as_metrics());
            }
        }));

        // Wire MCP server manager monitor events to the monitor store
        let monitor = self.monitor_store.clone();
        mcp_server_manager.set_monitor_emit(Arc::new(
            move |event_type, client_id, client_name, session_id, data, status, duration_ms| {
                monitor.push(
                    event_type,
                    client_id,
                    client_name,
                    session_id,
                    data,
                    status,
                    duration_ms,
                )
            },
        ));

        Self {
            mcp_server_manager,
            mcp_gateway,
            push_relay: Some(push_relay),
            ..self
        }
    }

    /// The one path by which saved settings reach the Push Relay. Call after
    /// any configuration write: global `push_relay` settings, a client's push
    /// permissions or fallback mode, and MCP permission changes (which can
    /// newly hide a server, so its events must stop). Changed global settings
    /// are applied; either way held events are re-evaluated against the new
    /// permissions, list changes are announced and streams that became
    /// blocked end. Idempotent.
    pub fn sync_push_relay_settings(&self) {
        let config = self.config_manager.get().push_relay;
        match &self.push_relay {
            Some(relay) => {
                if relay.config() != config {
                    relay.update_config(&config);
                } else {
                    relay.notify_clients_changed();
                }
            }
            None => self.mcp_gateway.update_push_relay_config(&config),
        }
    }

    /// Keep a prompt compression service while the default or any client has
    /// compression on, for the configured model. The model itself loads with
    /// the first text to compress. Call at startup and after any
    /// configuration write; idempotent.
    pub async fn sync_compression_service(&self) {
        let replaced = {
            let mut service = self.compression_service.write();
            // Read under the lock, so that the last writer has the last
            // configuration.
            let config = self.config_manager.get();
            let settings = &config.prompt_compression;
            let wanted = settings.enabled
                || config
                    .clients
                    .iter()
                    .any(|client| client.prompt_compression.enabled == Some(true));
            let current = service
                .as_ref()
                .is_some_and(|service| service.config().model_size == settings.model_size);
            if wanted && current {
                return;
            }
            let next = if wanted {
                match lr_compression::CompressionService::new(settings.clone()) {
                    Ok(service) => Some(Arc::new(service)),
                    Err(e) => {
                        tracing::warn!("Prompt compression is unavailable: {}", e);
                        None
                    }
                }
            } else {
                None
            };
            std::mem::replace(&mut *service, next)
        };
        if let Some(replaced) = replaced {
            replaced.unload().await;
        }
    }

    /// Get the internal test secret for UI testing
    /// Only accessible via Tauri IPC, not exposed over HTTP
    pub fn get_internal_test_secret(&self) -> String {
        (*self.internal_test_secret).clone()
    }

    /// Attach the UI event sink (called once the host is initialized)
    pub fn set_event_sink(&self, sink: lr_events::SharedEventSink) {
        self.events.set(sink.clone());

        // Also attach it to the loggers
        self.access_logger.set_event_sink(sink.clone());
        self.mcp_access_logger.set_event_sink(sink.clone());
        // Also attach it to the health cache
        self.health_cache.set_event_sink(sink.clone());
        // Also attach it to the SSE connection manager for connection events
        self.sse_connection_manager.set_event_sink(sink.clone());
        // Also attach it to the monitor store
        {
            let h = sink;
            #[cfg(debug_assertions)]
            let debug_export = debug_monitor_export();
            #[cfg(debug_assertions)]
            let debug_store = Arc::downgrade(&self.monitor_store);
            self.monitor_store.set_emitter(move |event_name, payload| {
                use lr_events::EventSinkExt;
                #[cfg(debug_assertions)]
                if let Some(file) = &debug_export {
                    if let Ok(summary) =
                        serde_json::from_str::<lr_monitor::MonitorEventSummary>(&payload)
                    {
                        if let Some(event) = debug_store
                            .upgrade()
                            .and_then(|store| store.get(&summary.id))
                        {
                            if let Ok(mut file) = file.lock() {
                                use std::io::Write;
                                if serde_json::to_writer(&mut *file, &event).is_ok() {
                                    let _ = file.write_all(b"\n");
                                }
                            }
                        }
                    }
                }
                // The payload is delivered as a JSON string, as before.
                h.emit(event_name, &payload);
            });
        }
    }

    /// Set the tray graph manager (called after Tauri initialization when it's created)
    pub fn set_tray_graph_manager(&self, manager: Arc<dyn TokenRecorder>) {
        *self.tray_graph_manager.write() = Some(manager);
    }

    /// Emit an event if a sink is attached. The payload is delivered as a
    /// JSON string.
    pub fn emit_event(&self, event: &str, payload: &str) {
        self.events.emit(event, payload);
    }

    /// Record client activity (HTTP request, SSE connection, etc.)
    /// Emits a "client-activity" event with the client ID
    pub fn record_client_activity(&self, client_id: &str) {
        if self.events.emit("client-activity", client_id) {
            tracing::debug!("Emitted client-activity event for client: {}", client_id);
        } else {
            tracing::warn!("Cannot emit client-activity: event sink not set");
        }
    }
}

/// Tracks generation details for the /v1/generation endpoint
pub struct GenerationTracker {
    /// Map of generation ID to generation details
    generations: DashMap<String, GenerationDetails>,

    /// Generation IDs in insertion order, so the count cap can drop the oldest
    /// without scanning or sorting the map.
    order: parking_lot::Mutex<VecDeque<String>>,

    /// Retention period in seconds (default: 7 days)
    retention_period_secs: i64,

    /// Hard ceiling on tracked generations. Retention alone does not bound
    /// memory: a week of heavy traffic is millions of entries.
    max_entries: usize,

    /// Unix seconds of the last retention sweep.
    last_sweep_secs: AtomicI64,
}

/// How many generations to keep. Entries are small, so this is generous enough
/// that a lookup of any recent generation still hits.
const MAX_TRACKED_GENERATIONS: usize = 50_000;

/// How often the retention sweep may run. Sweeping is a full scan, so doing it
/// per recorded request made the cost of tracking grow with the map itself.
const GENERATION_SWEEP_INTERVAL_SECS: i64 = 300;

impl GenerationTracker {
    pub fn new() -> Self {
        Self {
            generations: DashMap::new(),
            order: parking_lot::Mutex::new(VecDeque::new()),
            retention_period_secs: 7 * 24 * 60 * 60, // 7 days
            max_entries: MAX_TRACKED_GENERATIONS,
            last_sweep_secs: AtomicI64::new(Utc::now().timestamp()),
        }
    }

    /// Record a new generation
    pub fn record(&self, id: String, details: GenerationDetails) {
        {
            // Held across the insert so the map and the order queue cannot
            // disagree about which entries exist.
            let mut order = self.order.lock();
            if self.generations.insert(id.clone(), details).is_none() {
                order.push_back(id);
            }
            while order.len() > self.max_entries {
                match order.pop_front() {
                    Some(oldest) => {
                        self.generations.remove(&oldest);
                    }
                    None => break,
                }
            }
        }

        self.sweep_if_due();
    }

    /// Run the retention sweep, but at most once per
    /// [`GENERATION_SWEEP_INTERVAL_SECS`].
    fn sweep_if_due(&self) {
        let now = Utc::now().timestamp();
        let last = self.last_sweep_secs.load(Ordering::Relaxed);
        if now.saturating_sub(last) < GENERATION_SWEEP_INTERVAL_SECS {
            return;
        }
        // Whichever request wins the swap does the scan; the rest move on.
        if self
            .last_sweep_secs
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        self.cleanup();
    }

    /// Get generation details by ID
    pub fn get(&self, id: &str) -> Option<GenerationDetailsResponse> {
        self.generations.get(id).map(|entry| entry.to_response())
    }

    /// Remove expired generations
    fn cleanup(&self) {
        let now = Utc::now();
        let cutoff = now.timestamp() - self.retention_period_secs;

        self.generations
            .retain(|_, details| details.created_at.timestamp() > cutoff);

        // Drop the ids the sweep just expired, or the order queue would keep
        // growing and start evicting live entries on its own.
        let mut order = self.order.lock();
        order.retain(|id| self.generations.contains_key(id));
    }
}

impl Default for GenerationTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Internal generation details
pub struct GenerationDetails {
    pub id: String,
    pub model: String,
    pub provider: String,
    pub created_at: DateTime<Utc>,
    pub finish_reason: String,
    pub tokens: TokenUsage,
    pub cost: Option<CostDetails>,
    pub started_at: Instant,
    pub completed_at: Instant,
    pub provider_health: Option<ProviderHealthSnapshot>,
    pub api_key_id: String,
    pub user: Option<String>,
    pub stream: bool,
}

impl GenerationDetails {
    pub fn to_response(&self) -> GenerationDetailsResponse {
        let latency_ms = self
            .completed_at
            .duration_since(self.started_at)
            .as_millis() as u64;

        GenerationDetailsResponse {
            id: self.id.clone(),
            model: self.model.clone(),
            provider: self.provider.clone(),
            created: self.created_at.timestamp(),
            finish_reason: self.finish_reason.clone(),
            tokens: self.tokens.clone(),
            cost: self.cost.clone(),
            latency_ms,
            provider_health: self.provider_health.clone(),
            api_key_id: mask_api_key(&self.api_key_id),
            user: self.user.clone(),
            stream: self.stream,
        }
    }
}

/// Mask API key for display (show first 3 and last 3 chars)
fn mask_api_key(key: &str) -> String {
    if key.len() <= 6 {
        return "*".repeat(key.len());
    }

    let prefix = &key[..3];
    let suffix = &key[key.len() - 3..];
    format!("{}***{}", prefix, suffix)
}

/// Authenticated request context
/// This is attached to requests after authentication middleware
#[derive(Clone)]
pub struct AuthContext {
    /// Process-salted fingerprint of the authenticated credential; never serialized.
    pub credential_scope: Option<String>,
    pub api_key_id: String,
    pub model_selection: Option<ModelSelection>, // Legacy, kept for backward compatibility
}

/// Model selection mode for an API key
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ModelSelection {
    /// All models from all providers (including future models)
    All,

    /// Custom selection of providers and/or individual models
    Custom {
        /// If true, all models are allowed (including future models)
        #[serde(default)]
        selected_all: bool,
        /// Providers where ALL models are selected (including future models)
        selected_providers: Vec<String>,
        /// Individual models selected as (provider, model) pairs
        selected_models: Vec<(String, String)>,
    },

    /// Legacy: Direct model selection (deprecated, use Custom instead)
    #[deprecated(note = "Use ModelSelection::Custom instead")]
    DirectModel { provider: String, model: String },

    /// Legacy: Router-based selection (deprecated)
    #[deprecated(note = "Router-based selection is deprecated")]
    Router { router_name: String },
}

impl ModelSelection {
    /// Check if a model is allowed by this selection
    pub fn is_model_allowed(&self, provider_name: &str, model_id: &str) -> bool {
        match self {
            ModelSelection::All => true,
            ModelSelection::Custom {
                selected_all,
                selected_providers,
                selected_models,
            } => {
                // If all are selected, everything is allowed
                if *selected_all {
                    return true;
                }

                // Check if the provider is in the selected_providers list
                if selected_providers
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(provider_name))
                {
                    return true;
                }

                // Check if the specific (provider, model) pair is in selected_models
                selected_models.iter().any(|(p, m)| {
                    p.eq_ignore_ascii_case(provider_name) && m.eq_ignore_ascii_case(model_id)
                })
            }
            #[allow(deprecated)]
            ModelSelection::DirectModel { provider, model } => {
                provider.eq_ignore_ascii_case(provider_name) && model.eq_ignore_ascii_case(model_id)
            }
            #[allow(deprecated)]
            ModelSelection::Router { .. } => {
                // Router-based selection is deprecated
                // For now, allow all models (will be handled by router logic)
                true
            }
        }
    }
}

/// Write a Push Relay decision into a client's configuration.
pub fn apply_push_config_change(
    client: &mut lr_config::Client,
    change: &lr_mcp::gateway::push_relay::PushConfigChange,
) {
    use lr_mcp::gateway::push_relay::PushConfigChange;
    match change {
        PushConfigChange::EventPermission {
            server_id,
            event_name,
            permission,
        } => client.set_push_event_permission(server_id, event_name, Some(*permission)),
        PushConfigChange::WebhookUrl { url } => {
            client.approve_push_webhook_url(url);
        }
    }
}

/// Explicit local debug export uses the same already-sanitized event as Monitor.
/// It is absent from release builds and never enabled by normal app startup.
#[cfg(debug_assertions)]
fn debug_monitor_export() -> Option<Arc<std::sync::Mutex<std::fs::File>>> {
    let path = std::env::var_os("LOCALROUTER_DEBUG_MONITOR_LOG")?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(file) => Some(Arc::new(std::sync::Mutex::new(file))),
        Err(error) => {
            tracing::warn!("Could not open explicit debug Monitor export: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mask_api_key() {
        assert_eq!(mask_api_key("sk-1234567890"), "sk-***890");
        assert_eq!(mask_api_key("lr-abc123def456"), "lr-***456");
        assert_eq!(mask_api_key("short"), "*****");
    }

    fn sse_request(id: &str) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(serde_json::json!(id)),
            method: "sampling/createMessage".into(),
            params: None,
        }
    }

    /// A replaced registration ends its stream (the map held its only
    /// sender) and cannot unregister its successor.
    #[tokio::test]
    async fn sse_replaced_connection_ends_and_leaves_its_successor() {
        let manager = SseConnectionManager::new();
        let (mut first, first_handle) = manager.register_tracked("k");
        let (mut second, second_handle) = manager.register_tracked("k");
        assert!(first.recv().await.is_none(), "replaced stream ends");
        manager.unregister_if_current("k", &first_handle);
        assert!(manager.has_connection("k"));
        assert!(manager.send_response(
            "k",
            JsonRpcResponse::success(serde_json::json!(1), serde_json::json!({}))
        ));
        assert!(matches!(second.recv().await, Some(SseMessage::Response(_))));
        manager.unregister_if_current("k", &second_handle);
        assert!(!manager.has_connection("k"));
        assert!(second.recv().await.is_none());
    }

    /// Requests whose waiter gave up are not kept; answered ones are
    /// forgotten; one still awaited survives its stream going away.
    #[tokio::test]
    async fn sse_pending_server_requests_stay_bounded() {
        let manager = SseConnectionManager::new();
        let (_rx, handle) = manager.register_tracked("k");
        let abandoned = manager.send_request("k", sse_request("a")).unwrap();
        drop(abandoned);
        let awaited = manager.send_request("k", sse_request("b")).unwrap();
        assert_eq!(manager.pending_server_request_count(), 1, "a was pruned");
        manager.unregister_if_current("k", &handle);
        assert_eq!(manager.pending_server_request_count(), 1, "b is awaited");
        assert!(manager.resolve_server_request(
            "k",
            JsonRpcResponse::success(serde_json::json!("b"), serde_json::json!({}))
        ));
        assert!(awaited.await.is_ok());
        assert_eq!(manager.pending_server_request_count(), 0);
        assert!(
            manager.send_request("k", sse_request("c")).is_none(),
            "no stream"
        );
        assert_eq!(manager.pending_server_request_count(), 0);
    }

    #[test]
    fn test_generation_tracker() {
        let tracker = GenerationTracker::new();

        let details = GenerationDetails {
            id: "gen-123".to_string(),
            model: "gpt-4".to_string(),
            provider: "openai".to_string(),
            created_at: Utc::now(),
            finish_reason: "stop".to_string(),
            tokens: TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
                prompt_tokens_details: None,
                completion_tokens_details: None,
            },
            cost: Some(CostDetails {
                prompt_cost: 0.0001,
                completion_cost: 0.0002,
                reasoning_cost: None,
                total_cost: 0.0003,
                currency: "USD".to_string(),
            }),
            started_at: Instant::now(),
            completed_at: Instant::now(),
            provider_health: None,
            api_key_id: "lr-test123".to_string(),
            user: None,
            stream: false,
        };

        tracker.record("gen-123".to_string(), details);

        let result = tracker.get("gen-123");
        assert!(result.is_some());

        let response = result.unwrap();
        assert_eq!(response.id, "gen-123");
        assert_eq!(response.model, "gpt-4");
        assert_eq!(response.api_key_id, "lr-***123");
    }

    /// A minimal generation record, timestamped `age_secs` in the past.
    fn generation(id: &str, age_secs: i64) -> GenerationDetails {
        GenerationDetails {
            id: id.to_string(),
            model: "gpt-4".to_string(),
            provider: "openai".to_string(),
            created_at: Utc::now() - chrono::Duration::seconds(age_secs),
            finish_reason: "stop".to_string(),
            tokens: TokenUsage {
                prompt_tokens: 1,
                completion_tokens: 1,
                total_tokens: 2,
                prompt_tokens_details: None,
                completion_tokens_details: None,
            },
            cost: None,
            started_at: Instant::now(),
            completed_at: Instant::now(),
            provider_health: None,
            api_key_id: "lr-test123".to_string(),
            user: None,
            stream: false,
        }
    }

    #[test]
    fn test_generation_tracker_evicts_oldest_past_the_cap() {
        let tracker = GenerationTracker {
            generations: DashMap::new(),
            order: parking_lot::Mutex::new(VecDeque::new()),
            retention_period_secs: 7 * 24 * 60 * 60,
            max_entries: 3,
            last_sweep_secs: AtomicI64::new(Utc::now().timestamp()),
        };

        for i in 0..5 {
            let id = format!("gen-{i}");
            tracker.record(id.clone(), generation(&id, 0));
        }

        assert_eq!(tracker.generations.len(), 3);
        assert!(tracker.get("gen-0").is_none());
        assert!(tracker.get("gen-1").is_none());
        assert!(tracker.get("gen-4").is_some());
    }

    #[test]
    fn test_generation_tracker_rerecording_an_id_does_not_double_count() {
        let tracker = GenerationTracker::new();

        tracker.record("gen-dup".to_string(), generation("gen-dup", 0));
        tracker.record("gen-dup".to_string(), generation("gen-dup", 0));

        // A second write for the same id replaces the entry rather than
        // queueing a second eviction that would drop a live one.
        assert_eq!(tracker.generations.len(), 1);
        assert_eq!(tracker.order.lock().len(), 1);
    }

    #[test]
    fn test_generation_tracker_sweep_drops_expired_from_map_and_order() {
        let tracker = GenerationTracker {
            generations: DashMap::new(),
            order: parking_lot::Mutex::new(VecDeque::new()),
            retention_period_secs: 60,
            max_entries: 100,
            last_sweep_secs: AtomicI64::new(Utc::now().timestamp()),
        };

        tracker.record("old".to_string(), generation("old", 3_600));
        tracker.record("new".to_string(), generation("new", 0));
        assert_eq!(tracker.generations.len(), 2);

        tracker.cleanup();

        assert!(tracker.get("old").is_none());
        assert!(tracker.get("new").is_some());
        // The order queue must shed the expired id too, or it would later
        // evict a live entry in its place.
        assert_eq!(tracker.order.lock().len(), 1);
    }

    #[test]
    fn test_generation_tracker_sweep_is_rate_limited() {
        let tracker = GenerationTracker {
            generations: DashMap::new(),
            order: parking_lot::Mutex::new(VecDeque::new()),
            retention_period_secs: 60,
            max_entries: 100,
            last_sweep_secs: AtomicI64::new(Utc::now().timestamp()),
        };

        // Already expired, but recording must not trigger a scan: the sweep
        // just ran, so this entry survives until the interval elapses.
        tracker.record("stale".to_string(), generation("stale", 3_600));
        assert!(tracker.get("stale").is_some());

        // Backdate the last sweep past the interval; the next record sweeps.
        tracker.last_sweep_secs.store(
            Utc::now().timestamp() - GENERATION_SWEEP_INTERVAL_SECS - 1,
            Ordering::Relaxed,
        );
        tracker.record("fresh".to_string(), generation("fresh", 0));

        assert!(tracker.get("stale").is_none());
        assert!(tracker.get("fresh").is_some());
    }

    #[test]
    fn test_guardrail_approval_tracker_new() {
        let tracker = GuardrailApprovalTracker::new();
        assert!(!tracker.has_valid_bypass("client-1"));
    }

    #[test]
    fn test_guardrail_approval_tracker_1_hour_bypass() {
        let tracker = GuardrailApprovalTracker::new();

        tracker.add_1_hour_bypass("client-1");
        assert!(tracker.has_valid_bypass("client-1"));
        assert!(!tracker.has_valid_bypass("client-2"));
    }

    #[test]
    fn test_guardrail_approval_tracker_custom_duration() {
        let tracker = GuardrailApprovalTracker::new();

        tracker.add_bypass("client-1", Duration::from_secs(60));
        assert!(tracker.has_valid_bypass("client-1"));
    }

    #[test]
    fn test_guardrail_approval_tracker_expired_bypass() {
        let tracker = GuardrailApprovalTracker::new();

        // Add a bypass that expires immediately
        tracker.add_bypass("client-1", Duration::from_secs(0));
        std::thread::sleep(Duration::from_millis(10));
        assert!(!tracker.has_valid_bypass("client-1"));
    }

    #[test]
    fn test_guardrail_approval_tracker_cleanup() {
        let tracker = GuardrailApprovalTracker::new();

        tracker.add_bypass("client-1", Duration::from_secs(0));
        tracker.add_1_hour_bypass("client-2");
        std::thread::sleep(Duration::from_millis(10));

        let cleaned = tracker.cleanup_expired();
        assert_eq!(cleaned, 1); // client-1 expired

        assert!(!tracker.has_valid_bypass("client-1"));
        assert!(tracker.has_valid_bypass("client-2"));
    }

    #[test]
    fn test_guardrail_denial_tracker_new() {
        let tracker = GuardrailDenialTracker::new();
        assert!(!tracker.has_valid_denial("client-1"));
    }

    #[test]
    fn test_guardrail_denial_tracker_1_hour_denial() {
        let tracker = GuardrailDenialTracker::new();

        tracker.add_1_hour_denial("client-1");
        assert!(tracker.has_valid_denial("client-1"));
        assert!(!tracker.has_valid_denial("client-2"));
    }

    #[test]
    fn test_guardrail_denial_tracker_custom_duration() {
        let tracker = GuardrailDenialTracker::new();

        tracker.add_denial("client-1", Duration::from_secs(120));
        assert!(tracker.has_valid_denial("client-1"));
    }

    #[test]
    fn test_guardrail_denial_tracker_expired_denial() {
        let tracker = GuardrailDenialTracker::new();

        // Add a denial that expires immediately
        tracker.add_denial("client-1", Duration::from_secs(0));
        std::thread::sleep(Duration::from_millis(10));
        assert!(!tracker.has_valid_denial("client-1"));
    }

    #[test]
    fn test_guardrail_denial_tracker_cleanup() {
        let tracker = GuardrailDenialTracker::new();

        tracker.add_denial("client-1", Duration::from_secs(0));
        tracker.add_1_hour_denial("client-2");
        std::thread::sleep(Duration::from_millis(10));

        let cleaned = tracker.cleanup_expired();
        assert_eq!(cleaned, 1); // client-1 expired

        assert!(!tracker.has_valid_denial("client-1"));
        assert!(tracker.has_valid_denial("client-2"));
    }

    #[test]
    fn test_guardrail_denial_tracker_multiple_clients() {
        let tracker = GuardrailDenialTracker::new();

        tracker.add_1_hour_denial("client-1");
        tracker.add_1_hour_denial("client-2");
        tracker.add_1_hour_denial("client-3");

        assert!(tracker.has_valid_denial("client-1"));
        assert!(tracker.has_valid_denial("client-2"));
        assert!(tracker.has_valid_denial("client-3"));
        assert!(!tracker.has_valid_denial("client-4"));
    }

    #[test]
    fn test_guardrail_denial_tracker_overwrite() {
        let tracker = GuardrailDenialTracker::new();

        // Add a short denial, then overwrite with a longer one
        tracker.add_denial("client-1", Duration::from_secs(0));
        std::thread::sleep(Duration::from_millis(10));

        // Should be expired now
        assert!(!tracker.has_valid_denial("client-1"));

        // Overwrite with a longer one
        tracker.add_1_hour_denial("client-1");
        assert!(tracker.has_valid_denial("client-1"));
    }

    #[test]
    fn test_guardrail_trackers_independent() {
        // Approval and denial trackers should be independent
        let approval_tracker = GuardrailApprovalTracker::new();
        let denial_tracker = GuardrailDenialTracker::new();

        approval_tracker.add_1_hour_bypass("client-1");
        denial_tracker.add_1_hour_denial("client-2");

        // Approval tracker only knows about client-1
        assert!(approval_tracker.has_valid_bypass("client-1"));
        assert!(!approval_tracker.has_valid_bypass("client-2"));

        // Denial tracker only knows about client-2
        assert!(!denial_tracker.has_valid_denial("client-1"));
        assert!(denial_tracker.has_valid_denial("client-2"));
    }

    #[test]
    fn test_model_approval_tracker() {
        let tracker = ModelApprovalTracker::new();

        assert!(!tracker.has_valid_approval("client-1", "openai", "gpt-4"));

        tracker.add_1_hour_approval("client-1", "openai", "gpt-4");

        assert!(tracker.has_valid_approval("client-1", "openai", "gpt-4"));
        assert!(!tracker.has_valid_approval("client-1", "openai", "gpt-3.5"));
        assert!(!tracker.has_valid_approval("client-2", "openai", "gpt-4"));
    }

    fn parked_call(client_id: &str) -> ParkedMrtrCall {
        ParkedMrtrCall {
            task: tokio::spawn(async {
                Ok(JsonRpcResponse::success(
                    serde_json::Value::Null,
                    serde_json::json!({}),
                ))
            }),
            client_id: client_id.to_string(),
            offered: Vec::new(),
            parked_at: std::time::Instant::now(),
        }
    }

    #[tokio::test]
    async fn test_mrtr_park_and_resume() {
        let manager = MrtrManager::new();
        manager.park("state-1".to_string(), parked_call("client-a"));

        // Wrong client must not be able to resume someone else's call
        assert!(manager.resume("state-1", "client-b").is_none());
        // ...and the failed attempt must not consume the parked call
        let resumed = manager.resume("state-1", "client-a");
        assert!(resumed.is_some());
        // Resume is take-once
        assert!(manager.resume("state-1", "client-a").is_none());
    }

    #[tokio::test]
    async fn test_mrtr_unknown_state() {
        let manager = MrtrManager::new();
        assert!(manager.resume("nope", "client-a").is_none());
    }

    #[tokio::test]
    async fn test_mrtr_expired_calls_swept() {
        let manager = MrtrManager::new();
        let mut call = parked_call("client-a");
        call.parked_at = std::time::Instant::now() - MrtrManager::MAX_PARK * 2;
        manager.park("old".to_string(), call);

        // Any subsequent operation sweeps expired entries
        manager.park("fresh".to_string(), parked_call("client-a"));
        assert!(manager.resume("old", "client-a").is_none());
        assert!(manager.resume("fresh", "client-a").is_some());
    }
}
