//! Keychain storage module
//!
//! Provides keychain storage functionality for securely storing secrets.
//! Used by the clients module to store client secrets.

mod chunked;
pub mod handover;
pub mod keychain_trait;
pub mod trace_signing;

pub use keychain_trait::{CachedKeychain, KeychainStorage, MockKeychain};

mod recovery_merge;
mod resilient;
