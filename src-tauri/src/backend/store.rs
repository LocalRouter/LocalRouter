//! The servers this app can control, besides the one built into it.
//!
//! They belong to this app and machine, not to any server's configuration, so
//! they live in a file of their own. Access tokens are in the keychain.
//!
//! On Android a server can be turned off: it is then neither run nor connected
//! to. Three processes read and change that, so each server that is off has a
//! file of its own (see `Servers.kt`).

use std::path::{Path, PathBuf};

use lr_api_keys::keychain_trait::{CachedKeychain, KeychainStorage};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "ui-connection.yaml";
const KEYCHAIN_SERVICE: &str = "LocalRouter-Servers";
pub const BUILTIN: &str = "builtin";
/// In the home folder: a file for each server that is off, named after it.
#[cfg(target_os = "android")]
const OFF_DIR: &str = "servers-off";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerKind {
    /// Runs inside this app.
    Builtin,
    /// Another process of this user on this machine. It leaves its address
    /// and token in the config directory, so neither is saved here.
    Local,
    Remote,
}

/// As shown in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerEntry {
    pub id: String,
    pub name: String,
    pub kind: ServerKind,
    pub url: Option<String>,
    pub fingerprint: Option<String>,
    pub active: bool,
    /// Whether it may run and be connected to. Always, except on Android.
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    id: String,
    name: String,
    kind: ServerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Connections {
    /// The server in use, also after a restart.
    active: String,
    servers: Vec<Saved>,
}

impl Default for Connections {
    fn default() -> Self {
        Self {
            active: BUILTIN.into(),
            servers: Vec::new(),
        }
    }
}

pub struct ServerStore {
    path: PathBuf,
    connections: Mutex<Connections>,
    keychain: Result<CachedKeychain, String>,
    /// Where servers are marked as off. `None` where they cannot be.
    off: Option<PathBuf>,
}

#[cfg(target_os = "android")]
fn off_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(OFF_DIR))
}

#[cfg(not(target_os = "android"))]
fn off_dir() -> Option<PathBuf> {
    None
}

fn builtin() -> Saved {
    Saved {
        id: BUILTIN.into(),
        name: "Built-in server".into(),
        kind: ServerKind::Builtin,
        url: None,
        fingerprint: None,
    }
}

fn name_of(name: &str) -> Result<String, String> {
    match name.trim() {
        "" => Err("The server needs a name".into()),
        name => Ok(name.to_string()),
    }
}

impl ServerStore {
    pub fn open(config_dir: &Path) -> Self {
        let path = config_dir.join(FILE_NAME);
        let connections = match std::fs::read_to_string(&path) {
            Ok(text) => serde_yaml::from_str(&text).unwrap_or_else(|e| {
                tracing::error!("Ignoring unreadable {}: {e}", path.display());
                // Keep what may be repairable.
                let _ = std::fs::rename(&path, path.with_extension("yaml.invalid"));
                Connections::default()
            }),
            Err(_) => Connections::default(),
        };
        // Its own file: see `auto_or_file`.
        let keychain = CachedKeychain::auto_or_file(config_dir.join("ui-secrets.json"));
        Self {
            path,
            connections: Mutex::new(connections),
            keychain: keychain.map_err(|e| e.to_string()),
            off: off_dir(),
        }
    }

    fn keychain(&self) -> Result<&CachedKeychain, String> {
        self.keychain.as_ref().map_err(Clone::clone)
    }

    /// Apply `edit` and write the result, or change nothing.
    fn edit<T>(
        &self,
        edit: impl FnOnce(&mut Connections) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut connections = self.connections.lock();
        let mut edited = connections.clone();
        let result = edit(&mut edited)?;
        let yaml = serde_yaml::to_string(&edited).map_err(|e| e.to_string())?;
        let write = || {
            std::fs::create_dir_all(self.path.parent().unwrap_or(Path::new(".")))?;
            lr_utils::fs::write_atomically(&self.path, yaml.as_bytes())
        };
        write().map_err(|e| format!("Cannot save {}: {e}", self.path.display()))?;
        *connections = edited;
        Ok(result)
    }

    /// The built-in server first, then in the order they were added.
    pub fn list(&self) -> Vec<ServerEntry> {
        let connections = self.connections.lock();
        std::iter::once(&builtin())
            .chain(&connections.servers)
            .map(|saved| self.entry(saved, &connections))
            .collect()
    }

    pub fn builtin(&self) -> ServerEntry {
        self.list().swap_remove(0)
    }

    pub fn find(&self, id: &str) -> Option<ServerEntry> {
        self.list().into_iter().find(|entry| entry.id == id)
    }

    /// The server to use; the built-in one if the chosen one is gone.
    pub fn active(&self) -> ServerEntry {
        let list = self.list();
        let active = list.iter().find(|entry| entry.active);
        ServerEntry {
            active: true,
            ..active.unwrap_or(&list[0]).clone()
        }
    }

    fn is_enabled(&self, id: &str) -> bool {
        !self.off.as_ref().is_some_and(|off| off.join(id).exists())
    }

    /// Turn a server on or off. It is up to the caller to start or stop it.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let off = self.off.as_ref();
        let off = off.ok_or("Servers cannot be turned off here")?;
        self.find(id).ok_or("There is no such server")?;
        let mark = off.join(id);
        let result = if enabled {
            match std::fs::remove_file(&mark) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            }
        } else {
            std::fs::create_dir_all(off).and_then(|()| std::fs::write(&mark, ""))
        };
        result.map_err(|e| format!("Cannot save {}: {e}", mark.display()))
    }

    pub fn set_active(&self, id: &str) -> Result<(), String> {
        self.edit(|connections| {
            connections.active = id.to_string();
            Ok(())
        })
    }

    pub fn token(&self, id: &str) -> Result<Option<String>, String> {
        self.keychain()?
            .get(KEYCHAIN_SERVICE, id)
            .map_err(|e| format!("Cannot read the access token: {e}"))
    }

    fn store_token(&self, id: &str, token: &str) -> Result<(), String> {
        self.keychain()?
            .store(KEYCHAIN_SERVICE, id, token.trim())
            .map_err(|e| format!("Cannot save the access token: {e}"))
    }

    pub fn add_remote(
        &self,
        name: &str,
        url: &str,
        token: &str,
        fingerprint: Option<String>,
    ) -> Result<ServerEntry, String> {
        let saved = Saved {
            id: uuid::Uuid::new_v4().to_string(),
            name: name_of(name)?,
            kind: ServerKind::Remote,
            url: Some(url.to_string()),
            fingerprint,
        };
        self.store_token(&saved.id, token)?;
        self.edit(|connections| {
            connections.servers.push(saved.clone());
            Ok(self.entry(&saved, connections))
        })
        .inspect_err(|_| self.delete_token(&saved.id))
    }

    /// The entry for the server process on this machine, added if missing.
    pub fn add_local(&self, name: &str) -> Result<ServerEntry, String> {
        if let Some(existing) = self.local() {
            return Ok(existing);
        }
        let saved = Saved {
            id: uuid::Uuid::new_v4().to_string(),
            name: name_of(name)?,
            kind: ServerKind::Local,
            url: None,
            fingerprint: None,
        };
        self.edit(|connections| {
            connections.servers.push(saved.clone());
            Ok(self.entry(&saved, connections))
        })
    }

    pub fn local(&self) -> Option<ServerEntry> {
        let list = self.list();
        list.into_iter().find(|e| e.kind == ServerKind::Local)
    }

    /// Change an entry. Without a `token` the stored one stays.
    pub fn update(
        &self,
        id: &str,
        name: &str,
        url: &str,
        token: Option<&str>,
        fingerprint: Option<String>,
    ) -> Result<ServerEntry, String> {
        let name = name_of(name)?;
        let known = self.find(id).filter(|e| e.kind != ServerKind::Builtin);
        let known = known.ok_or("There is no such server")?;
        let remote = known.kind == ServerKind::Remote;
        if let Some(token) = token.filter(|token| remote && !token.trim().is_empty()) {
            self.store_token(id, token)?;
        }
        self.edit(|connections| {
            let saved = connections.servers.iter_mut().find(|s| s.id == id);
            let saved = saved.ok_or("There is no such server")?;
            saved.name = name;
            if remote {
                saved.url = Some(url.to_string());
                saved.fingerprint = fingerprint;
            }
            let saved = saved.clone();
            Ok(self.entry(&saved, connections))
        })
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        self.edit(|connections| {
            if connections.active == id {
                return Err("Switch to another server before removing this one".into());
            }
            let before = connections.servers.len();
            connections.servers.retain(|saved| saved.id != id);
            if connections.servers.len() == before {
                return Err("There is no such server".into());
            }
            Ok(())
        })?;
        self.delete_token(id);
        if let Some(off) = &self.off {
            let _ = std::fs::remove_file(off.join(id));
        }
        Ok(())
    }

    fn delete_token(&self, id: &str) {
        if let Ok(keychain) = self.keychain() {
            // A local server has none.
            let _ = keychain.delete(KEYCHAIN_SERVICE, id);
        }
    }

    fn entry(&self, saved: &Saved, connections: &Connections) -> ServerEntry {
        ServerEntry {
            id: saved.id.clone(),
            name: saved.name.clone(),
            kind: saved.kind,
            url: saved.url.clone(),
            fingerprint: saved.fingerprint.clone(),
            active: connections.active == saved.id,
            enabled: self.is_enabled(&saved.id),
        }
    }
}

/// A store whose credentials are in a file and whose servers can be off.
#[cfg(test)]
pub(crate) fn test_store(dir: &Path) -> ServerStore {
    ServerStore {
        keychain: CachedKeychain::file(dir.join("secrets.json")).map_err(|e| e.to_string()),
        off: Some(dir.join("servers-off")),
        ..ServerStore::open(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::test_store as store;
    use super::*;

    #[test]
    fn a_server_stays_off_until_it_is_turned_on_or_removed() {
        let dir = tempfile::tempdir().unwrap();
        let servers = store(dir.path());
        let home = servers.add_remote("Home", "https://home", "token", None);
        let home = home.unwrap();
        assert!(home.enabled && servers.builtin().enabled);
        for id in [BUILTIN, &home.id] {
            servers.set_enabled(id, false).unwrap();
            servers.set_enabled(id, false).unwrap();
        }
        // Another process sees it, and one that is on again.
        let other = store(dir.path());
        assert!(other.list().iter().all(|entry| !entry.enabled));
        assert!(!other.active().enabled);
        other.set_enabled(BUILTIN, true).unwrap();
        other.set_enabled(BUILTIN, true).unwrap();
        assert!(servers.builtin().enabled);

        servers.remove(&home.id).unwrap();
        assert!(!dir.path().join("servers-off").join(&home.id).exists());
        assert!(servers.set_enabled(&home.id, false).is_err());
        let elsewhere = ServerStore {
            off: None,
            ..store(dir.path())
        };
        assert!(elsewhere.set_enabled(BUILTIN, false).is_err());
    }

    #[test]
    fn servers_survive_a_restart_without_their_token_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let servers = store(dir.path());
        assert_eq!(servers.active().kind, ServerKind::Builtin);
        let added = servers
            .add_remote("Home", "https://home:3627", " token ", Some("AB".into()))
            .unwrap();
        servers.set_active(&added.id).unwrap();

        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert!(!text.contains("token"));
        let servers = store(dir.path());
        let active = servers.active();
        assert_eq!((active.id.as_str(), active.active), (&*added.id, true));
        assert_eq!(active.url.as_deref(), Some("https://home:3627"));
        assert_eq!(servers.token(&added.id).unwrap().unwrap(), "token");
        assert_eq!(servers.list().len(), 2);
    }

    #[test]
    fn an_update_keeps_the_token_unless_given_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let servers = store(dir.path());
        let id = servers
            .add_remote("A", "https://a", "one", None)
            .unwrap()
            .id;
        servers.update(&id, "B", "https://b", None, None).unwrap();
        assert_eq!(servers.token(&id).unwrap().unwrap(), "one");
        let entry = servers
            .update(&id, "B", "https://b", Some("two"), Some("CD".into()))
            .unwrap();
        assert_eq!(
            (entry.name.as_str(), entry.fingerprint),
            ("B", Some("CD".into()))
        );
        assert_eq!(servers.token(&id).unwrap().unwrap(), "two");
        assert!(servers.update(&id, " ", "https://b", None, None).is_err());
        assert!(servers.update(BUILTIN, "X", "", None, None).is_err());
    }

    #[test]
    fn the_active_server_cannot_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let servers = store(dir.path());
        let id = servers
            .add_remote("A", "https://a", "one", None)
            .unwrap()
            .id;
        servers.set_active(&id).unwrap();
        assert!(servers.remove(&id).is_err());
        servers.set_active(BUILTIN).unwrap();
        servers.remove(&id).unwrap();
        assert_eq!(servers.token(&id).unwrap(), None);
        assert!(servers.remove(&id).is_err());
        assert!(servers.remove(BUILTIN).is_err());
    }

    #[test]
    fn there_is_one_local_server_and_a_missing_choice_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let servers = store(dir.path());
        let first = servers.add_local("This computer").unwrap();
        assert_eq!(servers.add_local("Again").unwrap(), first);
        // Only the name of a local server can change.
        let renamed = servers.update(&first.id, "Mac", "https://x", Some("t"), None);
        assert_eq!(renamed.unwrap().url, None);
        servers.set_active("gone").unwrap();
        assert_eq!(servers.active().id, BUILTIN);

        std::fs::write(dir.path().join(FILE_NAME), "servers: 5").unwrap();
        assert_eq!(store(dir.path()).list().len(), 1);
        assert!(dir.path().join("ui-connection.yaml.invalid").exists());
    }
}
