//! Phones have one window, so its page shows approvals (`src/components/approvals/PhoneApprovals.tsx`).
//! Stands in for `ui::popups`. They are those of the server the app controls,
//! so where one comes from makes no difference.

use lr_core::control::approvals::{
    ApprovalClosed, ApprovalRequest, APPROVAL_CLOSED, APPROVAL_REQUESTED,
};
use parking_lot::Mutex;
use tauri::{AppHandle, Emitter};
use tracing::warn;

use crate::backend::Origin;

/// Requests the page was told about and that have not ended.
static SHOWN: Mutex<Vec<ApprovalClosed>> = Mutex::new(Vec::new());

/// The request whose notification was tapped, until the page asks for it.
static TAPPED: Mutex<Option<ApprovalClosed>> = Mutex::new(None);

/// Bring `request` in front of the others, now or when the page loads.
pub fn tapped(app: &AppHandle, request: ApprovalClosed) {
    *TAPPED.lock() = Some(request);
    tell(app, "approval-tapped", ());
}

pub fn take_tapped() -> Option<ApprovalClosed> {
    TAPPED.lock().take()
}

pub fn origin(_label: &str) -> Origin {
    Origin::Connection
}

pub fn shown(_app: &AppHandle, _of: Origin) -> Vec<ApprovalClosed> {
    SHOWN.lock().clone()
}

/// Show `request`. On iOS also outside the app while that is not on screen.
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
    // On Android `crate::watch` tells about it, with buttons to answer.
    #[cfg(target_os = "ios")]
    if new && !crate::mobile::is_on_screen() {
        announce(app, request);
    }
    #[cfg(not(target_os = "ios"))]
    let _ = new;
}

#[cfg(target_os = "ios")]
fn announce(app: &AppHandle, request: &ApprovalRequest) {
    use tauri_plugin_notification::NotificationExt;

    let (title, body) = if request.notify_only {
        ("Secret found in a request", "Open LocalRouter for details.")
    } else {
        ("Approval needed", "A request waits for your answer.")
    };
    let notification = app.notification().builder().title(title).body(body);
    if let Err(e) = notification.show() {
        warn!("The approval was not announced: {e}");
    }
}

pub fn close(app: &AppHandle, closed: &ApprovalClosed) {
    SHOWN.lock().retain(|shown| shown != closed);
    tell(app, APPROVAL_CLOSED, closed.clone());
}

/// The page keeps it, for information, until dismissed.
pub fn ended(_app: &AppHandle, _request_id: &str) {}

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
