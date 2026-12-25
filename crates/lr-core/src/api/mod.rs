//! The control API: what [`crate::dispatch`] and the event sinks are to a UI
//! in this process, over HTTP for UIs elsewhere. `lr-control` holds the
//! protocol and the client.
//!
//! It answers under `/control` on the gateway's port, or on a port of its own.
//! Either way it is apart from the gateway: apps that may use models do not
//! thereby reach the controls. Every request but `ping` and the browser UI's
//! files carries a token, and a token carries grants. Tokens are 256 random
//! bits, so guessing needs no throttling. From other machines it takes
//! encrypted requests only, also where the gateway takes others.
//!
//! On the gateway's port it must outlast the gateway: a UI elsewhere can stop
//! the gateway, and then has to be able to start it again. So while the
//! gateway does not listen, the control API holds the port alone.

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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use lr_config::{ConfigManager, ControlConfig, ControlTls, ControlToken};
use lr_control::Grant;
use lr_server::{GatewaySockets, PortSharer};
use parking_lot::{Mutex, RwLock};
use subtle::ConstantTimeEq;
use tokio::sync::{watch, Notify};

use crate::host::AppHandle;
use listener::{Listen, Running, Service};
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

impl ControlOptions {
    /// The host gave it an address, which the gateway's port does not have.
    fn own_port(&self) -> bool {
        self.host.is_some() || self.port.is_some() || self.tls.is_some()
    }
}

/// What is known about the gateway's sockets.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Gateway {
    /// It is about to listen, and says when it does or could not.
    Starting,
    Listens(GatewaySockets),
    Off,
}

/// Where the API can be reached, and why not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    /// What answers on the gateway's port, if the API shares it.
    shared: RwLock<Option<Arc<Service>>>,
    gateway: RwLock<Gateway>,
    /// Stopped for good.
    closed: AtomicBool,
    status: RwLock<Status>,
    /// Hash of the token in the endpoint file.
    local_token_hash: String,
    local_token: String,
    tokens: RwLock<Vec<ControlToken>>,
    /// Changes when a token may no longer be valid.
    tokens_changed: watch::Sender<()>,
    last_used: Mutex<HashMap<String, DateTime<Utc>>>,
    /// The settings or the gateway's sockets changed.
    changed: Notify,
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
            shared: RwLock::default(),
            gateway: RwLock::new(Gateway::Starting),
            closed: AtomicBool::new(false),
            status: RwLock::default(),
            local_token_hash: token_hash(&local_token),
            local_token,
            tokens: RwLock::new(tokens),
            tokens_changed: watch::Sender::new(()),
            last_used: Mutex::default(),
            changed: Notify::new(),
        }))
    }

    /// The settings with the host's overrides applied.
    pub(crate) fn effective(&self) -> ControlConfig {
        let mut config = self.config.get().control;
        config.enabled |= self.options.required;
        config.separate |= self.options.own_port();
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
        if self.closed.load(Ordering::Relaxed) {
            return Ok(());
        }
        let wanted = if config.enabled {
            let listen = if config.separate {
                Listen::separate(&config)
            } else {
                let gateway = self.gateway.read().clone();
                match gateway {
                    Gateway::Starting => return Ok(()),
                    Gateway::Listens(sockets) => Ok(Listen::shared(sockets)),
                    Gateway::Off => Listen::instead_of_gateway(&self.config.get().server),
                }
            };
            listen.map(Some)
        } else {
            Ok(None)
        };
        let wanted = wanted.inspect_err(|error| self.status.write().error = Some(error.clone()))?;

        // The same address, so open connections and streams go on. Whether it
        // needs sockets for it can have changed.
        let same = matches!((&*running, &wanted), (Some(running), Some(wanted))
            if running.service.listen == *wanted);
        let result = match (running.take(), wanted) {
            (Some(old), Some(_)) if same => {
                let service = old.service.clone();
                let served = old.sockets.is_some() == self.needs_sockets(&service.listen);
                if served && !old.moved {
                    // An earlier attempt may have failed.
                    self.status.write().error = None;
                    *running = Some(old);
                    return Ok(());
                }
                if let Some(sockets) = old.sockets {
                    sockets.close().await;
                }
                self.open(service).await.map(Some)
            }
            (old, wanted) => {
                *self.shared.write() = None;
                if let Some(old) = old {
                    old.stop().await;
                }
                match wanted {
                    Some(listen) => self.serve(listen).await.map(Some),
                    None => Ok(None),
                }
            }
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
                *self.shared.write() = None;
                let error = format!("{e:#}");
                *self.status.write() = Status {
                    error: Some(error.clone()),
                    ..Status::default()
                };
                Err(error)
            }
        }
    }

    async fn serve(self: &Arc<Self>, listen: Listen) -> anyhow::Result<Running> {
        let service = Service::new(self, listen).await?;
        if service.listen.shared {
            *self.shared.write() = Some(service.clone());
        }
        self.open(service).await
    }

    async fn open(self: &Arc<Self>, service: Arc<Service>) -> anyhow::Result<Running> {
        listener::start(self.clone(), service.clone())
            .await
            .inspect_err(|_| service.end())
    }

    /// Whether the gateway's sockets do not do.
    fn needs_sockets(&self, listen: &Listen) -> bool {
        !listen.shared || *self.gateway.read() == Gateway::Off
    }

    /// An address became available while listening on others.
    fn listening(&self, status: Status) {
        *self.status.write() = status;
        let _ = self.app.emit(settings::CHANGED, ());
    }

    pub(crate) async fn stop(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let running = self.running.lock().await.take();
        *self.shared.write() = None;
        if let Some(running) = running {
            running.stop().await;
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

/// While the API shares the gateway's port.
#[async_trait::async_trait]
impl PortSharer for ControlApi {
    fn claim(&self, path: &str) -> Option<axum::Router> {
        let rest = path.strip_prefix(ui::PATH)?;
        if !rest.is_empty() && !rest.starts_with('/') {
            return None;
        }
        Some(self.shared.read().as_ref()?.router.clone())
    }

    fn tls(&self) -> Option<Arc<rustls::ServerConfig>> {
        self.shared.read().as_ref()?.tls()
    }

    async fn make_room(&self) {
        let mut running = self.running.lock().await;
        *self.gateway.write() = Gateway::Starting;
        if let Some(running) = running.as_mut().filter(|r| r.service.listen.shared) {
            if let Some(sockets) = running.sockets.take() {
                running.moved = true;
                sockets.close().await;
            }
        }
    }

    fn gateway_listens(&self, sockets: Option<GatewaySockets>) {
        *self.gateway.write() = match sockets {
            Some(sockets) => Gateway::Listens(sockets),
            None => Gateway::Off,
        };
        self.changed.notify_one();
    }
}

/// Follow edits of the settings, whoever makes them, and the gateway.
pub(crate) fn follow_config(api: &Arc<ControlApi>) {
    let notify = Arc::downgrade(api);
    api.app.listen("config-changed", move |_| {
        if let Some(api) = notify.upgrade() {
            api.changed.notify_one();
        }
    });
    let api = api.clone();
    tokio::spawn(async move {
        loop {
            api.changed.notified().await;
            let before = api.status();
            if let Err(e) = api.sync().await {
                if before.error.as_ref() != Some(&e) {
                    tracing::error!("Remote control is unavailable: {e}");
                }
            }
            if api.status() != before {
                let _ = api.app.emit(settings::CHANGED, ());
            }
        }
    });
}
