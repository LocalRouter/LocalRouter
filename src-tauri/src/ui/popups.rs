//! Windows that ask the user to approve something.

use std::collections::BTreeSet;
use std::sync::Arc;

use lr_core::control::approvals::{ApprovalClosed, ApprovalKind, ApprovalRequest};
use parking_lot::Mutex;
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewUrl, WebviewWindowBuilder};
use tracing::{debug, error, info};

use super::popup_activation;
use crate::backend::{Backend, Origin};

const PREFIXES: [(ApprovalKind, &str); 3] = [
    (ApprovalKind::Firewall, "firewall-approval-"),
    (ApprovalKind::Sampling, "sampling-approval-"),
    (ApprovalKind::Elicitation, "elicitation-form-"),
];

/// Labels of the popups for requests of the built-in server.
static OF_BUILTIN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Labels of the popups the user closed while their request was waiting. They
/// are only hidden, so that the tray can bring them back.
static HIDDEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Which server the window `label` asks for.
pub fn origin(label: &str) -> Origin {
    if OF_BUILTIN.lock().contains(label) {
        Origin::Builtin
    } else {
        Origin::Connection
    }
}

fn remember(label: &str, origin: Origin) {
    let mut labels = OF_BUILTIN.lock();
    match origin {
        Origin::Builtin => labels.insert(label.to_string()),
        Origin::Connection => labels.remove(label),
    };
}

/// The window `label` is gone.
pub fn forget(label: &str) {
    remember(label, Origin::Connection);
    HIDDEN.lock().remove(label);
}

/// The window `label` was hidden instead of closed.
pub fn hidden(label: &str) {
    if popup_activation::is_approval(label) {
        HIDDEN.lock().insert(label.to_string());
    }
}

/// The window `label` is shown.
pub fn presented(label: &str) {
    HIDDEN.lock().remove(label);
}

fn is_hidden(label: &str) -> bool {
    HIDDEN.lock().contains(label)
}

fn label(kind: ApprovalKind, request_id: &str) -> String {
    let prefix = PREFIXES
        .iter()
        .find_map(|(of, prefix)| (*of == kind).then_some(*prefix));
    format!("{}{request_id}", prefix.unwrap_or_default())
}

fn request_of(label: &str) -> Option<ApprovalClosed> {
    PREFIXES.iter().find_map(|(kind, prefix)| {
        Some(ApprovalClosed {
            kind: *kind,
            request_id: label.strip_prefix(prefix)?.to_string(),
        })
    })
}

/// The requests from `of` that popups are open for.
pub fn shown(app: &AppHandle, of: Origin) -> Vec<ApprovalClosed> {
    let windows = app.webview_windows();
    windows
        .keys()
        .filter(|label| origin(label) == of)
        .filter_map(|label| request_of(label))
        .collect()
}

/// Open the popup for `request`, unless it is open. It shows itself once its
/// details are loaded (see [`popup_activation::show`]).
pub fn open(app: &AppHandle, request: &ApprovalRequest, origin: Origin) {
    let label = label(request.kind, &request.request_id);
    if app.get_webview_window(&label).is_some() {
        debug!("Popup {label} is already open");
        return;
    }
    let (title, height, resizable) = match request.kind {
        ApprovalKind::Firewall if request.notify_only => ("Secret Scan", 320.0, false),
        ApprovalKind::Firewall => ("Approval Required", 320.0, false),
        ApprovalKind::Sampling => ("Sampling Approval", 320.0, false),
        ApprovalKind::Elicitation => ("Input Required", 420.0, true),
    };
    let controlled = app.state::<Arc<Backend>>().origin() == origin;
    let title = if controlled {
        title.to_string()
    } else {
        format!("{title} - Built-in server")
    };
    remember(&label, origin);
    let app = app.clone();
    // Events arrive on threads that must not wait for a window.
    tauri::async_runtime::spawn(async move {
        info!("Opening {label}");
        let window = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App("index.html".into()))
            .title(title)
            .inner_size(400.0, height)
            .center()
            .visible(false)
            .focused(false)
            .resizable(resizable)
            .decorations(true)
            .always_on_top(true)
            .build();
        if let Err(e) = window {
            error!("Failed to open {label}: {e}");
            forget(&label);
        }
    });
}

/// Bring a firewall popup back up, or open it again.
pub fn present_firewall(app: &AppHandle, request_id: &str, origin: Origin) {
    match app.get_webview_window(&label(ApprovalKind::Firewall, request_id)) {
        Some(window) => {
            if let Err(e) = popup_activation::present(window) {
                error!("Failed to show approval {request_id}: {e}");
            }
        }
        None => open(
            app,
            &ApprovalRequest {
                kind: ApprovalKind::Firewall,
                request_id: request_id.to_string(),
                notify_only: false,
            },
            origin,
        ),
    }
}

/// Close the popup of a request that was answered, here or in another UI.
pub fn close(app: &AppHandle, closed: &ApprovalClosed) {
    close_window(app, &label(closed.kind, &closed.request_id));
}

/// A firewall request ended without an answer. Its popup stays, for
/// information, until dismissed. One the user already closed goes away.
pub fn ended(app: &AppHandle, request_id: &str) {
    let label = label(ApprovalKind::Firewall, request_id);
    if !is_hidden(&label) {
        return;
    }
    if let Some(window) = app.get_webview_window(&label) {
        if let Err(e) = window.destroy() {
            debug!("Popup {label} was already closing: {e}");
        }
    }
}

/// Close every popup of a server the app has left, or that stops.
pub fn close_all(app: &AppHandle, of: Origin) {
    for label in app.webview_windows().into_keys() {
        if popup_activation::is_approval(&label) && origin(&label) == of {
            close_window(app, &label);
        }
    }
}

/// Pass an event of the built-in server on to its popups alone.
pub fn tell_builtin(app: &AppHandle, event: &str, payload: &str) {
    for label in app.webview_windows().into_keys() {
        if origin(&label) == Origin::Builtin {
            let target = EventTarget::webview_window(&label);
            if let Err(e) = app.emit_str_to(target, event, payload.to_string()) {
                debug!("Failed to emit {event} to {label}: {e}");
            }
        }
    }
}

fn close_window(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    // `close` only hides it, but hands the focus back; `destroy` frees it.
    if let Err(e) = window.close().and_then(|()| window.destroy()) {
        debug!("Popup {label} was already closing: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_those_of_approval_windows() {
        for kind in [
            ApprovalKind::Firewall,
            ApprovalKind::Sampling,
            ApprovalKind::Elicitation,
        ] {
            let label = label(kind, "a-1");
            assert!(popup_activation::is_approval(&label));
            let request_id = "a-1".to_string();
            assert_eq!(
                request_of(&label),
                Some(ApprovalClosed { kind, request_id })
            );
        }
        assert_eq!(request_of("main"), None);
    }

    #[test]
    fn popups_ask_the_server_they_were_opened_for() {
        let (builtin, other) = ("firewall-approval-b", "firewall-approval-o");
        remember(builtin, Origin::Builtin);
        remember(other, Origin::Connection);
        assert_eq!(origin(builtin), Origin::Builtin);
        assert_eq!(origin(other), Origin::Connection);
        assert_eq!(origin("main"), Origin::Connection);
        forget(builtin);
        assert_eq!(origin(builtin), Origin::Connection);
    }

    #[test]
    fn only_popups_the_user_closed_are_remembered_as_hidden() {
        let label = "firewall-approval-h";
        assert!(!is_hidden(label));
        hidden(label);
        assert!(is_hidden(label));
        presented(label);
        assert!(!is_hidden(label), "the tray brought it back");
        hidden(label);
        forget(label);
        assert!(!is_hidden(label));
        hidden("main");
        assert!(!is_hidden("main"));
    }
}
