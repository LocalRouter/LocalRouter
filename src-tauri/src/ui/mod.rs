//! The desktop app's own part of the UI: windows, tray and the commands only
//! it can answer. Everything about the server is behind [`crate::backend`].

pub mod commands;
pub mod popup_activation;
pub mod popups;
pub mod tray;
pub mod tray_menu_keeper;
pub mod tray_support;
