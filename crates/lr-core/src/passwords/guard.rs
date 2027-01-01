//! Decides who may use the references to passwords, and asks before that for
//! the password managers that are set to "Ask before a password is used".

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lr_config::{ConfigManager, McpMode, PasswordManagerConfig};
use lr_mcp::gateway::firewall::{FirewallApprovalAction, PasswordUseDetails};
use lr_passwords::Connection;
use lr_secret_scanner::known::{KnownSecrets, Origin};
use lr_secret_scanner::placeholders::{Use, UseGuard};
use lr_server::state::AppState;
use parking_lot::Mutex;

use super::server::GET_ITEM;
use super::PasswordManagers;

/// After the user said no, the same is not asked again for this long.
const REFUSED_FOR: Duration = Duration::from_secs(60);

/// A client and an item of a password manager.
type Key = (String, String, String);

#[derive(Clone, Copy)]
enum Decision {
    /// Until then, or until LocalRouter restarts.
    Allowed(Option<Instant>),
    Refused(Instant),
}

pub(super) struct Guard {
    managers: Weak<PasswordManagers>,
    state: Weak<AppState>,
    config: ConfigManager,
    known: Arc<KnownSecrets>,
    decisions: Mutex<HashMap<Key, Decision>>,
}

fn key(client: &str, origin: &Origin) -> Key {
    let Origin { source, item, .. } = origin;
    (client.into(), source.clone(), item.clone())
}

impl Guard {
    pub(super) fn new(managers: &Arc<PasswordManagers>, state: &Arc<AppState>) -> Self {
        Self {
            managers: Arc::downgrade(managers),
            state: Arc::downgrade(state),
            config: managers.config.clone(),
            known: state.known_secrets.clone(),
            decisions: Mutex::default(),
        }
    }

    /// Where the secret is from, if that is to be asked about. An error if
    /// that cannot be told.
    fn asked_about(&self, secret: &str) -> Result<Vec<(Origin, PasswordManagerConfig)>, String> {
        let config = self.config.get();
        let origins = self.known.origins_of(secret)?.into_iter();
        let asked = origins.filter_map(|origin| {
            let manager = config.password_manager(&origin.source)?;
            manager.ask_before_use.then(|| (origin, manager.clone()))
        });
        Ok(asked.collect())
    }

    fn decided(&self, client: &str, origin: &Origin) -> Option<bool> {
        let decisions = self.decisions.lock();
        let now = Instant::now();
        match decisions.get(&key(client, origin))? {
            Decision::Allowed(None) => Some(true),
            Decision::Allowed(Some(end)) => (now < *end).then_some(true),
            Decision::Refused(end) => (now < *end).then_some(false),
        }
    }
}

#[async_trait]
impl UseGuard for Guard {
    fn active(&self) -> bool {
        let config = self.config.get();
        config.password_managers.iter().any(|m| m.ask_before_use)
    }

    fn check(&self, client: &str, secret: &str) -> Use {
        let asked = match self.asked_about(secret) {
            Ok(asked) => asked,
            Err(error) => {
                tracing::warn!(
                    "It is not known whose password this is, so it is not used: {error}"
                );
                return Use::Refused;
            }
        };
        let mut decided = asked.iter().map(|(origin, _)| self.decided(client, origin));
        if asked.is_empty() {
            Use::Allowed
        } else if decided.clone().any(|decided| decided == Some(false)) {
            Use::Refused
        } else if decided.any(|decided| decided == Some(true)) {
            // The same password in two items is one password.
            Use::Allowed
        } else {
            Use::Ask
        }
    }

    fn shares(&self, client: &str, secret: &str) -> bool {
        let config = self.config.get();
        let Some(client) = config.clients.iter().find(|c| c.id == client) else {
            return false;
        };
        let sources = match self.known.sources_of(secret) {
            Ok(sources) => sources,
            Err(error) => {
                tracing::warn!("It is not known whose password this is: {error}");
                return false;
            }
        };
        sources.iter().any(|source| {
            let manager = config.password_manager(source);
            // Permissions are about MCP. A client without it has none to set.
            manager.is_some_and(|manager| manager.enabled)
                && (client.mcp_mode == McpMode::Off
                    || client
                        .mcp_permissions
                        .resolve_tool(source, GET_ITEM)
                        .is_enabled())
        })
    }

    async fn ask(&self, client: &str, secret: &str, tool: &str, context: &str) -> bool {
        // It may have been decided while another question was open.
        match self.check(client, secret) {
            Use::Allowed => return true,
            Use::Refused => return false,
            Use::Ask => {}
        }
        let asked = self.asked_about(secret).unwrap_or_default();
        let (Some((origin, manager)), Some(state)) =
            (asked.into_iter().next(), self.state.upgrade())
        else {
            return false;
        };
        let connection = self
            .managers
            .upgrade()
            .and_then(|m| m.get(&manager.id).ok());
        let name = match connection {
            Some(connection) => connection.find_name(&origin.item).await,
            None => None,
        };
        let details = PasswordUseDetails {
            id: manager.id,
            name: manager.name,
            kind: manager.kind,
            item: name.unwrap_or_else(|| format!("Item {}", origin.item)),
            field: origin.field.clone(),
        };
        let clients = self.config.get().clients;
        let client_name = clients
            .iter()
            .find(|c| c.id == client)
            .map_or_else(|| client.to_string(), |c| c.name.clone());
        let firewall = state.mcp_gateway.firewall_manager.clone();
        let answer = firewall
            .request_password_use(
                client.into(),
                client_name,
                tool.into(),
                context.into(),
                details,
                Connection::ASK_FOR,
            )
            .await;
        let after = |time| Instant::now() + time;
        let (allowed, decision) = match answer {
            FirewallApprovalAction::AllowOnce => (true, None),
            FirewallApprovalAction::Allow1Hour => {
                let end = after(Duration::from_secs(60 * 60));
                (true, Some(Decision::Allowed(Some(end))))
            }
            FirewallApprovalAction::AllowSession => (true, Some(Decision::Allowed(None))),
            _ => (false, Some(Decision::Refused(after(REFUSED_FOR)))),
        };
        if let Some(decision) = decision {
            let mut decisions = self.decisions.lock();
            decisions.insert(key(client, &origin), decision);
        }
        allowed
    }
}
