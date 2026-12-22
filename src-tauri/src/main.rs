// Prevents additional console window on Windows in release
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;

use localrouter::backend::{Backend, ServerStore};
use localrouter::instance::{self, Claim};
use localrouter::{background, cli, ui, updater, utils};
use parking_lot::Mutex;
use tauri::ipc::{Invoke, InvokeBody, Response};
use tauri::Manager;
use tracing::{error, info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

// Not async: the built-in server owns a runtime of its own, and one runtime
// must not be started or stopped from inside another.
fn main() -> anyhow::Result<()> {
    // Parse CLI arguments
    let args = cli::Cli::parse_args();

    if args.server {
        for (name, value) in args.env.iter().filter_map(|set| set.split_once('=')) {
            std::env::set_var(name, value);
        }
        return background::run(context());
    }

    // Initialize logging (always to stderr for bridge mode)
    init_logging();

    // Branch based on mode
    if args.mcp_bridge {
        tokio::runtime::Runtime::new()?.block_on(lr_core::bridge::run(args.client_id, args.url))
    } else {
        // Start the login-shell PATH probe now so it runs alongside startup
        // instead of in front of the first MCP server or engine that needs it.
        lr_utils::binary::warm_shell_env();
        run_gui_mode()
    }
}

/// The app's configuration and frontend. In one place, because every use of
/// the macro embeds all of it.
fn context() -> tauri::Context {
    tauri::generate_context!()
}

/// Initialize logging to stderr
///
/// In bridge mode, stdout is reserved for JSON-RPC responses,
/// so all logging must go to stderr.
fn init_logging() {
    tracing_subscriber::registry()
        .with(localrouter::log_filter())
        .with(
            tracing_subscriber::fmt::layer().with_writer(std::io::stderr), // Always to stderr
        )
        .init();
}

/// Run the desktop application: window, tray, and the server they control.
fn run_gui_mode() -> anyhow::Result<()> {
    info!("Starting LocalRouter...");
    #[cfg(debug_assertions)]
    info!("Running in DEVELOPMENT mode");
    #[cfg(not(debug_assertions))]
    info!("Running in PRODUCTION mode");
    let config_dir = utils::paths::config_dir()?;
    info!("Configuration directory: {}", config_dir.display());
    let instance = match instance::claim(&config_dir) {
        Claim::Run(instance) => instance,
        Claim::HandedOver => {
            info!("LocalRouter is already running; its window is shown");
            return Ok(());
        }
    };
    let instance = Arc::new(Mutex::new(instance));
    let running = instance.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            info!("Tauri app initialized");
            let app = app.handle();
            let backend = Backend::new(app.clone(), ServerStore::open(&config_dir));
            app.manage(backend.clone());

            setup_tray(app)?;
            if let Some(instance) = running.lock().as_mut() {
                let app = app.clone();
                instance.on_opened_again(move || ui::tray::show_main_window(&app));
            }
            if utils::test_mode::is_test_mode() {
                configure_test_window(app);
            }

            // The window does not wait for the server: it shows that it is
            // starting, and commands are answered once it runs.
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                backend.start().await;
                sync_start_on_boot(&handle, &backend).await;
                let checked = backend.clone();
                tokio::spawn(async move { checked.repair_service().await });
                tokio::spawn(updater::start_update_timer(handle.clone(), backend.clone()));
                tokio::spawn(updater::start_auto_install_timer(handle, backend));
            });
            Ok(())
        })
        .invoke_handler(invoke_handler())
        .on_window_event(|window, event| {
            ui::popup_activation::on_window_event(window, event);
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                use ui::tray_support::{close_request_action, CloseRequestAction};

                let tray_present = ui::tray::tray_present(window.app_handle());
                match close_request_action(window.label(), tray_present) {
                    CloseRequestAction::Hide => {
                        // Keep running in the background; hide instead of closing.
                        api.prevent_close();
                        if let Err(e) = window.hide() {
                            error!("Failed to hide window: {}", e);
                        }
                        if tray_present {
                            info!("Window close intercepted - app minimized to system tray");
                        }
                    }
                    CloseRequestAction::Quit => {
                        // No tray to restore a hidden window from (or to quit
                        // from), so closing the main window quits the app.
                        // Exit explicitly: hidden popup windows would
                        // otherwise keep the process alive.
                        info!("Main window closed and no system tray - quitting");
                        window.app_handle().exit(0);
                    }
                }
            }
        })
        .build(context())
        .expect("error while building tauri application")
        .run(move |app, event| {
            if let tauri::RunEvent::Exit = event {
                // From here on, opening the app starts it.
                drop(instance.lock().take());
                // Stopping takes a moment. The user is done with the app.
                for window in app.webview_windows().into_values() {
                    let _ = window.hide();
                }
                app.state::<Arc<Backend>>().shutdown();
            }
        });

    Ok(())
}

/// Answers the frontend: commands about this app here, all others on the
/// server it controls.
fn invoke_handler() -> impl Fn(Invoke) -> bool + Send + Sync + 'static {
    let host = ui::commands::handler();
    move |invoke| {
        if ui::commands::NAMES.contains(&invoke.message.command()) {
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
        let app = message.webview_ref().app_handle().clone();
        tauri::async_runtime::spawn(async move {
            let backend = app.state::<Arc<Backend>>().inner().clone();
            match backend.invoke(&command, args).await {
                Ok(json) => resolver.resolve(Response::new(json)),
                Err(error) => resolver.reject(error),
            }
        });
        true
    }
}

/// Set up the system tray. On Linux the tray backend panics (aborting the
/// release build) when libayatana-appindicator3 cannot be loaded, so load it
/// first and run without a tray if it fails. Everything else that touches
/// the tray goes through `ui::tray::with_tray` and does nothing when it is
/// absent.
fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    if let Err(unavailable) = ui::tray_support::check_tray_backend() {
        warn!("{unavailable}");
        return Ok(());
    }
    let result = ui::tray::setup_tray(app);
    if cfg!(target_os = "linux") {
        if let Err(e) = result {
            error!(
                "Failed to initialize system tray (continuing without it; \
                 closing the main window quits the app): {e}"
            );
        }
        return Ok(());
    }
    result
}

/// Sync the OS launch-at-login state with the config setting (default on).
/// The OS state can drift (e.g. removed via macOS System Settings); the
/// config is the source of truth. Skipped in debug builds so `cargo tauri
/// dev` doesn't register the dev binary as a login item; the Settings toggle
/// still works manually for testing.
async fn sync_start_on_boot(app: &tauri::AppHandle, backend: &Backend) {
    use tauri_plugin_autostart::ManagerExt;

    if cfg!(debug_assertions) {
        return;
    }
    let want = match backend.settings().await {
        Ok(settings) => settings.get().start_on_boot,
        Err(e) => {
            warn!("Failed to read the start-on-boot setting: {e}");
            return;
        }
    };
    let autolaunch = app.autolaunch();
    let is = autolaunch.is_enabled().unwrap_or(false);
    if want && !is {
        if let Err(e) = autolaunch.enable() {
            warn!("Failed to enable start-on-boot: {}", e);
        } else {
            info!("Start-on-boot enabled (login item registered)");
        }
    } else if !want && is {
        if let Err(e) = autolaunch.disable() {
            warn!("Failed to disable start-on-boot: {}", e);
        }
    }
}

/// Keep the window of an automated test out of the way.
fn configure_test_window(app: &tauri::AppHandle) {
    info!("Running in TEST MODE - configuring window for testing");
    if let Some(window) = app.get_webview_window(ui::tray::MAIN_WINDOW) {
        // Add [TEST] to window title
        let _ = window.set_title("LocalRouter [TEST]");
        // Make window smaller (800x500)
        let _ = window.set_size(tauri::LogicalSize::new(800.0, 500.0));
        // Position in bottom-right corner
        if let Ok(Some(monitor)) = window.current_monitor() {
            let screen_size = monitor.size();
            let scale = monitor.scale_factor();
            // Position 50px from right and bottom edges
            let x = (screen_size.width as f64 / scale) - 800.0 - 50.0;
            let y = (screen_size.height as f64 / scale) - 500.0 - 50.0;
            let _ = window.set_position(tauri::LogicalPosition::new(x, y));
        }
        // Minimize the window so it doesn't take focus
        // User can restore it from taskbar/dock if needed
        let _ = window.minimize();
        info!("Test mode window configured: 800x500, bottom-right corner, minimized");
    }
}
