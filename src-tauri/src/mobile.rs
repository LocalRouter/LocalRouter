//! The app on phones: one window, no tray, no updates of its own. `src-mobile`
//! has the native projects and calls [`run`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{Manager, RunEvent, WindowEvent};
use tracing::info;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use crate::backend::{Backend, ServerStore};
use crate::ui;

static ON_SCREEN: AtomicBool = AtomicBool::new(true);

/// Whether the user can see the app.
pub fn is_on_screen() -> bool {
    ON_SCREEN.load(Ordering::Relaxed)
}

/// Run the app. `context` has its configuration and frontend.
///
/// On Android the app's code has already set `HOME` and the other variables
/// (`Environment.kt`), as it does for the server's process.
pub fn run(context: tauri::Context) {
    #[cfg(target_os = "ios")]
    ios::prepare_environment(&context.config().identifier);
    tracing_subscriber::registry()
        .with(crate::log_filter())
        .with(crate::console_log())
        .init();
    let config_dir = lr_utils::paths::config_dir().expect("the app has a data folder");
    info!("Configuration directory: {}", config_dir.display());

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_shell::init());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(android::plugin());
    builder
        .setup(move |app| {
            let app = app.handle().clone();
            let backend = Backend::new(app.clone(), ServerStore::open(&config_dir));
            app.manage(backend.clone());
            tauri::async_runtime::spawn(async move {
                #[cfg(target_os = "android")]
                android::listen(&app, &backend);
                backend.start().await;
                #[cfg(target_os = "android")]
                watch_servers(&app);
            });
            Ok(())
        })
        .invoke_handler(ui::invoke_handler())
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| match event {
            RunEvent::WindowEvent {
                event: WindowEvent::Suspended,
                ..
            } => ON_SCREEN.store(false, Ordering::Relaxed),
            RunEvent::WindowEvent {
                event: WindowEvent::Resumed,
                ..
            } => {
                let was_away = !ON_SCREEN.swap(true, Ordering::Relaxed);
                if was_away {
                    let backend = app.state::<Arc<Backend>>().inner().clone();
                    tauri::async_runtime::spawn(async move { backend.returned().await });
                }
            }
            RunEvent::Exit => app.state::<Arc<Backend>>().shutdown(),
            _ => {}
        });
}

#[cfg(target_os = "android")]
pub use android::{hold_app, start_server, stop_server, watch_servers};

#[cfg(target_os = "android")]
mod android {
    use std::sync::Arc;

    use lr_core::control::approvals::ApprovalClosed;
    use serde::{Deserialize, Serialize};
    use tauri::ipc::{Channel, InvokeResponseBody};
    use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
    use tauri::{AppHandle, Manager, Wry};
    use tracing::{error, warn};

    use crate::backend::{phone, Backend};
    use crate::ui::popups;

    /// Its counterpart is `ServerPlugin.kt`.
    struct ServerControl(PluginHandle<Wry>);

    pub fn plugin() -> TauriPlugin<Wry> {
        Builder::new("server-control")
            .setup(|app, api| {
                let handle = api.register_android_plugin("ai.localrouter.app", "ServerPlugin")?;
                app.manage(ServerControl(handle));
                Ok(())
            })
            .build()
    }

    fn call(app: &AppHandle, command: &str) -> Result<(), String> {
        let control = app.state::<ServerControl>();
        control
            .0
            .run_mobile_plugin::<serde_json::Value>(command, ())
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// Start the service that runs the built-in server, unless it runs.
    pub fn start_server(app: &AppHandle) -> Result<(), String> {
        call(app, "start")
    }

    /// Stop the service that runs the built-in server, if it runs.
    pub fn stop_server(app: &AppHandle) -> Result<(), String> {
        call(app, "stop")
    }

    /// Have the service that shows notifications look at the list of servers.
    pub fn watch_servers(app: &AppHandle) {
        if let Err(e) = call(app, "watch") {
            warn!("No notifications about the servers: {e}");
        }
    }

    /// Have the system let the app run while the user is in the browser, for a
    /// sign-in that returns to it.
    pub fn hold_app(app: &AppHandle) {
        if let Err(e) = call(app, "hold") {
            warn!("The app may not notice the browser's return: {e}");
        }
    }

    /// What happens outside the app that concerns it.
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Outside {
        /// The user tapped a notification about this server.
        open: Option<String>,
        /// It was about this request.
        approval: Option<ApprovalClosed>,
        /// A server was turned off in a notification.
        changed: bool,
        /// The phone uses another network.
        network: bool,
    }

    #[derive(Serialize)]
    struct Listen {
        channel: Channel,
    }

    /// Hear of [`Outside`] from now on. A notification the app was started
    /// from decides which server it starts with.
    pub fn listen(app: &AppHandle, backend: &Arc<Backend>) {
        let listener = backend.clone();
        let channel = Channel::new(move |body| {
            let InvokeResponseBody::Json(json) = body else {
                return Ok(());
            };
            let outside: Outside = serde_json::from_str(&json)?;
            let backend = listener.clone();
            tauri::async_runtime::spawn(async move {
                if outside.network {
                    backend.renew();
                }
                if outside.changed {
                    backend.servers_changed_outside().await;
                }
                if let Some(id) = outside.open {
                    backend.open(&id, outside.approval).await;
                }
            });
            Ok(())
        });
        let control = app.state::<ServerControl>();
        let started: Result<Outside, _> =
            (control.0).run_mobile_plugin("listen", Listen { channel });
        match started {
            Ok(outside) => {
                if let Some(id) = outside.open {
                    phone::start_with(&backend.store, &id);
                }
                if let Some(approval) = outside.approval {
                    popups::tapped(app, approval);
                }
            }
            Err(e) => error!("The app will not hear from its notifications: {e}"),
        }
    }
}

#[cfg(target_os = "ios")]
mod ios {
    /// An app may not write to the folder that is its home by default.
    pub fn prepare_environment(identifier: &str) {
        let home = dirs_home()
            .join("Library/Application Support")
            .join(identifier);
        if let Err(e) = std::fs::create_dir_all(&home) {
            eprintln!("Cannot create {}: {e}", home.display());
        }
        std::env::set_var("HOME", home);
        std::env::set_var("LOCALROUTER_DEVICE_NAME", "iPhone");
    }

    fn dirs_home() -> std::path::PathBuf {
        std::env::var_os("HOME").unwrap_or_default().into()
    }
}
