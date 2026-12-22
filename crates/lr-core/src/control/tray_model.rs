//! The tray menu as data.
//!
//! The core describes the menu; the UI that owns a tray icon draws it with
//! native items and reports clicks through `tray_menu_action`. That way the
//! tray of a desktop app connected to a remote server shows that server.

use serde::{Deserialize, Serialize};

/// One entry of the tray menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrayMenuEntry {
    Separator,
    Item {
        id: String,
        label: String,
        enabled: bool,
        icon: Option<TrayMenuIcon>,
    },
    Submenu {
        label: String,
        items: Vec<TrayMenuEntry>,
    },
}

impl TrayMenuEntry {
    /// Disabled text: a heading or a status line.
    pub fn heading(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::Item {
            id: id.into(),
            label: label.into(),
            enabled: false,
            icon: None,
        }
    }

    pub fn with_icon(
        id: impl Into<String>,
        label: impl Into<String>,
        enabled: bool,
        icon: TrayMenuIcon,
    ) -> Self {
        Self::Item {
            id: id.into(),
            label: label.into(),
            enabled,
            icon: Some(icon),
        }
    }
}

/// Images shown next to tray menu items, drawn by the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayMenuIcon {
    /// A usage reset: the plain arrow of the menu-bar mark.
    Reset,
    /// Automatic resets: the arrow with the dot.
    ResetArmed,
}

/// Collects entries for the menu or one of its submenus.
pub(crate) struct MenuBuilder {
    submenu: Option<String>,
    items: Vec<TrayMenuEntry>,
}

impl MenuBuilder {
    pub fn menu() -> Self {
        Self {
            submenu: None,
            items: Vec::new(),
        }
    }

    pub fn submenu(label: impl Into<String>) -> Self {
        Self {
            submenu: Some(label.into()),
            items: Vec::new(),
        }
    }

    pub fn item(mut self, entry: TrayMenuEntry) -> Self {
        self.items.push(entry);
        self
    }

    /// A clickable item.
    pub fn text(self, id: impl Into<String>, label: impl Into<String>) -> Self {
        self.item(TrayMenuEntry::Item {
            id: id.into(),
            label: label.into(),
            enabled: true,
            icon: None,
        })
    }

    pub fn separator(self) -> Self {
        self.item(TrayMenuEntry::Separator)
    }

    /// The finished submenu.
    pub fn build(self) -> TrayMenuEntry {
        TrayMenuEntry::Submenu {
            label: self.submenu.unwrap_or_default(),
            items: self.items,
        }
    }

    /// The finished top-level menu.
    pub fn into_entries(self) -> Vec<TrayMenuEntry> {
        self.items
    }
}

/// What the UI does after a tray menu click.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayActionResult {
    /// Text to put on the clipboard of the user's machine.
    pub copy_text: Option<String>,
    /// Page to bring up in the main window.
    pub navigate: Option<NavigateTo>,
}

impl TrayActionResult {
    pub fn copy(text: impl Into<String>) -> Self {
        Self {
            copy_text: Some(text.into()),
            navigate: None,
        }
    }

    pub fn navigate(event: &str, payload: impl Into<serde_json::Value>) -> Self {
        Self {
            copy_text: None,
            navigate: Some(NavigateTo {
                event: event.to_string(),
                payload: payload.into(),
            }),
        }
    }

    /// Show the main window as it is.
    pub fn show_window() -> Self {
        Self::navigate("", serde_json::Value::Null)
    }
}

/// A page to show, named by the event the frontend listens for. An empty
/// name only brings up the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavigateTo {
    pub event: String,
    pub payload: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_round_trip_through_json() {
        let menu = MenuBuilder::menu()
            .item(TrayMenuEntry::heading("h", "Heading"))
            .separator()
            .item(
                MenuBuilder::submenu("Clients")
                    .text("toggle", "On")
                    .item(TrayMenuEntry::with_icon(
                        "r",
                        "Reset",
                        true,
                        TrayMenuIcon::ResetArmed,
                    ))
                    .build(),
            )
            .into_entries();
        let json = serde_json::to_string(&menu).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<TrayMenuEntry>>(&json).unwrap(),
            menu
        );
        assert!(json.contains(r#""kind":"submenu""#));
        assert!(json.contains(r#""icon":"reset_armed""#));
    }
}
