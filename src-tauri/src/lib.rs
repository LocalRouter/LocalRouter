//! The LocalRouter desktop app.
//!
//! The server lives in `lr-core` and the lr-* crates it builds on, which are
//! re-exported here. This crate adds the windows, the tray, updates, and the
//! choice of which server they control.

pub mod backend;
pub mod background;
#[cfg(desktop)]
pub mod cli;
#[cfg(desktop)]
pub mod instance;
#[cfg(mobile)]
pub mod mobile;
pub mod ui;
#[cfg(desktop)]
pub mod updater;
#[cfg(any(target_os = "android", test))]
pub mod watch;

pub use lr_core::{control, launcher};

// Re-exports from workspace crates
pub use lr_api_keys as api_keys;
pub use lr_catalog as catalog;
pub use lr_clients as clients;
pub use lr_config as config;
pub use lr_marketplace as marketplace;
pub use lr_mcp as mcp;
pub use lr_monitoring as monitoring;
pub use lr_oauth::browser as oauth_browser;
pub use lr_oauth::clients as oauth_clients;
pub use lr_providers as providers;
pub use lr_router as router;
pub use lr_server as server;
pub use lr_skills as skills;
pub use lr_types as types;
pub use lr_utils as utils;

pub use lr_replay as replay;

/// Where the log is read while developing.
pub fn console_log<S>() -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    #[cfg(target_os = "android")]
    return paranoid_android::layer("LocalRouter").with_ansi(false);
    #[cfg(not(target_os = "android"))]
    tracing_subscriber::fmt::layer().with_writer(std::io::stderr)
}

/// What is logged unless `RUST_LOG` says otherwise.
pub fn log_filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        "localrouter=info,lr_core=info,lr_mcp=info,lr_server=info,lr_providers=info,\
         lr_clients=info,lr_router=info"
            .into()
    })
}
