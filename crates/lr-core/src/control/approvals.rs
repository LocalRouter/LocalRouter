//! Approvals that need a person: which popup a UI should open or close.
//!
//! Several UIs may be attached. Each opens the popup; the first answer
//! counts and closes it everywhere.

use std::sync::Arc;

use lr_core_macros::command;
use lr_mcp::protocol::JsonRpcNotification;
use lr_server::state::AppState;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use tracing::{error, info, warn};

use super::tray::{rebuild_tray_menu, TrayGraphManager};
use crate::host::{AppHandle, State};

/// Emitted with an [`ApprovalRequest`] when a popup should open.
pub const APPROVAL_REQUESTED: &str = "approval-requested";
/// Emitted with an [`ApprovalClosed`] when a popup has nothing left to ask.
pub const APPROVAL_CLOSED: &str = "approval-closed";
/// Emitted with the request id when a firewall request ended without an
/// answer. The popup stays, for information, until dismissed.
pub const FIREWALL_APPROVAL_ENDED: &str = "firewall-approval-ended";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    Firewall,
    Sampling,
    Elicitation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub kind: ApprovalKind,
    pub request_id: String,
    /// The request already went ahead; the popup only informs.
    pub notify_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalClosed {
    pub kind: ApprovalKind,
    pub request_id: String,
}

/// Ask every attached UI to show a popup.
pub fn request(app: &AppHandle, request: ApprovalRequest) {
    info!(
        "{:?} approval {} requested",
        request.kind, request.request_id
    );
    if request.kind == ApprovalKind::Firewall {
        firewall_changed(app);
    }
    if let Err(e) = app.emit(APPROVAL_REQUESTED, request) {
        error!("Failed to announce an approval request: {e}");
    }
}

/// Close the popup of an answered or withdrawn request in every UI.
pub fn closed(app: &AppHandle, kind: ApprovalKind, request_id: &str) {
    let request_id = request_id.to_string();
    if let Err(e) = app.emit(APPROVAL_CLOSED, ApprovalClosed { kind, request_id }) {
        error!("Failed to announce a closed approval: {e}");
    }
}

/// The tray menu lists pending firewall requests and its icon marks them.
fn firewall_changed(app: &AppHandle) {
    if let Err(e) = rebuild_tray_menu(app) {
        warn!("Failed to update the tray menu for an approval: {e}");
    }
    if let Some(manager) = app.try_state::<Arc<TrayGraphManager>>() {
        manager.notify_activity();
    }
}

/// Forward the gateway's approval notifications to the attached UIs.
pub(crate) fn forward_requests(app: &AppHandle, state: &AppState) {
    let mut notifications = state.mcp_notification_broadcast.subscribe();
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            match notifications.recv().await {
                Ok((channel, notification)) => forward(&app, &channel, &notification),
                Err(RecvError::Lagged(missed)) => {
                    warn!("Approval listener lagged, missed {missed} notifications");
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

fn forward(app: &AppHandle, channel: &str, notification: &JsonRpcNotification) {
    let kind = match channel {
        "_firewall" => ApprovalKind::Firewall,
        "_sampling_approval" => ApprovalKind::Sampling,
        "_elicitation" => ApprovalKind::Elicitation,
        _ => return,
    };
    let param = |name: &str| notification.params.as_ref()?.get(name);
    let Some(request_id) = param("request_id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.is_empty())
    else {
        warn!("{kind:?} approval notification is missing its request_id");
        return;
    };
    match notification.method.as_str() {
        // Unexpectedly invalidated approvals stay visible: the popup
        // becomes informational, keeping its context until dismissed.
        "firewall/approvalResolved" => {
            firewall_changed(app);
            if let Err(e) = app.emit(FIREWALL_APPROVAL_ENDED, request_id) {
                error!("Failed to announce a resolved approval: {e}");
            }
            return;
        }
        // Nothing that is worth reading about once it is answered.
        "firewall/approvalClosed" => {
            firewall_changed(app);
            closed(app, kind, request_id);
            return;
        }
        "sampling/approvalResolved" | "elicitation/resolved" => {
            closed(app, kind, request_id);
            return;
        }
        // Even an obsolete queued request opens: its popup explains that
        // the approval is no longer active instead of discarding it.
        "firewall/approvalRequired" | "sampling/approvalRequired" | "elicitation/requestInput" => {}
        _ => return,
    }
    request(
        app,
        ApprovalRequest {
            kind,
            request_id: request_id.to_string(),
            notify_only: param("is_notify_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
    );
}

/// Requests waiting for an answer, for a UI that just attached.
#[command]
pub async fn list_pending_approvals(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<ApprovalRequest>, String> {
    let firewall = state
        .mcp_gateway
        .firewall_manager
        .list_pending()
        .into_iter()
        .map(|pending| ApprovalRequest {
            kind: ApprovalKind::Firewall,
            request_id: pending.request_id,
            notify_only: pending.is_notify_only,
        });
    let other = |kind| {
        move |request_id| ApprovalRequest {
            kind,
            request_id,
            notify_only: false,
        }
    };
    let sampling = state.sampling_approval_manager.list_pending();
    let elicitation = state.mcp_gateway.get_elicitation_manager().list_pending();
    Ok(firewall
        .chain(sampling.into_iter().map(other(ApprovalKind::Sampling)))
        .chain(
            elicitation
                .into_iter()
                .map(other(ApprovalKind::Elicitation)),
        )
        .collect())
}

#[cfg(test)]
mod tests {
    use lr_events::RecordingSink;
    use serde_json::json;

    use super::*;
    use crate::control::tray::TRAY_MENU_CHANGED;

    #[tokio::test]
    async fn requests_open_popups_and_their_end_closes_them() {
        for (channel, asked, ended, kind) in [
            (
                "_sampling_approval",
                "sampling/approvalRequired",
                "sampling/approvalResolved",
                "sampling",
            ),
            (
                "_elicitation",
                "elicitation/requestInput",
                "elicitation/resolved",
                "elicitation",
            ),
        ] {
            let app = AppHandle::new(tokio::runtime::Handle::current());
            let sink = RecordingSink::new();
            app.attach_sink(sink.clone());
            let tell = |method: &str| {
                let notification = JsonRpcNotification {
                    jsonrpc: "2.0".into(),
                    method: method.into(),
                    params: Some(json!({ "request_id": "1" })),
                };
                forward(&app, channel, &notification);
            };

            tell(asked);
            assert_eq!(sink.named(APPROVAL_REQUESTED).len(), 1);
            assert!(sink.named(APPROVAL_CLOSED).is_empty());
            tell(ended);
            tell("something/else");
            assert_eq!(sink.named(APPROVAL_REQUESTED).len(), 1);
            let closed = sink.named(APPROVAL_CLOSED);
            assert_eq!(closed.len(), 1);
            assert_eq!(
                closed[0].payload(),
                json!({ "kind": kind, "request_id": "1" })
            );
        }
    }

    #[tokio::test]
    async fn an_ended_approval_leaves_the_tray_menu() {
        let app = AppHandle::new(tokio::runtime::Handle::current());
        let sink = RecordingSink::new();
        app.attach_sink(sink.clone());
        let ended = JsonRpcNotification {
            jsonrpc: "2.0".into(),
            method: "firewall/approvalResolved".into(),
            params: Some(json!({ "request_id": "r" })),
        };
        forward(&app, "_firewall", &ended);
        assert_eq!(sink.named(FIREWALL_APPROVAL_ENDED).len(), 1);
        assert_eq!(sink.named(TRAY_MENU_CHANGED).len(), 1);
        assert!(sink.named(APPROVAL_REQUESTED).is_empty());
    }
}
