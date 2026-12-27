//! The system tray icon and its menu.
//!
//! The server says what the menu contains and draws the icon; this module
//! shows both and hands clicks back to it (see `lr_core::control::tray`).
//! Without a server it shows a short menu of its own.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use lr_core::control::tray::{
    TrayActionResult, TrayMenuEntry, TrayMenuIcon, TrayPlatformInfo, TrayPresentationResponse,
    TrayRenderOptions,
};
use lr_utils::test_mode::is_test_mode;
use serde_json::json;
use tauri::menu::{IconMenuItemBuilder, Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};
use tokio::sync::Notify;
use tracing::{debug, error, info};

use super::popups;
use super::tray_menu_keeper::TrayMenuKeeper;
use crate::backend::{Backend, ConnectionState};

/// Id of the app's tray icon.
pub const TRAY_ID: &str = "main";
pub use super::tray_support::MAIN_WINDOW_LABEL as MAIN_WINDOW;

/// The monochrome template icon, shown until the server draws one.
const PLAIN_ICON: &[u8] = include_bytes!("../../icons/32x32.png");
/// Changes come in bursts; one update covers them.
const MENU_DEBOUNCE: Duration = Duration::from_millis(100);
const ICON_DEBOUNCE: Duration = Duration::from_millis(30);
const MENU_BAR_CHECK: Duration = Duration::from_secs(60);

const SWITCH_PREFIX: &str = "switch_server__";
/// Asks the main window to switch, where the user can confirm it.
const SWITCH_REQUESTED: &str = "switch-server-requested";

/// In app state once the tray icon exists, so any thread can ask whether
/// there is a tray without taking a tray handle (see [`with_tray`]).
struct Tray {
    menu_changed: Arc<Notify>,
    icon_changed: Arc<Notify>,
    /// The macOS menu bar is dark (its color follows the wallpaper).
    menu_bar_dark: AtomicBool,
    update_available: AtomicBool,
}

/// Whether the tray icon exists (it does not on Linux without an
/// AppIndicator library). Safe from any thread.
pub fn tray_present<R: Runtime, M: Manager<R>>(app: &M) -> bool {
    app.try_state::<Tray>().is_some()
}

/// Run `f` with the tray icon on the main thread, right away when called
/// there and queued otherwise. Does nothing without a tray.
///
/// This is the only way to reach the tray icon. `tauri::tray::TrayIcon` is a
/// handle onto tray-icon's `Rc<RefCell<TrayIcon>>`, which Tauri marks
/// `Send + Sync` but whose reference count is not atomic: `tray_by_id`
/// clones it, every `TrayIcon` method clones it again into a main-thread
/// task, and the handles are dropped wherever they end up. Taking handles on
/// background threads raced those counts with each other and with the main
/// thread; a lost update dropped the count to zero while handles were still
/// live, which removed the menu bar icon (tray-icon removes the status item
/// when the last handle goes) and freed the tray state that later handles
/// then wrote into (0.0.155 heap corruption crash). Handles taken, used and
/// dropped only on the main thread never race.
pub fn with_tray<R, F>(app: &AppHandle<R>, f: F) -> tauri::Result<()>
where
    R: Runtime,
    F: FnOnce(&tauri::tray::TrayIcon<R>) + Send + 'static,
{
    if !tray_present(app) {
        return Ok(());
    }
    let handle = app.clone();
    app.run_on_main_thread(move || {
        #[allow(clippy::disallowed_methods)] // main thread: see above
        let tray = handle.tray_by_id(TRAY_ID);
        if let Some(tray) = tray {
            f(&tray);
        }
    })
}

fn tooltip(text: &str) -> String {
    if is_test_mode() {
        format!("🧪 {text} [TEST MODE]")
    } else {
        text.to_string()
    }
}

/// Create the tray icon and keep it up to date.
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    info!("Setting up system tray");
    let menu = native_menu(app, &offline_menu(None))?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(tauri::image::Image::from_bytes(PLAIN_ICON)?)
        .menu(&menu)
        .tooltip(tooltip("LocalRouter"))
        .icon_as_template(true)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| on_menu_event(app, event.id().as_ref()))
        .build(app)?;
    app.manage(TrayMenuKeeper::new(menu));
    let tray = Tray {
        menu_changed: Arc::default(),
        icon_changed: Arc::default(),
        menu_bar_dark: AtomicBool::new(false),
        update_available: AtomicBool::new(false),
    };
    tauri::async_runtime::spawn(keep_menu_current(app.clone(), tray.menu_changed.clone()));
    tauri::async_runtime::spawn(keep_icon_current(app.clone(), tray.icon_changed.clone()));
    app.manage(tray);

    // The icon is drawn for the current appearance.
    let handle = app.clone();
    app.listen_any("tauri://theme-changed", move |_| refresh_icon(&handle));
    info!("System tray initialized successfully");
    Ok(())
}

/// Fetch and show the menu again.
pub fn refresh_menu(app: &AppHandle) {
    if let Some(tray) = app.try_state::<Tray>() {
        tray.menu_changed.notify_one();
    }
}

/// Fetch and show the icon again.
pub fn refresh_icon(app: &AppHandle) {
    if let Some(tray) = app.try_state::<Tray>() {
        tray.icon_changed.notify_one();
    }
}

pub fn refresh(app: &AppHandle) {
    refresh_menu(app);
    refresh_icon(app);
}

/// Show or hide that an app update is available.
pub fn set_update_available(app: &AppHandle, available: bool) {
    if let Some(tray) = app.try_state::<Tray>() {
        tray.update_available.store(available, Ordering::Relaxed);
        refresh(app);
    }
}

fn update_available(app: &AppHandle) -> bool {
    app.try_state::<Tray>()
        .is_some_and(|tray| tray.update_available.load(Ordering::Relaxed))
}

async fn keep_menu_current(app: AppHandle, changed: Arc<Notify>) {
    loop {
        changed.notified().await;
        tokio::time::sleep(MENU_DEBOUNCE).await;
        let entries = menu(&app).await;
        let shown = native_menu(&app, &entries).and_then(|menu| show_menu(&app, menu));
        if let Err(e) = shown {
            error!("Failed to update the tray menu: {e}");
        }
    }
}

fn backend(app: &AppHandle) -> Option<Arc<Backend>> {
    app.try_state::<Arc<Backend>>()
        .map(|backend| backend.inner().clone())
}

async fn menu(app: &AppHandle) -> Vec<TrayMenuEntry> {
    let Some(backend) = backend(app) else {
        return offline_menu(None);
    };
    let mut entries = if backend.is_available() {
        let args = json!({ "updateAvailable": update_available(app) });
        match backend
            .call::<Vec<TrayMenuEntry>>("get_tray_menu", args)
            .await
        {
            Ok(mut entries) => {
                if !lr_utils::install_source::current().is_self_updatable() {
                    only_announce_update(&mut entries);
                }
                entries
            }
            Err(e) => {
                debug!("No tray menu from the server: {e}");
                offline_menu(Some(&backend))
            }
        }
    } else {
        offline_menu(Some(&backend))
    };
    let servers = backend.store.list();
    // The app only grows this menu once there is something to switch to.
    if servers.len() > 1 {
        let active = backend.status().server_id;
        let items = servers.iter().map(|server| {
            let mark = if server.id == active {
                "✓  "
            } else {
                "     "
            };
            item(
                &format!("{SWITCH_PREFIX}{}", server.id),
                &format!("{mark}{}", server.name),
            )
        });
        let submenu = TrayMenuEntry::Submenu {
            label: format!("Server: {}", backend.status().server_name),
            items: items.collect(),
        };
        insert_before_quit(&mut entries, submenu);
    }
    entries
}

fn insert_before_quit(entries: &mut Vec<TrayMenuEntry>, new: TrayMenuEntry) {
    let quit = entries
        .iter()
        .position(|entry| matches!(entry, TrayMenuEntry::Item { id, .. } if id == "quit"));
    entries.insert(quit.unwrap_or(entries.len()), new);
}

fn item(id: &str, label: &str) -> TrayMenuEntry {
    TrayMenuEntry::Item {
        id: id.into(),
        label: label.into(),
        enabled: true,
        icon: None,
    }
}

/// For an installation the updater must not replace, the entry leads to the
/// Updates page, which says how to get the new version.
fn only_announce_update(entries: &mut [TrayMenuEntry]) {
    for entry in entries {
        if let TrayMenuEntry::Item { id, label, .. } = entry {
            if id == "update_and_restart" {
                *id = "open_updates_tab".into();
                *label = label.replace("Update and restart", "Update available");
            }
        }
    }
}

/// The menu while no server answers.
fn offline_menu(backend: Option<&Backend>) -> Vec<TrayMenuEntry> {
    let status = backend.map(Backend::status);
    let line = match &status {
        None => "Starting…".to_string(),
        Some(status) => match status.state {
            ConnectionState::Connected | ConnectionState::Connecting => {
                format!("{}: connecting…", status.server_name)
            }
            ConnectionState::Failed | ConnectionState::Off => {
                format!("{}: not running", status.server_name)
            }
            ConnectionState::Unauthorized => {
                format!("{}: access token rejected", status.server_name)
            }
            ConnectionState::Incompatible => {
                format!("{}: incompatible version", status.server_name)
            }
            ConnectionState::Disconnected => format!("{}: not connected", status.server_name),
        },
    };
    vec![
        TrayMenuEntry::heading("connection_status", line),
        item("open_dashboard", "Open..."),
        TrayMenuEntry::Separator,
        item("quit", "Quit"),
    ]
}

/// The menu-bar reset mark as a menu icon: the plain arrow for a reset, with
/// the dot for automatic resets, so the menu explains the mark. Menu icons
/// are not template images, so it is drawn in a gray that reads on light
/// and dark menus.
fn menu_icon(icon: TrayMenuIcon) -> tauri::image::Image<'static> {
    const GRAY: image::Rgba<u8> = image::Rgba([142, 142, 147, 255]);
    let armed = icon == TrayMenuIcon::ResetArmed;
    // Shown 18 pt tall: 36 px is sharp on Retina displays.
    let icon = lr_core::control::tray_graph::reset_mark_icon(armed, GRAY, 36);
    let (width, height) = icon.dimensions();
    tauri::image::Image::new_owned(icon.into_raw(), width, height)
}

/// Adds entries to a menu or a submenu, whose builders share no trait.
macro_rules! add_entries {
    ($app:expr, $builder:expr, $entries:expr) => {{
        let mut builder = $builder;
        for entry in $entries {
            builder = match entry {
                TrayMenuEntry::Separator => builder.separator(),
                TrayMenuEntry::Item {
                    id,
                    label,
                    enabled,
                    icon: None,
                } => builder.item(
                    &MenuItemBuilder::with_id(id, label)
                        .enabled(*enabled)
                        .build($app)?,
                ),
                TrayMenuEntry::Item {
                    id,
                    label,
                    enabled,
                    icon: Some(icon),
                } => builder.item(
                    &IconMenuItemBuilder::with_id(id, label)
                        .enabled(*enabled)
                        .icon(menu_icon(*icon))
                        .build($app)?,
                ),
                TrayMenuEntry::Submenu { label, items } => {
                    builder.item(&native_submenu($app, label, items)?)
                }
            };
        }
        builder.build()
    }};
}

fn native_submenu(
    app: &AppHandle,
    label: &str,
    entries: &[TrayMenuEntry],
) -> tauri::Result<tauri::menu::Submenu<tauri::Wry>> {
    add_entries!(app, SubmenuBuilder::new(app, label), entries)
}

fn native_menu(app: &AppHandle, entries: &[TrayMenuEntry]) -> tauri::Result<Menu<tauri::Wry>> {
    add_entries!(app, MenuBuilder::new(app), entries)
}

fn show_menu(app: &AppHandle, menu: Menu<tauri::Wry>) -> tauri::Result<()> {
    // Swap on the main thread: whether the old menu can still be on screen
    // depends on AppKit's run loop mode there (see ui::tray_menu_keeper).
    let handle = app.clone();
    with_tray(app, move |tray| {
        let freed = handle
            .try_state::<TrayMenuKeeper<tauri::Wry>>()
            .map(|keeper| keeper.replace(menu.clone()));
        if let Err(e) = tray.set_menu(Some(menu)) {
            error!("Failed to set tray menu: {e}");
            return;
        }
        drop(freed);
        debug!("System tray menu updated");
    })
}

async fn keep_icon_current(app: AppHandle, changed: Arc<Notify>) {
    let mut image_shown: Option<(Vec<u8>, bool)> = None;
    let mut text_shown: Option<String> = None;
    loop {
        // The menu bar can turn dark or light (another wallpaper or Space)
        // without anything telling so.
        let told = tokio::time::timeout(MENU_BAR_CHECK, changed.notified()).await;
        if told.is_ok() {
            tokio::time::sleep(ICON_DEBOUNCE).await;
        }
        let before = menu_bar_dark(&app);
        probe_menu_bar(&app).await;
        if told.is_err() && menu_bar_dark(&app) == before {
            continue;
        }
        let (png, template, text) = icon(&app).await;
        // Only what changed: macOS measures the item again for each image,
        // which makes it twitch.
        let image = (image_shown.as_ref() != Some(&(png.clone(), template)))
            .then(|| (png.clone(), template));
        let new_text = (text_shown.as_ref() != Some(&text)).then(|| text.clone());
        if image.is_none() && new_text.is_none() {
            continue;
        }
        match show_icon(&app, image, new_text) {
            Ok(()) => {
                image_shown = Some((png, template));
                text_shown = Some(text);
            }
            Err(e) => error!("Failed to update the tray icon: {e}"),
        }
    }
}

/// The image, whether the menu bar recolors it, and the tooltip.
async fn icon(app: &AppHandle) -> (Vec<u8>, bool, String) {
    let Some(backend) = backend(app) else {
        return (PLAIN_ICON.to_vec(), true, tooltip("LocalRouter"));
    };
    if backend.is_available() {
        let options = TrayRenderOptions {
            platform: TrayPlatformInfo::current(),
            dark_mode: is_dark(app),
            menu_bar_dark: menu_bar_dark(app),
            update_available: update_available(app),
        };
        let drawn: Result<TrayPresentationResponse, String> = backend
            .call("get_tray_presentation", json!({ "options": options }))
            .await;
        match drawn.and_then(|drawn| {
            let png = super::commands::base64_decode(&drawn.icon_png_base64)?;
            Ok((png, drawn.template, tooltip(&drawn.tooltip)))
        }) {
            Ok(icon) => return icon,
            Err(e) => debug!("No tray icon from the server: {e}"),
        }
    }
    let status = backend.status();
    let text = match status.state {
        ConnectionState::Connected | ConnectionState::Connecting => "LocalRouter".to_string(),
        ConnectionState::Failed | ConnectionState::Off => "LocalRouter - Not running".to_string(),
        _ => format!("LocalRouter - Not connected to {}", status.server_name),
    };
    (PLAIN_ICON.to_vec(), true, tooltip(&text))
}

/// The theme the icon must read on. macOS recolors template icons itself.
fn is_dark(app: &AppHandle) -> bool {
    if cfg!(target_os = "macos") {
        return false;
    }
    app.get_webview_window(MAIN_WINDOW)
        .and_then(|window| window.theme().ok())
        .is_some_and(|theme| theme == tauri::Theme::Dark)
}

fn menu_bar_dark(app: &AppHandle) -> bool {
    if cfg!(target_os = "macos") {
        app.try_state::<Tray>()
            .is_some_and(|tray| tray.menu_bar_dark.load(Ordering::Relaxed))
    } else {
        is_dark(app)
    }
}

/// Read the menu bar's appearance, which only the main thread can.
#[cfg(target_os = "macos")]
async fn probe_menu_bar(app: &AppHandle) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    let asked = with_tray(app, move |tray| {
        let dark = tray
            .with_inner_tray_icon(|inner| status_item_is_dark(inner.ns_status_item()))
            .ok()
            .flatten();
        if let (Some(dark), Some(tray)) = (dark, handle.try_state::<Tray>()) {
            tray.menu_bar_dark.store(dark, Ordering::Relaxed);
        }
        let _ = tx.send(());
    });
    if asked.is_ok() {
        let _ = rx.await;
    }
}

#[cfg(not(target_os = "macos"))]
async fn probe_menu_bar(_app: &AppHandle) {}

#[cfg(target_os = "macos")]
fn status_item_is_dark(
    status_item: Option<objc2::rc::Retained<objc2_app_kit::NSStatusItem>>,
) -> Option<bool> {
    use objc2_app_kit::{
        NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    };
    use objc2_foundation::{MainThreadMarker, NSArray};

    let mtm = MainThreadMarker::new()?;
    let button = status_item?.button(mtm)?;
    let appearance = button.effectiveAppearance();
    // SAFETY: AppKit's appearance-name constants are immutable statics.
    let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let best = appearance.bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[aqua, dark]))?;
    Some(&*best == dark)
}

#[cfg(not(target_os = "macos"))]
fn show_icon(
    app: &AppHandle,
    image: Option<(Vec<u8>, bool)>,
    text: Option<String>,
) -> tauri::Result<()> {
    with_tray(app, move |tray| {
        let show_image = |(png, template): (Vec<u8>, bool)| {
            tray.set_icon(Some(tauri::image::Image::from_bytes(&png)?))?;
            tray.set_icon_as_template(template)
        };
        let result = image
            .map_or(Ok(()), show_image)
            .and_then(|()| text.map_or(Ok(()), |text| tray.set_tooltip(Some(text))));
        if let Err(e) = result {
            error!("Failed to update the tray icon: {e}");
        }
    })
}

/// macOS variant: talk to the `NSStatusItem` directly instead of going
/// through `TrayIcon::set_icon`.
///
/// `tray-icon` hands the freshly decoded `NSImage` to the status bar
/// button *before* scaling it down to the menu bar's 18pt height. The icon
/// is rendered at 2x for crispness, so for one layout pass the menu bar
/// measures the item against a double-height image, clamps it to the bar
/// height and lays it out ~20% too wide — the item visibly widens and then
/// animates back on every icon swap. Sizing the image first and installing
/// it afterwards means the menu bar only ever measures the final size.
#[cfg(target_os = "macos")]
fn show_icon(
    app: &AppHandle,
    image: Option<(Vec<u8>, bool)>,
    text: Option<String>,
) -> tauri::Result<()> {
    /// Height every macOS menu bar icon is scaled to.
    const MENU_BAR_ICON_HEIGHT: f64 = 18.0;

    with_tray(app, move |tray| {
        // Runs inline: `with_tray` calls this on the main thread.
        let applied = tray.with_inner_tray_icon(move |inner| {
            if let Some((png, template)) = image {
                let item = inner.ns_status_item();
                if let Err(e) = set_status_item_image(item, &png, MENU_BAR_ICON_HEIGHT, template) {
                    error!("Failed to set tray icon: {e}");
                }
            }
            if let Some(text) = text {
                if let Err(e) = inner.set_tooltip(Some(&text)) {
                    error!("Failed to set tray tooltip: {e}");
                }
            }
        });
        if let Err(e) = applied {
            error!("Failed to update the tray icon: {e}");
        }
    })
}

#[cfg(target_os = "macos")]
fn set_status_item_image(
    status_item: Option<objc2::rc::Retained<objc2_app_kit::NSStatusItem>>,
    png: &[u8],
    height: f64,
    template: bool,
) -> anyhow::Result<()> {
    use objc2::AnyThread;
    use objc2_app_kit::{NSCellImagePosition, NSImage};
    use objc2_foundation::{MainThreadMarker, NSData, NSSize};

    let status_item = status_item.ok_or_else(|| anyhow::anyhow!("no status item"))?;
    let mtm = MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("not on the main thread"))?;
    let button = status_item
        .button(mtm)
        .ok_or_else(|| anyhow::anyhow!("status item has no button"))?;

    let data = NSData::with_bytes(png);
    let image = NSImage::initWithData(NSImage::alloc(), &data)
        .ok_or_else(|| anyhow::anyhow!("failed to decode tray icon"))?;

    // `size()` is the icon's pixel size; keep its aspect ratio at `height`.
    let natural = image.size();
    if natural.height <= 0.0 {
        return Err(anyhow::anyhow!("tray icon has no height"));
    }
    image.setSize(NSSize::new(natural.width * height / natural.height, height));
    image.setTemplate(template);
    button.setImage(Some(&image));
    button.setImagePosition(NSCellImagePosition::ImageLeft);
    Ok(())
}

/// Bring up the main window, creating it if it is gone.
pub fn show_main_window(app: &AppHandle) {
    let window = app.get_webview_window(MAIN_WINDOW).map_or_else(
        || {
            tauri::WebviewWindowBuilder::new(
                app,
                MAIN_WINDOW,
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("LocalRouter")
            .inner_size(1200.0, 1000.0)
            .center()
            .visible(true)
            .build()
        },
        Ok,
    );
    match window {
        Ok(window) => {
            let _ = window.show();
            let _ = window.set_focus();
        }
        Err(e) => error!("Failed to create main window: {e}"),
    }
}

/// Bring up the main window and have it go to a page.
fn navigate<S: serde::Serialize + Clone>(app: &AppHandle, event: &str, payload: S) {
    show_main_window(app);
    if event.is_empty() {
        return;
    }
    if let Err(e) = app.emit(event, payload) {
        error!("Failed to emit {event}: {e}");
    }
}

fn on_menu_event(app: &AppHandle, id: &str) {
    info!("Tray menu event: {id}");
    match id {
        "open_dashboard" => show_main_window(app),
        "open_updates_tab" => navigate(app, "open-updates-tab", ()),
        "update_and_restart" => {
            // The frontend runs the updater.
            if let Err(e) = app.emit("update-and-restart", ()) {
                error!("Failed to emit update-and-restart: {e}");
            }
        }
        "quit" => app.exit(0),
        _ => {
            if let Some(request_id) = id.strip_prefix("firewall_open_") {
                if let Some(backend) = backend(app) {
                    popups::present_firewall(app, request_id, backend.origin());
                }
            } else if let Some(server) = id.strip_prefix(SWITCH_PREFIX) {
                let active = backend(app).is_some_and(|b| b.status().server_id == server);
                if !active {
                    navigate(app, SWITCH_REQUESTED, server);
                }
            } else {
                let (app, id) = (app.clone(), id.to_string());
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = run_on_server(&app, &id).await {
                        error!("Tray menu item {id} failed: {e}");
                    }
                });
            }
        }
    }
}

async fn run_on_server(app: &AppHandle, id: &str) -> Result<(), String> {
    let backend = backend(app).ok_or("The app is still starting")?;
    let done: TrayActionResult = backend
        .call("tray_menu_action", json!({ "id": id }))
        .await?;
    if let Some(text) = done.copy_text {
        super::commands::copy_text(text)?;
    }
    if let Some(page) = done.navigate {
        navigate(app, &page.event, page.payload);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_menu_goes_above_quit() {
        let mut entries = offline_menu(None);
        insert_before_quit(&mut entries, TrayMenuEntry::Separator);
        let ids: Vec<&str> = entries
            .iter()
            .map(|entry| match entry {
                TrayMenuEntry::Item { id, .. } => id,
                _ => "-",
            })
            .collect();
        assert_eq!(
            ids,
            ["connection_status", "open_dashboard", "-", "-", "quit"]
        );
        let mut empty = Vec::new();
        insert_before_quit(&mut empty, TrayMenuEntry::Separator);
        assert_eq!(empty.len(), 1);
    }

    #[test]
    fn an_update_is_only_announced_where_the_updater_must_not_run() {
        let mut entries = vec![
            item("open_dashboard", "Open..."),
            item("update_and_restart", "  Update and restart"),
        ];
        only_announce_update(&mut entries);
        let TrayMenuEntry::Item { id, label, .. } = &entries[1] else {
            panic!("not an item");
        };
        assert_eq!(id, "open_updates_tab");
        assert_eq!(label, "  Update available");
        assert!(matches!(&entries[0], TrayMenuEntry::Item { id, .. } if id == "open_dashboard"));
    }
}
