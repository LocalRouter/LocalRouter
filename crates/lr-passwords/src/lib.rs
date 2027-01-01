//! Password managers, as LocalRouter offers them to MCP clients.
//!
//! A [`PasswordManager`] talks to one signed-in account, mostly through the
//! official program of its maker. A [`Connection`] adds what is the same for
//! all of them: one prompt for everyone who waits for a locked vault, when it
//! locks again, and searching.
//!
//! What is secret comes as a [`SecretField`], which cannot be printed or
//! serialized. Only whoever puts a reference in its place can read it.

mod bitwarden;
mod connection;
mod draft;
mod keepass;
mod keeper;
mod kinds;
mod lastpass;
mod manager;
mod model;
mod onepassword;
mod program;
mod protonpass;
mod search;
mod secret;
mod stored;
mod system;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod terminal;
/// Phones start no other programs.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[path = "no_terminal.rs"]
mod terminal;
mod totp;

pub use connection::{
    Answer, Connection, Host, Requester, SearchResult, State, Status, UnlockRequest,
};
pub use draft::{generate_password, Draft, Writes, PASSWORD_LENGTH, PASSWORD_LENGTHS};
pub use kinds::{create, kind, kinds, Field, Form, Kind};
pub use manager::{Account, Error, FormValues, PasswordManager, Result, SignInStep, Unlock};
pub use model::{FieldValue, Item, ItemField, ItemKind, ItemSummary};
pub use secret::SecretField;
pub use system::{RealSystem, System};

/// Whether a program is where programs usually are.
pub async fn is_installed(program: &'static str) -> bool {
    tokio::task::spawn_blocking(move || program::find(program).is_some())
        .await
        .unwrap_or(false)
}
