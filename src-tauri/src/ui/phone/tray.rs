//! Phones have no tray. Stands in for `ui::tray`.

use tauri::AppHandle;

pub const MAIN_WINDOW: &str = "main";

pub fn tray_present(_app: &AppHandle) -> bool {
    false
}

pub fn refresh(_app: &AppHandle) {}
pub fn refresh_menu(_app: &AppHandle) {}
pub fn refresh_icon(_app: &AppHandle) {}
pub fn set_update_available(_app: &AppHandle, _available: bool) {}
