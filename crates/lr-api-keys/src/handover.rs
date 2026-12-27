//! Bringing the desktop app's credentials to where a background service finds
//! them.
//!
//! On Linux release builds keep them in the kernel's keyring. It belongs to
//! the login session, so a service does not see it reliably, and it is empty
//! after a restart. They are copied to the secrets file once; from then on the
//! app uses the file too. The keychains of the other systems are shared by all
//! programs of the user.

use std::path::Path;

use lr_types::AppResult;

/// Next to the secrets file once that is where credentials belong. The secrets
/// file alone does not say so: one can be left from a copied development
/// folder, older than what is in the keyring.
const MARKER: &str = "secrets-in-file";

/// Whether credentials belong into `secrets_file` instead of the keyring.
/// Android has none, and keeps the files of an app from all others.
pub fn uses_file(secrets_file: &Path) -> bool {
    cfg!(target_os = "android") || cfg!(target_os = "linux") && is_marked(secrets_file)
}

fn is_marked(secrets_file: &Path) -> bool {
    secrets_file.with_file_name(MARKER).exists()
}

/// Copy the credentials in the kernel's keyring to the secrets file, unless
/// they are there already. Nothing may use them meanwhile.
pub fn to_file() -> AppResult<()> {
    // Development builds always use the file.
    #[cfg(all(target_os = "linux", not(debug_assertions)))]
    if std::env::var_os("LOCALROUTER_KEYCHAIN").is_none() {
        keyring_to_file(Newer::Keyring)?;
    }
    Ok(())
}

/// The same for a server that was told to use the file and has: add what only
/// the keyring has. Without the mark this leaves, the app would take the file
/// for a forgotten one, move its contents to the keyring and delete it.
pub fn stay_in_file() -> AppResult<()> {
    #[cfg(all(target_os = "linux", not(debug_assertions)))]
    keyring_to_file(Newer::File)?;
    Ok(())
}

/// Which of two secrets with the same name is kept.
#[cfg(all(target_os = "linux", not(debug_assertions)))]
#[derive(Clone, Copy, PartialEq)]
enum Newer {
    /// A file from before the handover is a leftover.
    Keyring,
    File,
}

/// The credentials of LocalRouter's server among the keys the kernel lists,
/// as (service, account).
#[cfg_attr(any(not(target_os = "linux"), debug_assertions), allow(dead_code))]
fn entries(proc_keys: &str) -> Vec<(String, String)> {
    let entry = |line: &str| {
        // "<id> <flags> <usage> <expiry> <perm> <uid> <gid> user      keyring-rs:<account>@<service>: <size>"
        let (_, key) = line.split_once(" keyring-rs:")?;
        let (name, _size) = key.rsplit_once(": ")?;
        // Accounts may be mail addresses; services contain no "@".
        let (account, service) = name.rsplit_once('@')?;
        (service.starts_with("LocalRouter-")
            // The app's own, for the servers it connects to.
            && service != "LocalRouter-Servers"
            // Read as a part of its secret.
            && !account.contains(crate::chunked::CHUNK_SEPARATOR))
        .then(|| (service.to_string(), account.to_string()))
    };
    let mut entries: Vec<_> = proc_keys.lines().filter_map(entry).collect();
    entries.sort();
    entries.dedup();
    entries
}

#[cfg(all(target_os = "linux", not(debug_assertions)))]
fn keyring_to_file(newer: Newer) -> AppResult<()> {
    use std::collections::HashMap;

    use crate::keychain_trait::{
        redacted_secret_storage, system_redacted_secret_storage, FileKeychain, KeychainStorage,
        SystemKeychain,
    };
    use lr_types::AppError;

    /// Of the `redacted_secret_storage`.
    const REDACTED: &str = "LocalRouter-Redacted-Secrets-v1";

    let file = lr_utils::paths::secrets_file()?;
    if is_marked(&file) {
        return Ok(());
    }
    // Links the user's keys to this process, which only then lists them.
    let _ = SystemKeychain.get("LocalRouter-Clients", "");
    let listed = std::fs::read_to_string("/proc/keys")
        .map_err(|e| AppError::Internal(format!("Cannot list the stored credentials: {e}")))?;
    let mut secrets = HashMap::new();
    let mut redacted = Vec::new();
    for (service, account) in entries(&listed) {
        if service.starts_with(REDACTED) {
            let storage = system_redacted_secret_storage()?;
            if let Some(secret) = storage.get(REDACTED, &account)? {
                redacted.push((account, secret));
            }
        } else if let Some(secret) = SystemKeychain.get(&service, &account)? {
            secrets.insert((service, account), secret);
        }
    }
    tracing::info!(
        "Copying {} credentials to {}",
        secrets.len(),
        file.display()
    );
    FileKeychain::new(file.clone())?.store_all(secrets, newer == Newer::Keyring)?;
    // Last, so an interrupted copy starts over: from now on the file is used.
    std::fs::write(file.with_file_name(MARKER), [])
        .map_err(|e| AppError::Internal(format!("Cannot keep credentials in a file: {e}")))?;
    let storage = redacted_secret_storage();
    for (account, secret) in redacted {
        if newer == Newer::Keyring || storage.get(REDACTED, &account)?.is_none() {
            storage.store(REDACTED, &account, &secret)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secrets_file_left_from_before_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secrets.json");
        std::fs::write(&file, "{}").unwrap();
        assert!(!uses_file(&file));
        std::fs::write(dir.path().join(MARKER), []).unwrap();
        assert!(is_marked(&file));
        assert_eq!(uses_file(&file), cfg!(target_os = "linux"));
    }

    #[test]
    fn only_whole_credentials_of_the_server_are_copied() {
        let listed = "\
0a1b2c3d I--Q---     2 perm 3f010000  1000  1000 user      keyring-rs:openai@LocalRouter-Providers: 51
0a1b2c3e I--Q---     2 perm 3f010000  1000  1000 user      keyring-rs:me@home.org@LocalRouter-McpServers: 12
0a1b2c3f I--Q---     1   2d 3f010000  1000  1000 user      keyring-rs:claude#localrouter-chunk-1@LocalRouter-ProviderTokens: 32000
0a1b2c40 I--Q---     1   2d 3f010000  1000  1000 user      keyring-rs:claude@LocalRouter-ProviderTokens: 58
0a1b2c41 I--Q---     1 perm 3f010000  1000  1000 user      keyring-rs:x@Another App: 5
0a1b2c44 I--Q---     1 perm 3f010000  1000  1000 user      keyring-rs:1-2-3@LocalRouter-Servers: 47
0a1b2c42 I--Q---     4 perm 1f3f0000  1000 65534 keyring   _uid.1000: empty
0a1b2c43 I--Q---     2 perm 3f010000  1000  1000 user      keyring-rs:openai@LocalRouter-Providers: 51
";
        let pair = |service: &str, account: &str| (service.to_string(), account.to_string());
        assert_eq!(
            entries(listed),
            [
                pair("LocalRouter-McpServers", "me@home.org"),
                pair("LocalRouter-ProviderTokens", "claude"),
                pair("LocalRouter-Providers", "openai"),
            ]
        );
    }
}
