//! Password managers as built-in MCP servers.
//!
//! [`PasswordManagers`] keeps one [`Connection`] for each entry of the
//! configuration and offers it to clients as a virtual MCP server.

mod answer;
mod guard;
mod server;
mod write;

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use lr_api_keys::KeychainStorage;
use lr_config::{ConfigManager, PasswordManagerConfig};
use lr_mcp::gateway::firewall::{FirewallApprovalAction, PasswordUnlockDetails};
use lr_passwords::{Answer, Connection, Host, PasswordManager, System, UnlockRequest};
use lr_secret_scanner::known::Origin;
use lr_server::state::AppState;
use parking_lot::RwLock;
use zeroize::Zeroizing;

use crate::host::AppHandle;
use server::PasswordServer;
#[cfg(test)]
use server::TOOLS;
pub(crate) use server::{reveals, tools, Tool};

/// Emitted when a password manager was added, changed, locked or unlocked.
pub const CHANGED: &str = "password-managers-changed";
/// Of the sessions that are kept because a vault never locks.
const SESSION_SERVICE: &str = "LocalRouter-PasswordManagers";

/// Makes a manager of a kind; another one in tests.
type Create =
    dyn Fn(&PasswordManagerConfig) -> Result<Arc<dyn PasswordManager>, String> + Send + Sync;

pub struct PasswordManagers {
    app: AppHandle,
    state: Weak<AppState>,
    config: ConfigManager,
    create: Box<Create>,
    system: Arc<dyn System>,
    sessions: Arc<dyn KeychainStorage>,
    connections: RwLock<BTreeMap<String, Arc<Connection>>>,
    syncing: tokio::sync::Mutex<()>,
}

/// Where a password manager keeps what it stores itself.
pub(crate) fn own_dir(id: &str) -> Result<PathBuf, String> {
    let base = lr_utils::paths::config_dir().map_err(|e| e.to_string())?;
    // An id from an edited configuration must not lead somewhere else.
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("The id of the password manager is not valid".into());
    }
    Ok(base.join("password-managers").join(id))
}

/// Start what the configuration has, and keep up with its changes.
pub(crate) fn start(app: &AppHandle, state: &Arc<AppState>, config: ConfigManager) {
    let managers = PasswordManagers::new(
        app.clone(),
        state,
        config,
        Box::new(|config| {
            lr_passwords::create(&config.kind, &config.options, own_dir(&config.id)?)
                .map_err(|e| e.to_string())
        }),
        Arc::new(lr_passwords::RealSystem),
        lr_api_keys::keychain_trait::lazy_credential_storage(),
    );
    app.manage(managers.clone());
    let _ = state
        .password_use
        .set(Arc::new(guard::Guard::new(&managers, state)));
    managers.run();
}

impl PasswordManagers {
    fn new(
        app: AppHandle,
        state: &Arc<AppState>,
        config: ConfigManager,
        create: Box<Create>,
        system: Arc<dyn System>,
        sessions: Arc<dyn KeychainStorage>,
    ) -> Arc<Self> {
        Arc::new(Self {
            app,
            state: Arc::downgrade(state),
            config,
            create,
            system,
            sessions,
            connections: RwLock::default(),
            syncing: tokio::sync::Mutex::new(()),
        })
    }

    fn run(self: &Arc<Self>) {
        // Before any request: what it would hide is not hidden otherwise.
        self.expect_known_secrets();
        let managers = self.clone();
        self.app.runtime().spawn(async move {
            managers.sync().await;
            let resumed = managers.all().into_iter().map(|connection| {
                tokio::spawn(async move {
                    connection.resume().await;
                })
            });
            for resumed in resumed.collect::<Vec<_>>() {
                let _ = resumed.await;
            }
        });
        // `State` and its listeners live as long as the core does.
        let weak = Arc::downgrade(self);
        self.app.listen("config-changed", move |_| {
            if let Some(managers) = weak.upgrade() {
                managers.app.runtime().clone().spawn(async move {
                    managers.sync().await;
                });
            }
        });
        let weak = Arc::downgrade(self);
        self.app.runtime().spawn(async move {
            let mut every_second = tokio::time::interval(Duration::from_secs(1));
            every_second.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every_second.tick().await;
                let Some(managers) = weak.upgrade() else {
                    return;
                };
                for connection in managers.all() {
                    // Locking runs a program; the others do not wait for it.
                    tokio::spawn(async move { connection.tick().await });
                }
            }
        });
    }

    fn all(&self) -> Vec<Arc<Connection>> {
        self.connections.read().values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Result<Arc<Connection>, String> {
        let connection = self.connections.read().get(id).cloned();
        connection.ok_or_else(|| "This password manager is no longer set up".into())
    }

    /// While there is a password manager, references have to be looked for
    /// even before the first password is known.
    fn expect_known_secrets(&self) {
        if let Some(state) = self.state.upgrade() {
            let expected = !self.config.get().password_managers.is_empty();
            state.known_secrets.set_expected(expected);
        }
    }

    /// Make the connections what the configuration says.
    pub async fn sync(self: &Arc<Self>) {
        let _syncing = self.syncing.lock().await;
        let wanted = self.config.get().password_managers;
        self.expect_known_secrets();
        let mut ended = Vec::new();
        let mut changed = false;

        let ids: HashSet<_> = wanted.iter().map(|config| config.id.as_str()).collect();
        self.connections.write().retain(|id, connection| {
            let keep = ids.contains(id.as_str());
            if !keep {
                ended.push((connection.clone(), true));
            }
            keep
        });
        for config in &wanted {
            let current = self.connections.read().get(&config.id).cloned();
            let before = current.as_ref().map(|connection| connection.config());
            if before.as_ref() == Some(config) {
                continue;
            }
            changed = true;
            if let (Some(connection), Some(before)) = (&current, &before) {
                if before.kind == config.kind && before.options == config.options {
                    connection.set_config(config.clone());
                    if before.enabled && !config.enabled {
                        ended.push((connection.clone(), false));
                    } else if config.protect_all && !before.protect_all {
                        self.protect_all(connection.clone());
                    }
                    self.offer(connection.clone());
                    continue;
                }
                ended.push((connection.clone(), false));
            }
            let manager = match (self.create)(config) {
                Ok(manager) => manager,
                Err(error) => {
                    tracing::warn!("{} cannot be used: {error}", config.name);
                    self.connections.write().remove(&config.id);
                    self.withdraw(&config.id);
                    continue;
                }
            };
            let host = Arc::new(CoreHost {
                managers: Arc::downgrade(self),
                sessions: self.sessions.clone(),
            });
            let connection = Arc::new(Connection::new(
                config.clone(),
                manager,
                host,
                self.system.clone(),
            ));
            let connections = &self.connections;
            connections
                .write()
                .insert(config.id.clone(), connection.clone());
            self.offer(connection);
        }
        for (connection, gone) in ended {
            changed = true;
            let id = connection.config().id;
            if gone {
                self.withdraw(&id);
                connection.forget_session();
            }
            if connection.is_unlocked() {
                if let Err(error) = connection.lock("it is no longer used").await {
                    tracing::warn!("A password manager could not be locked: {error}");
                }
            }
        }
        if changed {
            if let Some(state) = self.state.upgrade() {
                state.mcp_gateway.notify_virtual_servers_changed().await;
            }
            self.announce();
        }
    }

    /// Before it is removed: a sign-in only LocalRouter has ends with it.
    pub(crate) async fn leave(&self, id: &str) {
        let Ok(dir) = own_dir(id) else {
            return;
        };
        if !dir.exists() {
            return;
        }
        if let Ok(connection) = self.get(id) {
            if let Err(error) = connection.sign_out().await {
                tracing::warn!("Could not sign out of a removed password manager: {error}");
            }
        }
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            tracing::warn!("Could not delete {}: {error}", dir.display());
        }
    }

    /// Offer a connection to clients, if it is on.
    fn offer(&self, connection: Arc<Connection>) {
        let config = connection.config();
        if !config.enabled {
            return self.withdraw(&config.id);
        }
        if let Some(state) = self.state.upgrade() {
            let server = PasswordServer::new(
                connection,
                self.config.clone(),
                state.known_secrets.clone(),
                self.references_for(),
                self.state.clone(),
            );
            state.mcp_gateway.register_virtual_server(Arc::new(server));
        }
    }

    /// Where the references of a client are kept, for calls that do not
    /// belong to a request with secrets of its own.
    fn references_for(&self) -> Arc<answer::References> {
        let state = self.state.clone();
        Arc::new(move |client: &str| {
            let state = state.upgrade()?;
            let vault = lr_secret_scanner::placeholders::Vault::for_client(
                lr_api_keys::keychain_trait::redacted_secret_storage(),
                client,
            );
            vault.set_restore_only();
            lr_server::attach_secret_monitor(&state, &vault, client, None);
            Some(Arc::new(vault) as _)
        })
    }

    fn withdraw(&self, id: &str) {
        if let Some(state) = self.state.upgrade() {
            state.mcp_gateway.unregister_virtual_server(id);
        }
    }

    fn announce(&self) {
        if let Err(error) = self.app.emit(CHANGED, ()) {
            tracing::error!("Failed to announce a change of a password manager: {error}");
        }
    }

    /// Add every secret of an unlocked vault to those that are always
    /// redacted.
    fn protect_all(&self, connection: Arc<Connection>) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let known = state.known_secrets.clone();
        self.app.runtime().spawn(async move {
            let config = connection.config();
            let result = match connection.secrets().await {
                Ok(secrets) => tokio::task::spawn_blocking(move || {
                    let secrets: Vec<_> = secrets
                        .iter()
                        .map(|(item, field, secret)| {
                            (
                                secret.expose_to_redact(),
                                Origin {
                                    source: config.id.clone(),
                                    item: item.clone(),
                                    field: field.clone(),
                                },
                            )
                        })
                        .collect();
                    known.add(&secrets).map(|added| added.len())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string())),
                Err(error) => Err(error.to_string()),
            };
            let name = connection.config().name;
            match result {
                Ok(count) => tracing::info!("{count} secrets of {name} are always redacted"),
                Err(error) => {
                    tracing::warn!("Not every secret of {name} is known for redaction: {error}")
                }
            }
        });
    }
}

struct CoreHost {
    managers: Weak<PasswordManagers>,
    sessions: Arc<dyn KeychainStorage>,
}

#[async_trait]
impl Host for CoreHost {
    async fn ask_unlock(&self, request: UnlockRequest) -> Answer {
        let state = self.managers.upgrade().and_then(|m| m.state.upgrade());
        let Some(state) = state else {
            return Answer::Refused;
        };
        let UnlockRequest {
            connection,
            account,
            requester,
            app,
            password,
            note,
        } = request;
        let kind = lr_passwords::kind(&connection.kind);
        let details = PasswordUnlockDetails {
            id: connection.id,
            name: connection.name,
            kind: connection.kind,
            account: account.name,
            server: account.server,
            app: app
                .then(|| kind.and_then(|kind| kind.app_unlock))
                .flatten()
                .map(Into::into),
            password: password.map(Into::into),
            note,
        };
        let firewall = state.mcp_gateway.firewall_manager.clone();
        let answer = firewall
            .request_password_unlock(
                requester.client_id,
                requester.client_name,
                requester.tool,
                details,
                Connection::ASK_FOR,
            )
            .await;
        match answer {
            FirewallApprovalAction::AllowOnce => Answer::UseApp,
            _ => Answer::Refused,
        }
    }

    fn load_session(&self, id: &str) -> Result<Option<Zeroizing<String>>, String> {
        let session = self.sessions.get(SESSION_SERVICE, id);
        Ok(session.map_err(|e| e.to_string())?.map(Zeroizing::new))
    }

    fn store_session(&self, id: &str, session: Option<&str>) -> Result<(), String> {
        match session {
            Some(session) => self.sessions.store(SESSION_SERVICE, id, session),
            None => self.sessions.delete(SESSION_SERVICE, id),
        }
        .map_err(|e| e.to_string())
    }

    fn changed(&self, id: &str) {
        let Some(managers) = self.managers.upgrade() else {
            return;
        };
        managers.announce();
        if let Ok(connection) = managers.get(id) {
            if connection.config().protect_all && connection.is_unlocked() {
                managers.protect_all(connection);
            }
        }
    }
}

#[cfg(test)]
mod tests;
