//! Windows that ask the user to approve something.

use lr_core::control::approvals::{ApprovalClosed, ApprovalKind, ApprovalRequest};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tracing::{debug, error, info};

use super::popup_activation;

const PREFIXES: [(ApprovalKind, &str); 3] = [
    (ApprovalKind::Firewall, "firewall-approval-"),
    (ApprovalKind::Sampling, "sampling-approval-"),
    (ApprovalKind::Elicitation, "elicitation-form-"),
];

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

/// The requests popups are open for.
pub fn shown(app: &AppHandle) -> Vec<ApprovalClosed> {
    let windows = app.webview_windows();
    windows
        .keys()
        .filter_map(|label| request_of(label))
        .collect()
}

/// Open the popup for `request`, unless it is open. It shows itself once its
/// details are loaded (see [`popup_activation::show`]).
pub fn open(app: &AppHandle, request: &ApprovalRequest) {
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
        }
    });
}

/// Bring a firewall popup back up, or open it again.
pub fn present_firewall(app: &AppHandle, request_id: &str) {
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
        ),
    }
}

/// Close the popup of a request that was answered, here or in another UI.
pub fn close(app: &AppHandle, closed: &ApprovalClosed) {
    close_window(app, &label(closed.kind, &closed.request_id));
}

/// Close every popup: they belong to a server the app has left.
pub fn close_all(app: &AppHandle) {
    for label in app.webview_windows().into_keys() {
        if popup_activation::is_approval(&label) {
            close_window(app, &label);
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
}
