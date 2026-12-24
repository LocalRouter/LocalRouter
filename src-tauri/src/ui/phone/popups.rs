//! Phones have one window, so its page shows approvals (`src/components/approvals/PhoneApprovals.tsx`).
//! Stands in for `ui::popups`. They are those of the server the app controls,
//! so where one comes from makes no difference.

use lr_core::control::approvals::{
    ApprovalClosed, ApprovalRequest, APPROVAL_CLOSED, APPROVAL_REQUESTED,
};
use parking_lot::Mutex;
use tauri::{AppHandle, Emitter};
use tauri_plugin_notification::NotificationExt;
use tracing::warn;

use crate::backend::Origin;

/// Requests the page was told about and that have not ended.
static SHOWN: Mutex<Vec<ApprovalClosed>> = Mutex::new(Vec::new());

pub fn origin(_label: &str) -> Origin {
    Origin::Connection
}

pub fn shown(_app: &AppHandle, _of: Origin) -> Vec<ApprovalClosed> {
    SHOWN.lock().clone()
}

/// Show `request`, also outside the app while that is not on screen.
pub fn open(app: &AppHandle, request: &ApprovalRequest, _origin: Origin) {
    let entry = ApprovalClosed {
        kind: request.kind,
        request_id: request.request_id.clone(),
    };
    let new = {
        let mut shown = SHOWN.lock();
        let new = !shown.contains(&entry);
        if new {
            shown.push(entry);
        }
        new
    };
    // Again for a page that loaded meanwhile; it ignores what it shows.
    tell(app, APPROVAL_REQUESTED, request.clone());
    if new && !crate::mobile::is_on_screen() {
        let (title, body) = if request.notify_only {
            ("Secret found in a request", "Open LocalRouter for details.")
        } else {
            ("Approval needed", "A request waits for your answer.")
        };
        let notification = app.notification().builder().title(title).body(body);
        // Without the long text Android leaves the text out when it shows all
        // of the notification. The icon is in the Android project's resources.
        #[cfg(target_os = "android")]
        let notification = notification.large_body(body).icon("ic_server");
        if let Err(e) = notification.show() {
            warn!("The approval was not announced: {e}");
        }
    }
}

pub fn close(app: &AppHandle, closed: &ApprovalClosed) {
    SHOWN.lock().retain(|shown| shown != closed);
    tell(app, APPROVAL_CLOSED, closed.clone());
}

/// The page loads again when the server changes, which removes them there.
pub fn close_all(_app: &AppHandle, _of: Origin) {
    SHOWN.lock().clear();
}

pub fn tell_builtin(_app: &AppHandle, _event: &str, _payload: &str) {}

fn tell(app: &AppHandle, event: &str, payload: impl serde::Serialize + Clone) {
    if let Err(e) = app.emit(event, payload) {
        warn!("Failed to emit {event}: {e}");
    }
}
