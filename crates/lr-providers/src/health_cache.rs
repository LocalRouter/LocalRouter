//! Centralized health cache for providers and MCP servers
//!
//! This module provides a centralized cache for health check results,
//! enabling the frontend to display aggregate health status without
//! triggering health checks on every request.

use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::Notify;
use tracing::{debug, info};

/// Aggregate health status for the entire system
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AggregateHealthStatus {
    /// Server is down - critical failure
    Red,
    /// All systems operational
    Green,
    /// Some issues detected (providers/MCPs unhealthy or degraded)
    Yellow,
}

impl AggregateHealthStatus {
    /// Convert to a string suitable for display
    pub fn as_str(&self) -> &'static str {
        match self {
            AggregateHealthStatus::Red => "red",
            AggregateHealthStatus::Green => "green",
            AggregateHealthStatus::Yellow => "yellow",
        }
    }
}

/// Individual item health status
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ItemHealthStatus {
    /// Item is healthy and operational
    Healthy,
    /// Item is degraded (high latency, partial failures)
    Degraded,
    /// Item is unhealthy (failed health check)
    Unhealthy,
    /// Item is ready (MCP server started, not yet checked)
    Ready,
    /// Item health check is pending (not yet checked)
    #[default]
    Pending,
    /// Item is disabled (not included in aggregate health)
    Disabled,
}

impl ItemHealthStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unhealthy => "unhealthy",
            Self::Ready => "ready",
            Self::Pending => "pending",
            Self::Disabled => "disabled",
        }
    }
}

/// Health information for an individual provider or MCP server
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemHealth {
    /// Name/ID of the item
    pub name: String,
    /// Health status
    pub status: ItemHealthStatus,
    /// Response latency in milliseconds (if available)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    /// Error message (if unhealthy)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When the health was last checked
    pub last_checked: DateTime<Utc>,
}

impl ItemHealth {
    /// Create a new pending health item
    pub fn pending(name: String) -> Self {
        Self {
            name,
            status: ItemHealthStatus::Pending,
            latency_ms: None,
            error: None,
            last_checked: Utc::now(),
        }
    }

    /// Create a healthy item
    pub fn healthy(name: String, latency_ms: Option<u64>) -> Self {
        Self {
            name,
            status: ItemHealthStatus::Healthy,
            latency_ms,
            error: None,
            last_checked: Utc::now(),
        }
    }

    /// Create a degraded item
    pub fn degraded(name: String, latency_ms: Option<u64>, reason: String) -> Self {
        Self {
            name,
            status: ItemHealthStatus::Degraded,
            latency_ms,
            error: Some(reason),
            last_checked: Utc::now(),
        }
    }

    /// Create an unhealthy item
    pub fn unhealthy(name: String, error: String) -> Self {
        Self {
            name,
            status: ItemHealthStatus::Unhealthy,
            latency_ms: None,
            error: Some(error),
            last_checked: Utc::now(),
        }
    }

    /// Create a ready item (MCP server started)
    pub fn ready(name: String) -> Self {
        Self {
            name,
            status: ItemHealthStatus::Ready,
            latency_ms: None,
            error: None,
            last_checked: Utc::now(),
        }
    }

    /// Create a disabled item (not included in aggregate health)
    pub fn disabled(name: String) -> Self {
        Self {
            name,
            status: ItemHealthStatus::Disabled,
            latency_ms: None,
            error: None,
            last_checked: Utc::now(),
        }
    }
}

/// Cached health state for the entire system
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCacheState {
    /// Whether the server is running
    pub server_running: bool,
    /// Server host (if running)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_host: Option<String>,
    /// Server port (if running)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_port: Option<u16>,
    /// Why the server failed to start (for example, its port is in use)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_error: Option<String>,
    /// Provider health states (keyed by provider name)
    pub providers: HashMap<String, ItemHealth>,
    /// MCP server health states (keyed by server ID)
    pub mcp_servers: HashMap<String, ItemHealth>,
    /// Last time a full refresh was performed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<DateTime<Utc>>,
    /// Calculated aggregate status
    pub aggregate_status: AggregateHealthStatus,
}

impl Default for HealthCacheState {
    fn default() -> Self {
        Self {
            server_running: false,
            server_host: None,
            server_port: None,
            server_error: None,
            providers: HashMap::new(),
            mcp_servers: HashMap::new(),
            last_refresh: None,
            aggregate_status: AggregateHealthStatus::Red,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum HealthTarget {
    Provider(String),
    McpServer(String),
}

// Shared by the scheduler and explicit refreshes. The lock covers the probe
// and publication so an older check cannot finish after a credential refresh.
#[derive(Default)]
pub struct HealthProbeState {
    pub last_finished: Option<tokio::time::Instant>,
    pub consecutive_failures: u32,
}

type HealthProbeSlots =
    parking_lot::Mutex<HashMap<HealthTarget, Arc<tokio::sync::Mutex<HealthProbeState>>>>;

/// Manager for centralized health caching
pub struct HealthCacheManager {
    /// Cached health state
    cache: Arc<RwLock<HealthCacheState>>,
    /// Tauri app handle for emitting events (set after app initialization)
    app_handle: Arc<RwLock<Option<AppHandle>>>,
    /// Tracks when each provider was last marked unhealthy (for debounce)
    last_marked_unhealthy: Arc<RwLock<HashMap<String, Instant>>>,
    /// Notifier for recovery task - signaled when a provider is marked unhealthy
    recovery_notify: Arc<Notify>,
    probes: Arc<HealthProbeSlots>,
    /// Runtime flag for periodic health checks (toggled without restart)
    periodic_enabled: Arc<AtomicBool>,
}

impl HealthCacheManager {
    /// Create a new health cache manager
    pub fn new() -> Self {
        Self {
            cache: Arc::new(RwLock::new(HealthCacheState::default())),
            app_handle: Arc::new(RwLock::new(None)),
            last_marked_unhealthy: Arc::new(RwLock::new(HashMap::new())),
            recovery_notify: Arc::new(Notify::new()),
            probes: Arc::default(),
            periodic_enabled: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Set the Tauri app handle for event emission
    pub fn set_app_handle(&self, handle: AppHandle) {
        *self.app_handle.write() = Some(handle);
    }

    /// Get the current cached health state
    pub fn get(&self) -> HealthCacheState {
        self.cache.read().clone()
    }

    /// Get the aggregate health status
    pub fn aggregate_status(&self) -> AggregateHealthStatus {
        self.cache.read().aggregate_status
    }

    /// Update server status
    pub fn update_server_status(&self, running: bool, host: Option<String>, port: Option<u16>) {
        {
            let mut cache = self.cache.write();
            cache.server_running = running;
            cache.server_host = host.clone();
            cache.server_port = port;
            cache.server_error = None;
            self.recalculate_aggregate_status(&mut cache);
        }
        self.emit_status_changed();
        info!(
            "Health cache updated: server_running={}, host={:?}, port={:?}",
            running, host, port
        );
    }

    /// Record that the server could not start on `host:port`
    pub fn update_server_start_failed(&self, host: String, port: u16, error: String) {
        {
            let mut cache = self.cache.write();
            cache.server_running = false;
            cache.server_host = Some(host);
            cache.server_port = Some(port);
            cache.server_error = Some(error);
            self.recalculate_aggregate_status(&mut cache);
        }
        self.emit_status_changed();
    }

    /// Update provider health
    pub fn update_provider(&self, name: &str, health: ItemHealth) {
        {
            let mut cache = self.cache.write();
            cache.providers.insert(name.to_string(), health.clone());
            self.recalculate_aggregate_status(&mut cache);
        }
        self.emit_status_changed();
        debug!(
            "Health cache updated: provider={}, status={:?}",
            name, health.status
        );
    }

    /// Update MCP server health
    pub fn update_mcp_server(&self, id: &str, health: ItemHealth) {
        {
            let mut cache = self.cache.write();
            cache.mcp_servers.insert(id.to_string(), health.clone());
            self.recalculate_aggregate_status(&mut cache);
        }
        self.emit_status_changed();
        debug!(
            "Health cache updated: mcp_server={}, status={:?}",
            id, health.status
        );
    }

    /// Initialize providers with pending status
    pub fn init_providers(&self, names: Vec<String>) {
        let mut cache = self.cache.write();
        for name in names {
            cache
                .providers
                .insert(name.clone(), ItemHealth::pending(name));
        }
        self.recalculate_aggregate_status(&mut cache);
        debug!(
            "Health cache initialized {} providers",
            cache.providers.len()
        );
    }

    /// Initialize MCP servers with pending status
    pub fn init_mcp_servers(&self, configs: Vec<(String, String)>) {
        let mut cache = self.cache.write();
        for (id, name) in configs {
            cache
                .mcp_servers
                .insert(id.clone(), ItemHealth::pending(name));
        }
        self.recalculate_aggregate_status(&mut cache);
        debug!(
            "Health cache initialized {} MCP servers",
            cache.mcp_servers.len()
        );
    }

    /// Remove a provider from the cache
    pub fn remove_provider(&self, name: &str) {
        {
            let mut cache = self.cache.write();
            cache.providers.remove(name);
            self.recalculate_aggregate_status(&mut cache);
        }
        self.probes
            .lock()
            .remove(&HealthTarget::Provider(name.to_owned()));
        self.emit_status_changed();
    }

    /// Remove an MCP server from the cache
    pub fn remove_mcp_server(&self, id: &str) {
        {
            let mut cache = self.cache.write();
            cache.mcp_servers.remove(id);
            self.recalculate_aggregate_status(&mut cache);
        }
        self.probes
            .lock()
            .remove(&HealthTarget::McpServer(id.to_owned()));
        self.emit_status_changed();
    }

    /// Report a provider failure from a request (debounced).
    ///
    /// Marks the provider as unhealthy and notifies the recovery task.
    /// Debounced: if the same provider was marked unhealthy within `cooldown`,
    /// the update is skipped to avoid flooding events.
    ///
    /// Returns true if the health was actually updated (not debounced).
    pub fn report_provider_failure(&self, name: &str, error: String, cooldown: Duration) -> bool {
        let now = Instant::now();
        {
            let last_marked = self.last_marked_unhealthy.read();
            if let Some(last) = last_marked.get(name) {
                if now.duration_since(*last) < cooldown {
                    return false; // Debounced
                }
            }
        }
        // Acquire write lock and double-check
        {
            let mut last_marked = self.last_marked_unhealthy.write();
            if let Some(last) = last_marked.get(name) {
                if now.duration_since(*last) < cooldown {
                    return false;
                }
            }
            last_marked.insert(name.to_string(), now);
        }
        self.update_provider(name, ItemHealth::unhealthy(name.to_string(), error));
        self.recovery_notify.notify_one();
        true
    }

    /// Get the recovery notifier (for the recovery background task)
    pub fn recovery_notify(&self) -> Arc<Notify> {
        self.recovery_notify.clone()
    }

    /// Set whether periodic health checks are enabled at runtime
    pub fn set_periodic_enabled(&self, enabled: bool) {
        self.periodic_enabled.store(enabled, Ordering::Relaxed);
        info!(
            "Periodic health checks {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }

    /// Get the periodic_enabled flag (for the periodic background task)
    pub fn periodic_enabled_flag(&self) -> Arc<AtomicBool> {
        self.periodic_enabled.clone()
    }

    pub fn probe_state(&self, target: &HealthTarget) -> Arc<tokio::sync::Mutex<HealthProbeState>> {
        self.probes
            .lock()
            .entry(target.clone())
            .or_default()
            .clone()
    }

    pub fn item_health(&self, target: &HealthTarget) -> Option<ItemHealth> {
        let state = self.cache.read();
        match target {
            HealthTarget::Provider(name) => state.providers.get(name),
            HealthTarget::McpServer(id) => state.mcp_servers.get(id),
        }
        .cloned()
    }

    /// Mark the time of a full refresh
    pub fn mark_refresh(&self) {
        let mut cache = self.cache.write();
        cache.last_refresh = Some(Utc::now());
    }

    /// Recalculate the aggregate status based on current state
    fn recalculate_aggregate_status(&self, cache: &mut HealthCacheState) {
        // If server is not running, always red
        if !cache.server_running {
            cache.aggregate_status = AggregateHealthStatus::Red;
            return;
        }

        let mut has_issues = false;

        // Check providers (only count non-pending/non-disabled items)
        for health in cache.providers.values() {
            match health.status {
                ItemHealthStatus::Unhealthy => {
                    has_issues = true;
                }
                ItemHealthStatus::Degraded => {
                    has_issues = true;
                }
                ItemHealthStatus::Healthy
                | ItemHealthStatus::Ready
                | ItemHealthStatus::Pending
                | ItemHealthStatus::Disabled => {
                    // OK, not yet checked, or disabled (skip)
                }
            }
        }

        // Check MCP servers (only count non-pending/non-disabled items)
        for health in cache.mcp_servers.values() {
            match health.status {
                ItemHealthStatus::Unhealthy => {
                    has_issues = true;
                }
                ItemHealthStatus::Degraded => {
                    has_issues = true;
                }
                ItemHealthStatus::Healthy
                | ItemHealthStatus::Ready
                | ItemHealthStatus::Pending
                | ItemHealthStatus::Disabled => {
                    // OK, not yet checked, or disabled (skip)
                }
            }
        }

        cache.aggregate_status = if has_issues {
            AggregateHealthStatus::Yellow
        } else {
            AggregateHealthStatus::Green
        };
    }

    /// Emit health-status-changed event to frontend
    fn emit_status_changed(&self) {
        if let Some(handle) = self.app_handle.read().as_ref() {
            let state = self.cache.read().clone();
            if let Err(e) = handle.emit("health-status-changed", &state) {
                tracing::error!("Failed to emit health-status-changed event: {}", e);
            }
        }
    }
}

impl Default for HealthCacheManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for HealthCacheManager {
    fn clone(&self) -> Self {
        Self {
            cache: self.cache.clone(),
            app_handle: self.app_handle.clone(),
            last_marked_unhealthy: self.last_marked_unhealthy.clone(),
            recovery_notify: self.recovery_notify.clone(),
            probes: self.probes.clone(),
            periodic_enabled: self.periodic_enabled.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_aggregate_status_server_down() {
        let manager = HealthCacheManager::new();
        manager.update_server_status(false, None, None);
        assert_eq!(manager.aggregate_status(), AggregateHealthStatus::Red);
    }

    #[test]
    fn start_failure_is_recorded_until_the_server_runs() {
        let manager = HealthCacheManager::new();
        manager.update_server_start_failed(
            "127.0.0.1".to_string(),
            3625,
            "Port 3625 on 127.0.0.1 is already in use".to_string(),
        );
        let state = manager.get();
        assert!(!state.server_running);
        assert_eq!(state.server_port, Some(3625));
        assert_eq!(
            state.server_error.as_deref(),
            Some("Port 3625 on 127.0.0.1 is already in use")
        );
        assert_eq!(manager.aggregate_status(), AggregateHealthStatus::Red);

        manager.update_server_status(true, Some("127.0.0.1".to_string()), Some(3626));
        let state = manager.get();
        assert!(state.server_running);
        assert_eq!(state.server_port, Some(3626));
        assert_eq!(state.server_error, None);
    }

    #[test]
    fn test_aggregate_status_all_healthy() {
        let manager = HealthCacheManager::new();
        manager.update_server_status(true, Some("127.0.0.1".to_string()), Some(3625));
        manager.update_provider(
            "openai",
            ItemHealth::healthy("openai".to_string(), Some(100)),
        );
        manager.update_provider(
            "anthropic",
            ItemHealth::healthy("anthropic".to_string(), Some(150)),
        );
        assert_eq!(manager.aggregate_status(), AggregateHealthStatus::Green);
    }

    #[test]
    fn test_aggregate_status_provider_unhealthy() {
        let manager = HealthCacheManager::new();
        manager.update_server_status(true, Some("127.0.0.1".to_string()), Some(3625));
        manager.update_provider(
            "openai",
            ItemHealth::healthy("openai".to_string(), Some(100)),
        );
        manager.update_provider(
            "anthropic",
            ItemHealth::unhealthy("anthropic".to_string(), "Connection refused".to_string()),
        );
        assert_eq!(manager.aggregate_status(), AggregateHealthStatus::Yellow);
    }

    #[test]
    fn test_aggregate_status_mcp_degraded() {
        let manager = HealthCacheManager::new();
        manager.update_server_status(true, Some("127.0.0.1".to_string()), Some(3625));
        manager.update_mcp_server(
            "fs-server",
            ItemHealth::degraded(
                "fs-server".to_string(),
                Some(3000),
                "High latency".to_string(),
            ),
        );
        assert_eq!(manager.aggregate_status(), AggregateHealthStatus::Yellow);
    }

    #[test]
    fn test_init_providers() {
        let manager = HealthCacheManager::new();
        manager.init_providers(vec!["openai".to_string(), "anthropic".to_string()]);
        let state = manager.get();
        assert_eq!(state.providers.len(), 2);
        assert_eq!(
            state.providers.get("openai").unwrap().status,
            ItemHealthStatus::Pending
        );
    }

    #[test]
    fn test_init_mcp_servers() {
        let manager = HealthCacheManager::new();
        manager.init_mcp_servers(vec![
            ("id1".to_string(), "Server 1".to_string()),
            ("id2".to_string(), "Server 2".to_string()),
        ]);
        let state = manager.get();
        assert_eq!(state.mcp_servers.len(), 2);
        assert_eq!(state.mcp_servers.get("id1").unwrap().name, "Server 1");
    }

    #[test]
    fn test_remove_provider() {
        let manager = HealthCacheManager::new();
        manager.update_server_status(true, Some("127.0.0.1".to_string()), Some(3625));
        manager.update_provider(
            "openai",
            ItemHealth::healthy("openai".to_string(), Some(100)),
        );
        assert_eq!(manager.get().providers.len(), 1);
        manager.remove_provider("openai");
        assert_eq!(manager.get().providers.len(), 0);
    }

    #[test]
    fn test_disabled_does_not_affect_aggregate() {
        let manager = HealthCacheManager::new();
        manager.update_server_status(true, Some("127.0.0.1".to_string()), Some(3625));

        // Add a disabled provider - should not affect aggregate status
        manager.update_provider(
            "disabled_provider",
            ItemHealth::disabled("disabled_provider".to_string()),
        );

        // Add a disabled MCP server - should not affect aggregate status
        manager.update_mcp_server(
            "disabled_mcp",
            ItemHealth::disabled("disabled_mcp".to_string()),
        );

        // Status should be green (disabled items don't count as issues)
        assert_eq!(manager.aggregate_status(), AggregateHealthStatus::Green);

        // Verify disabled status is correctly stored
        let state = manager.get();
        assert_eq!(
            state.providers.get("disabled_provider").unwrap().status,
            ItemHealthStatus::Disabled
        );
        assert_eq!(
            state.mcp_servers.get("disabled_mcp").unwrap().status,
            ItemHealthStatus::Disabled
        );
    }
}
