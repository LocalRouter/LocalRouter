//! Monitor-related Tauri commands
//!
//! Commands for real-time traffic inspection via the in-memory MonitorEventStore.
//! The store outlives server restarts, so these also work while it is stopped.

use crate::host::{AppHandle, State};
use chrono::{DateTime, Utc};
use lr_core_macros::command;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use lr_mcp::gateway::firewall::{InterceptRule, MonitorIntercept};
use lr_monitor::{MonitorEvent, MonitorEventFilter, MonitorEventListResponse, MonitorStats};
use lr_server::ServerManager;

fn monitor_store(
    server_manager: &ServerManager,
) -> Result<Arc<lr_monitor::MonitorEventStore>, String> {
    server_manager
        .monitor_store()
        .ok_or_else(|| "Server has not started".to_string())
}

/// How busy the gateway is, for who wants to restart this server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayActivity {
    /// When a client request last started or finished; the start of the
    /// server before the first one.
    pub last_request_at: DateTime<Utc>,
    pub pending_requests: usize,
}

#[command]
pub async fn get_gateway_activity(
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<GatewayActivity, String> {
    let store = monitor_store(&server_manager)?;
    Ok(GatewayActivity {
        last_request_at: store.last_request_at(),
        pending_requests: store.pending_requests(),
    })
}

/// Get paginated monitor events (summaries for list view).
#[command]
pub async fn get_monitor_events(
    offset: usize,
    limit: usize,
    filter: Option<MonitorEventFilter>,
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<MonitorEventListResponse, String> {
    Ok(monitor_store(&server_manager)?.list(offset, limit, filter.as_ref()))
}

/// Get full detail for a single monitor event.
#[command]
pub async fn get_monitor_event_detail(
    event_id: String,
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<Option<MonitorEvent>, String> {
    Ok(monitor_store(&server_manager)?.get(&event_id))
}

/// Reveal a retained redacted finding only through its captured client identity.
#[command]
pub async fn reveal_monitor_secret(
    event_id: String,
    finding_index: usize,
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<String, String> {
    use lr_types::secret_context::SecretContext;
    let event = monitor_store(&server_manager)?
        .get(&event_id)
        .ok_or("Event is no longer retained")?;
    let owner = event.client_id.ok_or("Event has no client identity")?;
    let lr_monitor::MonitorEventData::SecretScan {
        findings: Some(findings),
        ..
    } = event.data
    else {
        return Err("Event is not a retained secret scan".into());
    };
    let finding = findings
        .get(finding_index)
        .ok_or("Finding is not retained")?;
    if finding["redacted"] != true {
        return Err("Finding was not redacted".into());
    }
    let replacement = finding["replacement"]
        .as_str()
        .ok_or("Replacement was not retained")?;
    let vault = lr_secret_scanner::placeholders::Vault::find_client(
        lr_api_keys::keychain_trait::redacted_secret_storage(),
        &owner,
        lr_secret_scanner::placeholders::RETENTION_SECS,
    )
    .map_err(|e| e.to_string())?
    .ok_or("Secret mapping has expired or was removed")?;
    vault
        .restore_text(replacement, true)
        .map_err(|e| e.to_string())
}

/// Clear all monitor events.
#[command]
pub async fn clear_monitor_events(
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<(), String> {
    monitor_store(&server_manager)?.clear();
    Ok(())
}

/// Get monitor store statistics.
#[command]
pub async fn get_monitor_stats(
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<MonitorStats, String> {
    Ok(monitor_store(&server_manager)?.stats())
}

/// Update the maximum event capacity.
#[command]
pub async fn set_monitor_max_capacity(
    capacity: usize,
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<(), String> {
    monitor_store(&server_manager)?.set_max_capacity(capacity);
    Ok(())
}

/// Told to all UIs when an intercept rule starts or stops.
pub const INTERCEPT_CHANGED: &str = "monitor-intercept-changed";

/// The active monitor intercept rule, whoever set it.
#[command]
pub async fn get_monitor_intercept_rule(
    server_manager: State<'_, Arc<ServerManager>>,
) -> Result<Option<MonitorIntercept>, String> {
    Ok(server_manager
        .get_state()
        .and_then(|state| state.mcp_gateway.firewall_manager.active_intercept()))
}

/// Set or clear the monitor intercept rule.
///
/// When active, matching requests will force a firewall popup regardless of permissions.
/// Pass no `rule` to clear (disable interception): whatever rule is active, or
/// only the one with `rule_id`. Returns the id of the rule it set.
#[command]
pub async fn set_monitor_intercept_rule(
    rule: Option<InterceptRule>,
    rule_id: Option<String>,
    server_manager: State<'_, Arc<ServerManager>>,
    app: AppHandle,
) -> Result<Option<String>, String> {
    let app_state = server_manager
        .get_state()
        .ok_or_else(|| "Server is not running".to_string())?;

    let firewall = &app_state.mcp_gateway.firewall_manager;
    let id = match (rule, rule_id) {
        (None, Some(id)) => {
            firewall.clear_intercept_rule(&id);
            None
        }
        (rule, _) => firewall.set_intercept_rule(rule),
    };
    let _ = app.emit(INTERCEPT_CHANGED, ());
    Ok(id)
}
