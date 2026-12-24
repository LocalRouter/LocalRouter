//! The built-in server on Android. It runs in a process of its own, which a
//! foreground service keeps alive (`src-mobile/gen/android`), because the
//! system ends the app's process soon after its window is gone. The app
//! controls it through the control API, like the background service of a
//! computer.

use std::sync::Arc;

use lr_service::log;

use super::{service, Backend, Route, ServerEntry, Session};
use crate::mobile;

impl Backend {
    /// Start the server unless it runs, and control it.
    pub(super) async fn start_builtin(self: &Arc<Self>, entry: &ServerEntry) -> Result<(), String> {
        let dir = lr_utils::paths::config_dir().map_err(|e| e.to_string())?;
        let log_file = service::log_file(&dir);
        let log_start = log::position(&log_file);
        mobile::start_server(&self.app)?;
        let entered = service::answered(self, entry, &log_file, log_start).await?;
        self.set_route(Route::Starting);
        self.end_session(Session::None).await;
        self.follow(entry.clone(), Some(entered));
        Ok(())
    }
}
