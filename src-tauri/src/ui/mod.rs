//! The app's own part of the UI: windows, tray and the commands only it can
//! answer. Everything about the server is behind [`crate::backend`].

use std::sync::Arc;

use tauri::ipc::{Invoke, InvokeBody, Response};
use tauri::Manager;

use crate::backend::Backend;

pub mod commands;
#[cfg(desktop)]
pub mod popup_activation;
#[cfg(desktop)]
pub mod popups;
#[cfg(mobile)]
#[path = "phone/popups.rs"]
pub mod popups;
#[cfg(desktop)]
pub mod tray;
#[cfg(mobile)]
#[path = "phone/tray.rs"]
pub mod tray;
#[cfg(desktop)]
pub mod tray_menu_keeper;
#[cfg(desktop)]
pub mod tray_support;

/// Answers the frontend: commands about this app here, all others on the
/// server it controls.
pub fn invoke_handler() -> impl Fn(Invoke) -> bool + Send + Sync + 'static {
    let host = commands::handler();
    move |invoke| {
        if commands::NAMES.contains(&invoke.message.command()) {
            return host(invoke);
        }
        let Invoke {
            message, resolver, ..
        } = invoke;
        let command = message.command().to_string();
        let InvokeBody::Json(args) = message.payload().clone() else {
            resolver.reject("Command arguments must be JSON");
            return true;
        };
        let label = message.webview_ref().label().to_string();
        let app = message.webview_ref().app_handle().clone();
        tauri::async_runtime::spawn(async move {
            let backend = app.state::<Arc<Backend>>().inner().clone();
            match backend.invoke_from(&label, &command, args).await {
                Ok(json) => resolver.resolve(Response::new(json)),
                Err(error) => resolver.reject(error),
            }
        });
        true
    }
}
