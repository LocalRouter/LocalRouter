//! Commands the desktop app answers itself: they concern its window, this
//! machine, or which server it controls. All others go to the server.

use std::path::Path;
use std::sync::Arc;

use lr_control::{Client, ClientError, Grant, Target};
use lr_core::control::approvals::ApprovalClosed;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

#[cfg(desktop)]
use super::popup_activation;
use super::tray;
use crate::backend::service::{running_local_server, BackgroundService};
use crate::backend::{Backend, ConnectionStatus, ServerEntry, ServerKind, SERVERS_CHANGED};

/// Registers the commands below, and lists their names.
macro_rules! host_commands {
    ($($name:ident),* $(,)?) => {
        pub const NAMES: &[&str] = &[$(stringify!($name)),*];

        pub fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
            tauri::generate_handler![$($name),*]
        }
    };
}

host_commands![
    list_servers,
    get_connection_status,
    test_server,
    add_server,
    update_server,
    remove_server,
    detect_local_server,
    add_local_server,
    switch_server,
    set_server_enabled,
    get_background_service,
    install_background_service,
    remove_background_service,
    restart_background_service,
    prepare_update,
    resume_after_failed_update,
    get_gateway_base_url,
    await_oauth_sign_in,
    set_start_on_boot,
    get_start_on_boot,
    open_link,
    open_path,
    reveal_path,
    open_logs_folder,
    open_memory_folder,
    open_client_memory_folder,
    copy_image_to_clipboard,
    copy_text_to_clipboard,
    get_update_config,
    update_update_config,
    get_install_source,
    mark_update_check_performed,
    skip_update_version,
    set_update_notification,
    show_approval_popup,
    take_tapped_approval,
];

// ---------------------------------------------------------------------------
// Servers
// ---------------------------------------------------------------------------

/// What [`test_server`] found. Empty while the certificate is not trusted:
/// the token is not sent to an unverified server.
#[derive(Debug, Default, Serialize)]
pub struct ServerProbe {
    pub name: String,
    pub version: String,
    pub os: String,
    pub compatible: bool,
    pub grants: Vec<Grant>,
    pub fingerprint: Option<String>,
    pub certificate_trusted: bool,
}

/// A server process of this user on this machine.
#[derive(Debug, Serialize)]
pub struct DetectedServer {
    pub url: String,
    pub version: String,
    pub pid: u32,
    pub added_id: Option<String>,
}

#[tauri::command]
pub fn list_servers(backend: State<'_, Arc<Backend>>) -> Vec<ServerEntry> {
    backend.store.list()
}

#[tauri::command]
pub fn get_connection_status(backend: State<'_, Arc<Backend>>) -> ConnectionStatus {
    backend.status()
}

/// Check an address and token before saving them. `id` names the entry being
/// edited, whose stored token is used without a new one.
#[tauri::command]
pub async fn test_server(
    url: String,
    token: Option<String>,
    fingerprint: Option<String>,
    id: Option<String>,
    backend: State<'_, Arc<Backend>>,
) -> Result<ServerProbe, String> {
    let token = match (token.filter(|token| !token.trim().is_empty()), id) {
        (Some(token), _) => token,
        (None, Some(id)) => backend.store.token(&id)?.unwrap_or_default(),
        (None, None) => String::new(),
    };
    probe_server(&Target {
        url,
        token,
        fingerprint,
    })
    .await
}

async fn probe_server(target: &Target) -> Result<ServerProbe, String> {
    let client = Client::new(target).map_err(|e| e.to_string())?;
    let result = client.info().await;
    let fingerprint = client.presented().map(|presented| presented.fingerprint);
    match result {
        Ok(info) => Ok(ServerProbe {
            name: info.name,
            version: info.version,
            os: info.os,
            compatible: true,
            grants: info.grants,
            fingerprint,
            certificate_trusted: true,
        }),
        Err(ClientError::UntrustedCertificate { fingerprint }) => Ok(ServerProbe {
            fingerprint: Some(fingerprint),
            ..ServerProbe::default()
        }),
        Err(ClientError::Incompatible { .. }) => Ok(ServerProbe {
            fingerprint,
            certificate_trusted: true,
            ..ServerProbe::default()
        }),
        Err(e) => Err(e.to_string()),
    }
}

fn servers_changed(app: &AppHandle) {
    if let Err(e) = app.emit(SERVERS_CHANGED, ()) {
        tracing::warn!("Failed to emit {SERVERS_CHANGED}: {e}");
    }
    tray::refresh_menu(app);
    #[cfg(target_os = "android")]
    crate::mobile::watch_servers(app);
}

/// The address and fingerprint as they are used, or why they cannot be.
fn normalized(
    url: String,
    fingerprint: Option<String>,
) -> Result<(String, Option<String>), String> {
    let client = Client::new(&Target {
        url,
        token: String::new(),
        fingerprint: fingerprint.clone(),
    })
    .map_err(|e| e.to_string())?;
    let fingerprint = fingerprint
        .as_deref()
        .and_then(lr_control::normalize_fingerprint);
    Ok((client.url().to_string(), fingerprint))
}

#[tauri::command]
pub async fn add_server(
    name: String,
    url: String,
    token: String,
    fingerprint: Option<String>,
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<ServerEntry, String> {
    if token.trim().is_empty() {
        return Err("The server needs an access token".into());
    }
    let (url, fingerprint) = normalized(url, fingerprint)?;
    let entry = backend.store.add_remote(&name, &url, &token, fingerprint)?;
    servers_changed(&app);
    Ok(entry)
}

/// Change a server. The one in use is connected to again.
#[tauri::command]
pub async fn update_server(
    id: String,
    name: String,
    url: String,
    token: Option<String>,
    fingerprint: Option<String>,
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<ServerEntry, String> {
    let known = backend.store.find(&id).ok_or("There is no such server")?;
    let (url, fingerprint) = if known.kind == ServerKind::Remote {
        normalized(url, fingerprint)?
    } else {
        (url, fingerprint)
    };
    let entry = backend
        .store
        .update(&id, &name, &url, token.as_deref(), fingerprint)?;
    servers_changed(&app);
    if entry.active {
        backend.reconnect().await;
    }
    Ok(entry)
}

/// Where the window reaches the gateway of a server elsewhere, without a
/// trailing slash. `None`: at the address in the server's configuration.
#[tauri::command]
pub async fn get_gateway_base_url(
    backend: State<'_, Arc<Backend>>,
) -> Result<Option<String>, String> {
    backend.gateway_url().await
}

/// Get ready for a browser sign-in before its page is opened. Returns false
/// if the user has to bring the address it ends at back to LocalRouter.
#[tauri::command]
pub async fn await_oauth_sign_in(
    auth_url: String,
    backend: State<'_, Arc<Backend>>,
) -> Result<bool, String> {
    Ok(backend.await_sign_in(&auth_url).await)
}

#[tauri::command]
pub async fn remove_server(
    id: String,
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    backend.store.remove(&id)?;
    servers_changed(&app);
    Ok(())
}

/// Look for a LocalRouter server that runs as its own process on this
/// machine, such as `localrouterd`.
#[tauri::command]
pub async fn detect_local_server(
    backend: State<'_, Arc<Backend>>,
) -> Result<Option<DetectedServer>, String> {
    // On a phone only the built-in server can be found, which is in the list.
    if cfg!(mobile) {
        return Ok(None);
    }
    let Some(endpoint) = running_local_server().await else {
        return Ok(None);
    };
    Ok(Some(DetectedServer {
        url: endpoint.url,
        version: endpoint.version,
        pid: endpoint.pid,
        added_id: backend.store.local().map(|entry| entry.id),
    }))
}

#[tauri::command]
pub async fn add_local_server(
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<ServerEntry, String> {
    let entry = backend.store.add_local("Server on this computer")?;
    servers_changed(&app);
    Ok(entry)
}

#[tauri::command]
pub async fn switch_server(id: String, backend: State<'_, Arc<Backend>>) -> Result<(), String> {
    backend.switch(&id).await
}

/// Turn a server on or off, on Android: the built-in one runs or not, and the
/// phone stays connected to another one or not.
#[tauri::command]
pub async fn set_server_enabled(
    id: String,
    enabled: bool,
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    let result = backend.set_enabled(&id, enabled).await;
    #[cfg(not(target_os = "android"))]
    let result = backend.store.set_enabled(&id, enabled);
    servers_changed(&app);
    result
}

/// The service that keeps the gateway running without this app.
#[tauri::command]
pub async fn get_background_service(
    backend: State<'_, Arc<Backend>>,
) -> Result<Option<BackgroundService>, String> {
    // A phone has none.
    if cfg!(mobile) {
        return Ok(None);
    }
    backend.background_service().await.map(Some)
}

/// Move the server of this computer into the background service.
#[tauri::command]
pub async fn install_background_service(
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    let result = backend.install_service().await;
    servers_changed(&app);
    result
}

/// Move the server of this computer back into this app.
#[tauri::command]
pub async fn remove_background_service(
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    let result = backend.remove_service().await;
    servers_changed(&app);
    result
}

#[tauri::command]
pub async fn restart_background_service(
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    let result = backend.restart_service().await;
    servers_changed(&app);
    result
}

/// Call this between downloading an update and installing it.
#[tauri::command]
pub async fn prepare_update(backend: State<'_, Arc<Backend>>) -> Result<(), String> {
    backend.prepare_update().await
}

/// Undo [`prepare_update`] when the installation failed.
#[tauri::command]
pub async fn resume_after_failed_update(backend: State<'_, Arc<Backend>>) -> Result<(), String> {
    backend.resume_after_failed_update().await;
    Ok(())
}

// ---------------------------------------------------------------------------
// This app and machine
// ---------------------------------------------------------------------------

#[cfg(mobile)]
const NOT_ON_A_PHONE: &str = "This is not possible on a phone";

/// Enable or disable launching LocalRouter at login.
///
/// Updates the OS launch mechanism (macOS LaunchAgent, Windows registry,
/// XDG autostart) and persists the setting to the config.
#[tauri::command]
pub async fn set_start_on_boot(
    enabled: bool,
    backend: State<'_, Arc<Backend>>,
    app: AppHandle,
) -> Result<(), String> {
    #[cfg(mobile)]
    {
        let _ = (enabled, backend, app);
        Err(NOT_ON_A_PHONE.into())
    }
    #[cfg(desktop)]
    set_autolaunch(enabled, &backend, &app).await
}

#[cfg(desktop)]
async fn set_autolaunch(enabled: bool, backend: &Backend, app: &AppHandle) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;

    let settings = backend.settings().await?;
    let autolaunch = app.autolaunch();
    if enabled {
        autolaunch
            .enable()
            .map_err(|e| format!("Failed to enable start-on-boot: {}", e))?;
    } else {
        autolaunch
            .disable()
            .map_err(|e| format!("Failed to disable start-on-boot: {}", e))?;
    }

    settings
        .update(|cfg| {
            cfg.start_on_boot = enabled;
        })
        .map_err(|e| e.to_string())?;
    settings.save().await.map_err(|e| e.to_string())?;

    tracing::info!("Start-on-boot set to {}", enabled);
    Ok(())
}

/// Whether LocalRouter launches automatically at login.
///
/// Reflects the config setting (source of truth); the OS launch mechanism
/// is kept in sync on startup and by `set_start_on_boot`.
#[tauri::command]
pub async fn get_start_on_boot(backend: State<'_, Arc<Backend>>) -> Result<bool, String> {
    Ok(backend.settings().await?.get().start_on_boot)
}

/// Paths come from the server. They mean nothing here unless it shares this
/// machine's files.
fn check_same_machine(backend: &Backend) -> Result<(), String> {
    let status = backend.status();
    if status.same_machine {
        Ok(())
    } else {
        Err(format!("This is a folder on {}", status.server_name))
    }
}

fn open_in_system(app: &AppHandle, path: &Path) -> Result<(), String> {
    use tauri_plugin_shell::ShellExt;

    if !path.exists() {
        return Err(format!("Path does not exist: {}", path.display()));
    }
    // What a link points to is what opens.
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Failed to resolve path: {}", e))?;
    #[allow(deprecated)]
    app.shell()
        .open(canonical.to_string_lossy().as_ref(), None)
        .map_err(|e| format!("Failed to open path: {}", e))
}

/// Whether a link may leave the app: to the browser or the mail program.
fn is_outside_link(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https" | "mailto"))
}

/// Open a web or mail address in the user's browser or mail program. On a
/// phone only the plugin's Rust side can; its JavaScript side starts a program.
#[tauri::command]
pub async fn open_link(url: String, app: AppHandle) -> Result<(), String> {
    use tauri_plugin_shell::ShellExt;

    if !is_outside_link(&url) {
        return Err("Only web and mail addresses can be opened".into());
    }
    #[allow(deprecated)]
    app.shell()
        .open(url, None)
        .map_err(|e| format!("Failed to open the link: {e}"))
}

/// Open a file or folder path in the system file manager / default application
#[tauri::command]
pub async fn open_path(
    path: String,
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    check_same_machine(&backend)?;
    open_in_system(&app, Path::new(&path))
}

async fn open_folder(
    app: &AppHandle,
    backend: &Backend,
    command: &str,
    args: Value,
) -> Result<(), String> {
    check_same_machine(backend)?;
    let path: String = backend.call(command, args).await?;
    open_in_system(app, Path::new(&path))
}

/// Open the folder with the server's logs.
#[tauri::command]
pub async fn open_logs_folder(
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    open_folder(&app, &backend, "get_logs_folder", json!({})).await
}

/// Open the folder that holds every client's memory.
#[tauri::command]
pub async fn open_memory_folder(
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    open_folder(&app, &backend, "get_memory_folder", json!({})).await
}

/// Open the folder with one client's memory.
#[tauri::command]
pub async fn open_client_memory_folder(
    client_id: String,
    app: AppHandle,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    let args = json!({ "clientId": client_id });
    open_folder(&app, &backend, "get_client_memory_folder", args).await
}

/// Show a file or folder selected in the system file manager, without opening it
#[tauri::command]
pub async fn reveal_path(path: String, backend: State<'_, Arc<Backend>>) -> Result<(), String> {
    check_same_machine(&backend)?;
    let canonical = std::path::Path::new(&path)
        .canonicalize()
        .map_err(|e| format!("Failed to resolve path: {}", e))?;

    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open")
        .arg("-R")
        .arg(&canonical)
        .spawn();
    #[cfg(target_os = "windows")]
    let result = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer")
            .raw_arg(explorer_select(&canonical))
            .spawn()
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let result = {
        // No portable "select in file manager" on Linux; open the containing folder
        let dir = if canonical.is_dir() {
            canonical.as_path()
        } else {
            canonical.parent().unwrap_or(canonical.as_path())
        };
        let mut command = std::process::Command::new("xdg-open");
        lr_utils::sandbox::use_host_environment(&mut command);
        command.arg(dir).spawn()
    };

    result
        .map(|_| ())
        .map_err(|e| format!("Failed to reveal path: {}", e))
}

/// Explorer's argument for showing the canonical path `path` selected.
///
/// Explorer understands neither the verbatim form (`\\?\C:\…`) that
/// canonicalizing yields nor quotes around the whole argument. A Windows path
/// cannot contain quotes itself.
#[cfg(any(windows, test))]
fn explorer_select(path: &std::path::Path) -> std::ffi::OsString {
    let path = path.to_string_lossy();
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_string(),
    };
    format!("/select,\"{path}\"").into()
}

/// Copy a base64-encoded PNG image to the system clipboard
#[tauri::command]
pub async fn copy_image_to_clipboard(image_base64: String) -> Result<(), String> {
    #[cfg(mobile)]
    {
        let _ = image_base64;
        Err(NOT_ON_A_PHONE.into())
    }
    #[cfg(desktop)]
    copy_image(image_base64)
}

#[cfg(desktop)]
fn copy_image(image_base64: String) -> Result<(), String> {
    use arboard::Clipboard;
    use image::ImageReader;
    use std::io::Cursor;

    let bytes = base64_decode(&image_base64)?;

    let img = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Failed to read image format: {}", e))?
        .decode()
        .map_err(|e| format!("Failed to decode image: {}", e))?;

    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    let img_data = arboard::ImageData {
        width: width as usize,
        height: height as usize,
        bytes: std::borrow::Cow::Owned(rgba.into_raw()),
    };

    let mut clipboard =
        Clipboard::new().map_err(|e| format!("Failed to access clipboard: {}", e))?;
    clipboard
        .set_image(img_data)
        .map_err(|e| format!("Failed to copy image to clipboard: {}", e))?;

    Ok(())
}

#[cfg(desktop)]
pub fn copy_text(text: String) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text))
        .map_err(|e| format!("Failed to copy text to clipboard: {}", e))
}

/// Copy text to the system clipboard
#[tauri::command]
pub async fn copy_text_to_clipboard(text: String, app: AppHandle) -> Result<(), String> {
    #[cfg(mobile)]
    {
        use tauri_plugin_clipboard_manager::ClipboardExt;
        app.clipboard().write_text(text).map_err(|e| e.to_string())
    }
    #[cfg(desktop)]
    {
        let _ = app;
        copy_text(text)
    }
}

/// Get update configuration
#[tauri::command]
pub async fn get_update_config(
    backend: State<'_, Arc<Backend>>,
) -> Result<lr_config::UpdateConfig, String> {
    Ok(backend.settings().await?.get().update)
}

/// Update update configuration
#[tauri::command]
pub async fn update_update_config(
    mode: lr_config::UpdateMode,
    check_interval_days: u64,
    auto_install: Option<bool>,
    backend: State<'_, Arc<Backend>>,
) -> Result<(), String> {
    // Validate parameters
    if check_interval_days == 0 || check_interval_days > 365 {
        return Err("check_interval_days must be between 1 and 365".to_string());
    }

    // Update configuration
    let settings = backend.settings().await?;
    settings
        .update(|config| {
            config.update.mode = mode;
            config.update.check_interval_days = check_interval_days;
            if let Some(auto_install) = auto_install {
                config.update.auto_install = auto_install;
            }
        })
        .map_err(|e| e.to_string())?;

    // Save to disk
    settings.save().await.map_err(|e| e.to_string())?;

    Ok(())
}

/// Report how LocalRouter was installed.
///
/// The Updates settings tab offers only what suits this install: a self-update
/// on top of a package manager would desynchronise its recorded version from
/// what is on disk, so there it shows the upgrade command, or where to
/// download the new package if no repository has it.
#[tauri::command]
pub async fn get_install_source() -> Result<InstallSourceInfo, String> {
    let source = lr_utils::install_source::current();
    Ok(InstallSourceInfo {
        source,
        label: source.label().to_string(),
        self_updatable: source.is_self_updatable(),
        checks_for_updates: source.checks_for_updates(),
        #[cfg(desktop)]
        installs_unattended: crate::updater::installs_unattended(),
        #[cfg(mobile)]
        installs_unattended: false,
        download_url: source.download_url().map(str::to_string),
        upgrade_command: source.upgrade_command().map(str::to_string),
    })
}

/// Mark that an update check was performed (save timestamp)
/// This is called by the frontend after it performs an update check
#[tauri::command]
pub async fn mark_update_check_performed(backend: State<'_, Arc<Backend>>) -> Result<(), String> {
    #[cfg(mobile)]
    {
        let _ = backend;
        Ok(())
    }
    #[cfg(desktop)]
    crate::updater::save_last_check_timestamp(&backend.settings().await?).await
}

/// Skip a specific version (don't notify about it again), or clear skipped version if None
#[tauri::command]
pub async fn skip_update_version(
    version: Option<String>,
    backend: State<'_, Arc<Backend>>,
    app: AppHandle,
) -> Result<(), String> {
    let settings = backend.settings().await?;
    settings
        .update(|config| {
            config.update.skipped_version = version.clone();
        })
        .map_err(|e| e.to_string())?;

    settings.save().await.map_err(|e| e.to_string())?;

    // Only clear tray notification when skipping a version, not when clearing
    if version.is_some() {
        tray::set_update_available(&app, false);
    }

    Ok(())
}

/// Set update notification in tray menu
#[tauri::command]
pub fn set_update_notification(app: AppHandle, available: bool) {
    tray::set_update_available(&app, available);
}

/// Present the invoking approval window with its native activation lifecycle.
#[tauri::command]
pub async fn show_approval_popup(window: tauri::WebviewWindow) -> Result<(), String> {
    // On a phone the page shows its approvals itself.
    #[cfg(mobile)]
    {
        let _ = window;
        Ok(())
    }
    #[cfg(desktop)]
    popup_activation::show(window).await
}

/// The approval whose notification the user tapped, once. Only Android has
/// notifications for each.
#[tauri::command]
pub fn take_tapped_approval() -> Option<ApprovalClosed> {
    #[cfg(mobile)]
    return super::popups::take_tapped();
    #[cfg(desktop)]
    None
}

/// How this copy of LocalRouter was installed, and who owns its updates.
#[derive(Serialize)]
pub struct InstallSourceInfo {
    /// Machine-readable source identifier (e.g. "homebrew", "flatpak").
    pub source: lr_utils::install_source::InstallSource,
    /// Human-readable name of how it was installed.
    pub label: String,
    /// Whether the in-app updater may replace this installation.
    pub self_updatable: bool,
    /// Whether the app looks for new versions. Without `self_updatable` it
    /// only tells the user about them.
    pub checks_for_updates: bool,
    /// Whether an update installs without a question of the system.
    pub installs_unattended: bool,
    /// Where the user gets a new version if no package manager has it.
    pub download_url: Option<String>,
    /// The command the user should run to upgrade, when one is known.
    pub upgrade_command: Option<String>,
}

/// Decode a base64 string, stripping an optional `data:...;base64,` prefix.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let raw = if let Some(pos) = input.find(";base64,") {
        &input[pos + 8..]
    } else {
        input
    };
    base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|e| format!("Invalid base64: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_and_mail_addresses_leave_the_app() {
        for url in [
            "https://a.example/b?c=d",
            "http://a.example",
            "mailto:a@b.example",
        ] {
            assert!(is_outside_link(url), "{url}");
        }
        for url in [
            "",
            "/etc/passwd",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "--help",
        ] {
            assert!(!is_outside_link(url), "{url}");
        }
    }

    #[test]
    fn explorer_gets_a_plain_quoted_path() {
        for (canonical, argument) in [
            (
                r"\\?\C:\my skills\SKILL.md",
                r#"/select,"C:\my skills\SKILL.md""#,
            ),
            (r"\\?\UNC\nas\skills\a.md", r#"/select,"\\nas\skills\a.md""#),
            (r"C:\a.md", r#"/select,"C:\a.md""#),
        ] {
            assert_eq!(
                explorer_select(std::path::Path::new(canonical)),
                std::ffi::OsString::from(argument)
            );
        }
    }
}
