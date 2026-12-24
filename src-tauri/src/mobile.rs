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
            tauri::async_runtime::spawn(async move { backend.start().await });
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
pub use android::{resume_server, start_server};

#[cfg(target_os = "android")]
mod android {
    use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
    use tauri::{AppHandle, Manager, Wry};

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

    /// [`start_server`], unless the user stopped it.
    pub fn resume_server(app: &AppHandle) -> Result<(), String> {
        call(app, "resume")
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
