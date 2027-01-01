//! LocalRouter without a UI.
//!
//! [`Core`] is a complete running LocalRouter: gateway, proxies, providers,
//! MCP servers and background services. A host drives it through commands
//! ([`dispatch`]) and learns of changes through events
//! ([`host::AppHandle::attach_sink`]). The desktop app hosts one in its own
//! process; `localrouterd` hosts one for remote UIs.

pub mod api;
pub mod bridge;
pub mod commands;
pub mod control;
mod core;
pub mod dispatch;
pub mod host;
pub mod launcher;
pub mod lock;
pub mod passwords;
pub mod service;
mod startup;

pub use crate::core::{Core, StartError};

/// Version of this LocalRouter build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// This machine's name, as servers introduce themselves to UIs.
pub use api::host_name;
