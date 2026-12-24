//! Server mode (`--server`): the server without a window or a tray, as the
//! background service runs it. See `backend::service`.

use std::sync::Arc;

use lr_core::api::{ControlOptions, UiAssets, UiFile};
use lr_service::log::LogFile;
use tauri::utils::mime_type::MimeType;
use tracing::{error, info};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use crate::backend::service::{log_file, stop_file, START_FAILED};

/// Run until the process is asked to stop. `context` has the browser UI.
pub fn run(context: tauri::Context) -> anyhow::Result<()> {
    lr_core::service::use_file_keychain();
    let dir = lr_utils::paths::config_dir()?;
    init_logging(&log_file(&dir));
    let ui = EmbeddedUi(context);
    let options = ControlOptions {
        required: true,
        // Development builds embed none.
        ui: ui
            .get("index.html")
            .is_some()
            .then(|| Arc::new(ui) as Arc<dyn UiAssets>),
        ..ControlOptions::default()
    };
    // Elsewhere the system sends a signal.
    let stop_file = cfg!(any(windows, target_os = "android")).then(|| stop_file(&dir));
    lr_core::service::run(options, stop_file, |_| info!("The background service runs"))
        .inspect_err(|e| error!("{START_FAILED}{e}"))
}

/// Nobody sees the output of a service, so it goes to a file as well. The app
/// reads the reason of a failed start there.
fn init_logging(path: &std::path::Path) {
    let filter = crate::log_filter();
    let file = LogFile::open(path).map(|file| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
    });
    let (file, failed) = match file {
        Ok(file) => (Some(file), None),
        Err(e) => (None, Some(e)),
    };
    tracing_subscriber::registry()
        .with(filter)
        .with(file)
        .with(crate::console_log())
        .init();
    if let Some(e) = failed {
        error!("Cannot write {}: {e}", path.display());
    }
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        error!("{panic}");
        print(panic);
    }));
}

/// The app's own frontend, for browsers.
struct EmbeddedUi(tauri::Context);

impl UiAssets for EmbeddedUi {
    fn get(&self, path: &str) -> Option<UiFile> {
        let bytes = self.0.assets().get(&path.into())?.into_owned();
        Some(UiFile {
            mime: MimeType::parse(&bytes, path),
            bytes: bytes.into(),
        })
    }
}

/// Ask the server that runs in this mode to stop, where there are no signals.
pub fn request_stop() -> Result<(), String> {
    let dir = lr_utils::paths::config_dir().map_err(|e| e.to_string())?;
    lr_service::stop::request(&stop_file(&dir))
}
