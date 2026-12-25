//! The built-in server on Android. It runs in a process of its own, which a
//! foreground service keeps alive (`src-mobile/gen/android`), because the
//! system ends the app's process soon after its window is gone. The app
//! controls it through the control API, like the background service of a
//! computer.
//!
//! A third process stays connected to every server that is on and shows
//! notifications about them; see [`crate::watch`]. Its notifications can turn
//! a server off as well.

use std::sync::Arc;

use lr_core::control::approvals::ApprovalClosed;
use lr_service::log;
use tracing::{info, warn};

use super::store::BUILTIN;
use super::{
    service, Backend, ConnectionState, ServerEntry, ServerKind, ServerStore, SERVERS_CHANGED,
};
use crate::mobile;
use crate::ui::popups;

impl Backend {
    /// Start the server unless it runs, and control it.
    pub(super) async fn start_builtin(self: &Arc<Self>, entry: &ServerEntry) -> Result<(), String> {
        let dir = lr_utils::paths::config_dir().map_err(|e| e.to_string())?;
        let log_file = service::log_file(&dir);
        let log_start = log::position(&log_file);
        if !entry.enabled {
            self.store.set_enabled(BUILTIN, true)?;
        }
        self.run_builtin().await?;
        let entered = service::answered(self, entry, &log_file, log_start).await?;
        self.follow(entry.clone(), Some(entered));
        Ok(())
    }

    /// Start the server unless it runs.
    pub(super) async fn run_builtin(&self) -> Result<(), String> {
        mobile::start_server(&self.app)
    }

    /// Start the server while the app controls another.
    pub(super) async fn resume_builtin(&self) -> Result<(), String> {
        self.run_builtin().await
    }

    /// Run or stop the built-in server, connect to another or leave it alone.
    pub async fn set_enabled(self: &Arc<Self>, id: &str, enabled: bool) -> Result<(), String> {
        let _switching = self.switching.lock().await;
        let entry = self.store.find(id).ok_or("There is no such server")?;
        if entry.enabled == enabled {
            return Ok(());
        }
        info!(
            "{} is turned {}",
            entry.name,
            if enabled { "on" } else { "off" }
        );
        self.store.set_enabled(id, enabled)?;
        let entry = ServerEntry { enabled, ..entry };
        if entry.kind == ServerKind::Builtin && !enabled {
            if let Err(e) = mobile::stop_server(&self.app) {
                self.store.set_enabled(id, true)?;
                return Err(e);
            }
        }
        if entry.id != self.status().server_id {
            return match entry.kind {
                ServerKind::Builtin if enabled => self.run_builtin().await,
                _ => Ok(()),
            };
        }
        match entry.kind {
            _ if !enabled => self.turned_off(&entry),
            ServerKind::Builtin => {
                if let Err(e) = self.start_builtin(&entry).await {
                    self.failed(&entry, e.clone());
                    return Err(e);
                }
            }
            _ => self.follow(entry, None),
        }
        Ok(())
    }

    /// A server may have been turned off outside the app.
    pub async fn servers_changed_outside(self: &Arc<Self>) {
        let _switching = self.switching.lock().await;
        let entry = self.store.active();
        if !entry.enabled && self.status().state != ConnectionState::Off {
            self.turned_off(&entry);
        }
        self.emit(SERVERS_CHANGED, ());
    }

    /// The user tapped a notification about the server `id`, and `approval`
    /// if it was about one.
    pub async fn open(self: &Arc<Self>, id: &str, approval: Option<ApprovalClosed>) {
        // Other apps can say so too. That turns nothing on.
        if !self.store.find(id).is_some_and(|entry| entry.enabled) {
            return;
        }
        if self.status().server_id != id {
            if let Err(e) = self.switch(id).await {
                return warn!("The server of the notification is not shown: {e}");
            }
        }
        if let Some(approval) = approval {
            popups::tapped(&self.app, approval);
        }
    }
}

/// Start with the server `id`, if it is still there and on.
pub fn start_with(store: &ServerStore, id: &str) {
    if store.find(id).is_some_and(|entry| entry.enabled) {
        if let Err(e) = store.set_active(id) {
            warn!("The server of the notification is not shown: {e}");
        }
    }
}
