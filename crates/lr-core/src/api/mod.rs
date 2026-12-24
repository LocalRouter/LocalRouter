//! The control API: what [`crate::dispatch`] and the event sinks are to a UI
//! in this process, over HTTP for UIs elsewhere. `lr-control` holds the
//! protocol and the client.
//!
//! It has its own listener, apart from the gateway: apps that may use models
//! must not thereby reach the controls. Every request but `ping` and the
//! browser UI's files carries a token, and a token carries grants. Tokens are
//! 256 random bits, so guessing needs no throttling.

mod events;
mod gateway;
mod grants;
mod listener;
mod routes;
pub mod settings;
mod tls;
mod ui;

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use lr_config::{ConfigManager, ControlConfig, ControlTls, ControlToken};
use lr_control::Grant;
use parking_lot::{Mutex, RwLock};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

use crate::host::AppHandle;
use listener::{Listen, Running};
pub use routes::host_name;
pub use ui::{UiAssets, UiFile};

/// What the host decides about the control API, over the settings.
#[derive(Clone, Default)]
pub struct ControlOptions {
    /// Always listen, because nothing else can control this server.
    pub required: bool,
    pub host: Option<IpAddr>,
    pub port: Option<u16>,
    pub tls: Option<ControlTls>,
    /// The browser UI to serve.
    pub ui: Option<Arc<dyn UiAssets>>,
}

/// Where the API can be reached, and why not.
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// For UIs on other machines, when it listens for them.
    pub urls: Vec<String>,
    /// Chosen addresses this machine does not have yet.
    pub waiting: Vec<IpAddr>,
    pub fingerprint: Option<String>,
    pub error: Option<String>,
}

/// The holder of a valid token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Caller {
    /// Of the token; `None` for the UI on this machine that read the
    /// endpoint file.
    pub id: Option<String>,
    pub name: String,
    pub grants: Vec<Grant>,
}

impl Caller {
    fn may(&self, needed: &[Grant]) -> bool {
        needed
            .iter()
            .all(|grant| *grant == Grant::Read || self.grants.contains(grant))
    }
}

pub struct ControlApi {
    app: AppHandle,
    config: ConfigManager,
    pub(crate) options: ControlOptions,
    running: tokio::sync::Mutex<Option<Running>>,
    status: RwLock<Status>,
    /// Hash of the token in the endpoint file.
    local_token_hash: String,
    local_token: String,
    tokens: RwLock<Vec<ControlToken>>,
    /// Changes when a token may no longer be valid.
    tokens_changed: watch::Sender<()>,
    last_used: Mutex<HashMap<String, DateTime<Utc>>>,
}

pub(crate) fn new_token() -> anyhow::Result<String> {
    let random = lr_utils::crypto::generate_api_key()?;
    Ok(format!("lrc-{}", random.trim_start_matches("lr-")))
}

pub(crate) fn token_hash(token: &str) -> String {
    lr_utils::crypto::sha256_hex(token.as_bytes())
}

impl ControlApi {
    pub(crate) fn new(
        app: AppHandle,
        config: ConfigManager,
        options: ControlOptions,
    ) -> anyhow::Result<Arc<Self>> {
        let local_token = new_token()?;
        let tokens = config.get().control.tokens;
        Ok(Arc::new(Self {
            app,
            config,
            options,
            running: tokio::sync::Mutex::new(None),
            status: RwLock::default(),
            local_token_hash: token_hash(&local_token),
            local_token,
            tokens: RwLock::new(tokens),
            tokens_changed: watch::Sender::new(()),
            last_used: Mutex::default(),
        }))
    }

    /// The settings with the host's overrides applied.
    pub(crate) fn effective(&self) -> ControlConfig {
        let mut config = self.config.get().control;
        config.enabled |= self.options.required;
        if let Some(host) = self.options.host {
            config.host = host.to_string();
            config.additional_hosts.clear();
        }
        if let Some(port) = self.options.port {
            config.port = port;
        }
        if let Some(tls) = self.options.tls {
            config.tls = tls;
        }
        config
    }

    pub fn status(&self) -> Status {
        self.status.read().clone()
    }

    /// Bring the listener and the accepted tokens in line with the settings.
    pub async fn sync(self: &Arc<Self>) -> Result<(), String> {
        let config = self.effective();
        {
            let mut tokens = self.tokens.write();
            if *tokens != config.tokens {
                *tokens = config.tokens.clone();
                self.tokens_changed.send_replace(());
            }
        }

        let mut running = self.running.lock().await;
        let wanted = if config.enabled {
            Listen::from_config(&config).map(Some)
        } else {
            Ok(None)
        };
        let wanted = wanted.inspect_err(|error| self.status.write().error = Some(error.clone()))?;
        if running.as_ref().map(|r| &r.listen) == wanted.as_ref() {
            // An earlier attempt may have failed.
            self.status.write().error = None;
            return Ok(());
        }
        if let Some(old) = running.take() {
            old.stop();
        }
        let result = match wanted {
            Some(listen) => listener::start(self.clone(), listen).await.map(Some),
            None => Ok(None),
        };
        match result {
            Ok(started) => {
                *self.status.write() = started
                    .as_ref()
                    .map(|started| started.status.clone())
                    .unwrap_or_default();
                *running = started;
                Ok(())
            }
            Err(e) => {
                let error = format!("{e:#}");
                *self.status.write() = Status {
                    error: Some(error.clone()),
                    ..Status::default()
                };
                Err(error)
            }
        }
    }

    /// An address became available while listening on others.
    fn listening(&self, status: Status) {
        *self.status.write() = status;
        let _ = self.app.emit(settings::CHANGED, ());
    }

    pub(crate) async fn stop(&self) {
        if let Some(running) = self.running.lock().await.take() {
            running.stop();
        }
        *self.status.write() = Status::default();
    }

    /// Who `token` belongs to. The endpoint file's token works from this
    /// machine only.
    pub(crate) fn authenticate(&self, token: &str, peer: IpAddr) -> Option<Caller> {
        let hash = token_hash(token);
        let matches = |other: &str| bool::from(hash.as_bytes().ct_eq(other.as_bytes()));
        if matches(&self.local_token_hash) {
            return Listen::is_this_machine(peer).then(|| Caller {
                id: None,
                name: "this machine".into(),
                grants: Grant::ALL.to_vec(),
            });
        }
        let tokens = self.tokens.read();
        let token = tokens.iter().find(|token| matches(&token.hash))?;
        self.last_used.lock().insert(token.id.clone(), Utc::now());
        let mut grants: Vec<Grant> = token
            .grants
            .iter()
            .filter_map(|name| Grant::parse(name))
            .collect();
        if !grants.contains(&Grant::Read) {
            grants.push(Grant::Read);
        }
        Some(Caller {
            id: Some(token.id.clone()),
            name: token.name.clone(),
            grants,
        })
    }

    fn last_used(&self, token_id: &str) -> Option<DateTime<Utc>> {
        self.last_used.lock().get(token_id).copied()
    }
}

/// Follow edits of the settings, whoever makes them.
pub(crate) fn follow_config(api: &Arc<ControlApi>) {
    let changed = Arc::new(tokio::sync::Notify::new());
    let notify = changed.clone();
    api.app
        .listen("config-changed", move |_| notify.notify_one());
    let api = api.clone();
    tokio::spawn(async move {
        loop {
            changed.notified().await;
            let before = api.status().error;
            if let Err(e) = api.sync().await {
                if before.as_ref() != Some(&e) {
                    tracing::error!("Remote control is unavailable: {e}");
                }
            }
        }
    });
}
