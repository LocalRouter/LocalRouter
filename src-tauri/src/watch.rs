//! Stays connected to every server that is on and says what the phone's
//! notifications show: the state of each server, and requests that wait for an
//! approval, which can be answered there.
//!
//! On Android this runs in a process of its own (`WatchService.kt`), without
//! the app. The app's own connection is in [`crate::backend`].

mod cards;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use lr_control::{Client, ClientError, EventOptions, InvokeError, Target};
use lr_control::{HEARTBEAT_EVENT, RESYNC_EVENT};
use lr_core::control::approvals::{
    ApprovalClosed, ApprovalKind, ApprovalRequest, APPROVAL_CLOSED, APPROVAL_REQUESTED,
    FIREWALL_APPROVAL_ENDED,
};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use tracing::{info, warn};

use crate::backend::{target, ServerEntry, ServerKind, ServerStore};
pub use cards::{ApprovalCard, Message};
use cards::{Health, ProblemCard, ServerCard, State, Usage};

const HEALTH_CHANGED: &str = "health-status-changed";

/// A phone sleeps between heartbeats, and each one wakes it.
const EVENTS: EventOptions = EventOptions {
    tray: false,
    only: &[
        HEALTH_CHANGED,
        APPROVAL_REQUESTED,
        APPROVAL_CLOSED,
        FIREWALL_APPROVAL_ENDED,
    ],
    heartbeat_secs: 60,
};

/// How old the usage may become. It changes with every request, so a server
/// that said so each time would keep the phone awake.
const USAGE_AGE: Duration = Duration::from_secs(300);
/// The same when the user may be looking, as the screen was just turned on.
const USAGE_AGE_SEEN: Duration = Duration::from_secs(30);
/// Pause before reconnecting, doubled up to the second value.
const RETRY: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(120));
/// What is down for less long is not worth an interruption.
#[cfg_attr(not(target_os = "android"), expect(dead_code))]
const GRACE: Duration = Duration::from_secs(60);
/// The built-in server may just be starting.
const BUILTIN_PATIENCE: u32 = 4;

#[cfg(target_os = "android")]
pub fn init_logging() {
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
    tracing_subscriber::registry()
        .with(crate::log_filter())
        .with(crate::console_log())
        .init();
}

/// Shows what the watcher says. Must not block.
pub trait Board: Send + Sync + 'static {
    fn show(&self, message: Message);
}

/// Reads the servers as they are saved now.
type Open = Box<dyn Fn() -> ServerStore + Send + Sync>;

pub struct Watcher {
    /// Has one thread, so nothing is heard of a server once it is left.
    runtime: Handle,
    board: Box<dyn Board>,
    open: Open,
    /// How to enter the built-in server now.
    builtin: fn() -> Result<Target, ClientError>,
    grace: Duration,
    servers: Mutex<HashMap<String, Watched>>,
    approvals: Mutex<HashMap<Key, Shown>>,
    /// The server the app controls.
    active: Mutex<String>,
    /// The state shown of each server.
    states: Mutex<HashMap<String, ServerCard>>,
    /// The problems shown of each server.
    problems: Mutex<HashMap<String, ProblemCard>>,
    /// Connections that wait to try again do so now, and the others ask for the
    /// usage.
    retry: Notify,
    /// All connections start anew.
    anew: Notify,
}

struct Watched {
    server: Server,
    task: tokio::task::JoinHandle<()>,
}

/// What a connection depends on.
#[derive(Clone, PartialEq)]
struct Server {
    entry: ServerEntry,
    /// `None` for the built-in server, whose token is new each time it starts.
    target: Option<Result<Target, ClientError>>,
}

/// Server, kind and id of an approval request.
type Key = (String, ApprovalKind, String);

struct Shown {
    card: ApprovalCard,
    /// Without details it cannot be answered.
    complete: bool,
    /// It only informs of something that already happened.
    notice: bool,
    until: Option<Instant>,
}

impl Watcher {
    fn new(
        runtime: Handle,
        board: Box<dyn Board>,
        open: Open,
        builtin: fn() -> Result<Target, ClientError>,
        grace: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            runtime,
            board,
            open,
            builtin,
            grace,
            servers: Mutex::default(),
            approvals: Mutex::default(),
            active: Mutex::default(),
            states: Mutex::default(),
            problems: Mutex::default(),
            retry: Notify::new(),
            anew: Notify::new(),
        })
    }

    /// Of the servers saved on this phone.
    #[cfg(target_os = "android")]
    pub fn saved(runtime: Handle, board: Box<dyn Board>) -> Arc<Self> {
        let open = || {
            let dir = lr_utils::paths::config_dir().expect("the app has a data folder");
            ServerStore::open(&dir)
        };
        let builtin = crate::backend::local_target;
        Self::new(runtime, board, Box::new(open), builtin, GRACE)
    }

    /// Watch the servers that are on now, and only those. Call it on the
    /// runtime.
    pub fn refresh(self: &Arc<Self>) {
        let store = (self.open)();
        *self.active.lock() = store.active().id;
        let on = store.list().into_iter();
        let on = on.filter(|entry| entry.enabled && entry.kind != ServerKind::Local);
        let wanted: Vec<Server> = on
            .map(|entry| Server {
                target: (entry.kind == ServerKind::Remote).then(|| target(&store, &entry)),
                // Going to another server in the app changes nothing here.
                entry: ServerEntry {
                    active: false,
                    ..entry
                },
            })
            .collect();
        let mut servers = self.servers.lock();
        servers.retain(|id, watched| {
            let same = wanted.contains(&watched.server);
            if !same {
                watched.task.abort();
                self.forget_approvals(id);
                self.states.lock().remove(id);
                self.problems.lock().remove(id);
            }
            same
        });
        self.board.show(Message::Servers {
            ids: wanted
                .iter()
                .map(|server| server.entry.id.clone())
                .collect(),
        });
        for server in wanted {
            servers.entry(server.entry.id.clone()).or_insert_with(|| {
                info!("Watching {}", server.entry.name);
                let task = self.runtime.spawn(self.clone().watch(server.clone()));
                Watched { server, task }
            });
        }
        drop(servers);
        self.retry.notify_waiters();
    }

    /// Try again now, and look at the usage again. `anew`: also where the connection seems fine, as after a
    /// change of the network.
    pub fn retry(&self, anew: bool) {
        if anew {
            self.anew.notify_waiters();
        }
        self.retry.notify_waiters();
    }

    async fn watch(self: Arc<Self>, server: Server) {
        let entry = &server.entry;
        let patience = match entry.kind {
            ServerKind::Builtin => BUILTIN_PATIENCE,
            _ => 0,
        };
        self.show_state(cards::connecting(entry));
        let mut pause = RETRY.0;
        let mut failures = 0;
        let mut lost_at = Instant::now();
        let mut state = State::new(self.grace);
        loop {
            let mut attached = false;
            let error = tokio::select! {
                error = self.follow(&server, &mut state, &mut attached) => error,
                () = self.anew.notified(), if entry.kind == ServerKind::Remote => {
                    // The new network may take a moment.
                    tokio::time::sleep(RETRY.0).await;
                    (pause, failures) = (RETRY.0, 0);
                    continue;
                }
            };
            if attached {
                info!("Lost the connection to {}: {error}", entry.name);
                (pause, failures, lost_at) = (RETRY.0, 0, Instant::now());
            } else {
                failures += 1;
                if failures > patience {
                    self.show_state(cards::lost(entry, &error));
                }
                // Only the user can change that.
                let for_good = matches!(
                    error,
                    ClientError::Unauthorized | ClientError::Incompatible { .. }
                );
                if for_good {
                    pause = RETRY.1;
                }
                if for_good || lost_at.elapsed() >= self.grace {
                    self.show_problems(cards::unreachable(entry, &error));
                }
            }
            tokio::select! {
                () = tokio::time::sleep(pause) => pause = (pause * 2).min(RETRY.1),
                () = self.retry.notified() => pause = RETRY.0,
            }
        }
    }

    async fn connect(&self, server: &Server) -> Result<Client, ClientError> {
        let target = match &server.target {
            Some(target) => target.clone()?,
            None => (self.builtin)()?,
        };
        let client = Client::new(&target)?;
        client.info().await?;
        Ok(client)
    }

    /// Show what happens on the server until the connection breaks.
    async fn follow(&self, server: &Server, state: &mut State, attached: &mut bool) -> ClientError {
        let client = match self.connect(server).await {
            Ok(client) => client,
            Err(e) => return e,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let stream = client.events(EVENTS, move |event| {
            // Older servers send all of them.
            let name = &*event.event;
            if [HEARTBEAT_EVENT, RESYNC_EVENT].contains(&name) || EVENTS.only.contains(&name) {
                let _ = tx.send(event);
            }
        });
        let show = async {
            // Approvals do not wait for it.
            let mut usage = None;
            let mut asked = None;
            loop {
                let expiry = self.next_expiry(&server.entry.id);
                let settled = state.settles_in(SystemTime::now());
                let settled = settled.map(|left| Instant::now() + left);
                let next = expiry.into_iter().chain(settled).min();
                let event = tokio::select! {
                    event = rx.recv() => match event {
                        Some(event) => event,
                        // The stream says why.
                        None => return std::future::pending().await,
                    },
                    () = sleep_until(next) => {
                        self.drop_expired();
                        self.show_connected(server, state);
                        continue;
                    }
                    answer = async { usage.as_mut().expect("it is there").await }, if usage.is_some() => {
                        usage = None;
                        match answer {
                            Ok(usage) => state.usage = usage,
                            // Also when the token does not include it.
                            Err(e) => info!("No usage from {}: {e}", server.entry.name),
                        }
                        self.show_connected(server, state);
                        continue;
                    }
                    () = self.retry.notified(), if *attached => {
                        if is_older(asked, USAGE_AGE_SEEN) {
                            asked = Some(SystemTime::now());
                            usage = Some(Box::pin(load_usage(&client)));
                        }
                        continue;
                    }
                };
                let load = !*attached || event.event == RESYNC_EVENT;
                *attached = true;
                if load {
                    self.board.show(Message::Busy);
                    self.load(&client, server, state).await;
                } else if event.event != HEARTBEAT_EVENT {
                    self.board.show(Message::Busy);
                    self.event(&client, server, state, &event.event, event.payload.get())
                        .await;
                }
                // Also with a heartbeat: while the phone sleeps, no timer runs.
                self.show_connected(server, state);
                if load || is_older(asked, USAGE_AGE) {
                    asked = Some(SystemTime::now());
                    usage = Some(Box::pin(load_usage(&client)));
                }
            }
        };
        tokio::select! {
            error = stream => error,
            never = show => never,
        }
    }

    /// Everything that may have changed unnoticed.
    async fn load(&self, client: &Client, server: &Server, state: &mut State) {
        match call(client, "get_health_cache", Value::Null).await {
            Ok(Some(health)) => state.update(health),
            Ok(None) => {}
            Err(e) => warn!("No status from {}: {e}", server.entry.name),
        }
        let pending: Vec<ApprovalRequest> =
            match call(client, "list_pending_approvals", Value::Null).await {
                Ok(pending) => pending,
                Err(e) => {
                    // Also when the token does not include approvals.
                    info!("No approvals from {}: {e}", server.entry.name);
                    return;
                }
            };
        let id = &server.entry.id;
        let gone: Vec<Key> = {
            let approvals = self.approvals.lock();
            let here = approvals.keys().filter(|key| key.0 == *id);
            let waits = |key: &Key| {
                let mut pending = pending.iter();
                pending.any(|p| p.kind == key.1 && p.request_id == key.2)
            };
            here.filter(|key| !waits(key)).cloned().collect()
        };
        for key in gone {
            self.forget(&key);
        }
        for request in pending {
            self.announce(client, server, state, &request).await;
        }
    }

    async fn event(
        &self,
        client: &Client,
        server: &Server,
        state: &mut State,
        event: &str,
        payload: &str,
    ) {
        let key = |kind, request_id| (server.entry.id.clone(), kind, request_id);
        let result = match event {
            HEALTH_CHANGED => {
                serde_json::from_str::<Health>(payload).map(|health| state.update(health))
            }
            APPROVAL_REQUESTED => match serde_json::from_str(payload) {
                Ok(request) => {
                    self.announce(client, server, state, &request).await;
                    Ok(())
                }
                Err(e) => Err(e),
            },
            APPROVAL_CLOSED => serde_json::from_str::<ApprovalClosed>(payload)
                .map(|closed| self.forget(&key(closed.kind, closed.request_id))),
            FIREWALL_APPROVAL_ENDED => serde_json::from_str::<String>(payload)
                .map(|id| self.forget(&key(ApprovalKind::Firewall, id))),
            _ => Ok(()),
        };
        if let Err(e) = result {
            warn!("Unreadable {event} from {}: {e}", server.entry.name);
        }
    }

    /// Show a request for approval, once.
    async fn announce(
        &self,
        client: &Client,
        server: &Server,
        state: &State,
        request: &ApprovalRequest,
    ) {
        let id = server.entry.id.clone();
        let key = (id, request.kind, request.request_id.clone());
        let shown = self.approvals.lock().get(&key).map(|shown| shown.complete);
        if shown == Some(true) {
            return;
        }
        let details = match details(client, request.kind, &request.request_id).await {
            Ok(Some(details)) => details,
            // It was answered meanwhile.
            Ok(None) => return self.forget(&key),
            Err(e) => {
                warn!("No details of a request on {}: {e}", server.entry.name);
                if shown.is_some() {
                    return;
                }
                // Better to say little than nothing. They are asked for again
                // with the next connection.
                Value::Null
            }
        };
        let active = *self.active.lock() == server.entry.id;
        let card = cards::approval(&server.entry, active, request, &details, state);
        let seconds = card.seconds_left.map(Duration::from_secs);
        self.approvals.lock().insert(
            key,
            Shown {
                card: card.clone(),
                complete: !details.is_null(),
                notice: request.notify_only,
                until: seconds.map(|left| Instant::now() + left),
            },
        );
        self.board.show(Message::Approval(card));
    }

    fn forget(&self, key: &Key) {
        if self.approvals.lock().remove(key).is_some() {
            let (server, kind, request_id) = key.clone();
            self.board.show(Message::ApprovalGone {
                server,
                kind,
                request_id,
            });
        }
    }

    fn forget_approvals(&self, server: &str) {
        let keys = self.approvals.lock().keys().cloned().collect::<Vec<_>>();
        for key in keys.iter().filter(|key| key.0 == server) {
            self.forget(key);
        }
    }

    fn next_expiry(&self, server: &str) -> Option<Instant> {
        let approvals = self.approvals.lock();
        let here = approvals.iter().filter(|(key, _)| key.0 == server);
        here.filter_map(|(_, shown)| shown.until).min()
    }

    fn drop_expired(&self) {
        let now = Instant::now();
        let expired: Vec<Key> = {
            let approvals = self.approvals.lock();
            let expired = approvals
                .iter()
                .filter(|(_, shown)| shown.until.is_some_and(|until| until <= now));
            expired.map(|(key, _)| key.clone()).collect()
        };
        for key in expired {
            self.forget(&key);
        }
    }

    /// Show the state of a server, unless it is what is shown.
    fn show_state(&self, mut card: ServerCard) {
        let mut states = self.states.lock();
        if let Some(shown) = states.get(&card.id) {
            if shown.since.is_some() && card.since.is_some() {
                card.since = shown.since;
            }
            if *shown == card {
                return;
            }
        }
        states.insert(card.id.clone(), card.clone());
        self.board.show(Message::Server(card));
    }

    /// Show the problems of a server, unless they are what is shown.
    fn show_problems(&self, card: ProblemCard) {
        let mut problems = self.problems.lock();
        // What was shown before this process started stays until more is known.
        let known = problems.get(&card.server);
        if known == Some(&card) || (known.is_none() && card.keys.is_empty() && !card.complete) {
            return;
        }
        problems.insert(card.server.clone(), card.clone());
        self.board.show(Message::Problems(card));
    }

    fn show_connected(&self, server: &Server, state: &mut State) {
        state.settle(SystemTime::now());
        self.show_problems(cards::problems(&server.entry, state));
        let waiting = {
            let approvals = self.approvals.lock();
            let here = approvals
                .iter()
                .filter(|(key, shown)| key.0 == server.entry.id && !shown.notice);
            here.count()
        };
        self.show_state(cards::connected(&server.entry, state, waiting));
    }

    /// Send the answer the user gave in the notification of a request.
    pub async fn answer(&self, server: &str, kind: ApprovalKind, request_id: &str, action: &str) {
        let key = (server.to_string(), kind, request_id.to_string());
        let watched = self.servers.lock().get(server).map(|w| w.server.clone());
        let card = self.approvals.lock().get(&key).map(|s| s.card.clone());
        let (Some(server), Some(card)) = (watched, card) else {
            // It ended, or the system started this process anew, which asks
            // again for what still waits.
            self.board.show(Message::ApprovalGone {
                server: key.0,
                kind,
                request_id: key.2,
            });
            return;
        };
        self.board.show(Message::Busy);
        self.board.show(Message::Approval(
            card.with_note("Sending your answer…", false),
        ));
        // Its own connection: the other one may just have broken.
        let result = match self.connect(&server).await {
            Ok(client) => match submit(&client, kind, request_id, action).await {
                Err(e) => match details(&client, kind, request_id).await {
                    // Answered elsewhere, or too late.
                    Ok(None) => Ok(()),
                    _ => Err(e),
                },
                Ok(()) => Ok(()),
            },
            Err(e) => Err(e.to_string()),
        };
        match result {
            Ok(()) => self.forget(&key),
            Err(e) => {
                warn!("An answer did not reach {}: {e}", server.entry.name);
                // Unless it ended meanwhile.
                if self.approvals.lock().contains_key(&key) {
                    let note = format!("Not answered: {e}");
                    self.board
                        .show(Message::Approval(card.with_note(&note, true)));
                }
            }
        }
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn call<T: serde::de::DeserializeOwned>(
    client: &Client,
    command: &str,
    args: Value,
) -> Result<T, String> {
    let json = client.invoke(command, &args).await.map_err(|e| match e {
        InvokeError::Rejected(json) => serde_json::from_str(&json).unwrap_or(json),
        InvokeError::Client(e) => e.to_string(),
    })?;
    serde_json::from_str(&json).map_err(|e| format!("Unexpected answer to {command}: {e}"))
}

/// Whether `time` is longer ago than `age`, also counting the phone's sleep.
fn is_older(time: Option<SystemTime>, age: Duration) -> bool {
    // The clock may have been set back.
    let passed = time.and_then(|time| time.elapsed().ok());
    passed.is_none_or(|passed| passed >= age)
}

async fn load_usage(client: &Client) -> Result<Usage, String> {
    let (usage, settings) = tokio::join!(
        call::<Usage>(client, "get_usage_limits", Value::Null),
        call::<Value>(client, "get_tray_stats_settings", Value::Null),
    );
    let shows = settings.map(|settings| settings["config"]["usage_shows"].clone());
    let shows = shows.map(serde_json::from_value);
    let mut usage = usage?;
    usage.shows = shows.ok().and_then(Result::ok).unwrap_or_default();
    Ok(usage)
}

/// What a request is about, or `None` if it no longer waits.
async fn details(
    client: &Client,
    kind: ApprovalKind,
    request_id: &str,
) -> Result<Option<Value>, String> {
    let command = match kind {
        ApprovalKind::Firewall => "get_firewall_approval_details",
        ApprovalKind::Sampling => "get_sampling_approval_details",
        ApprovalKind::Elicitation => "get_elicitation_details",
    };
    let args = json!({ "requestId": request_id });
    match client.invoke(command, &args).await {
        Ok(json) => serde_json::from_str(&json).map_err(|e| e.to_string()),
        // The other two fail only for a request they do not know.
        Err(InvokeError::Rejected(_)) if kind != ApprovalKind::Firewall => Ok(None),
        Err(InvokeError::Rejected(json)) => Err(json),
        Err(InvokeError::Client(e)) => Err(e.to_string()),
    }
}

async fn submit(
    client: &Client,
    kind: ApprovalKind,
    request_id: &str,
    action: &str,
) -> Result<(), String> {
    // As the dialogs do.
    let (command, args) = match (kind, action) {
        (ApprovalKind::Firewall, "dismiss") => (
            "dismiss_firewall_notification",
            json!({ "requestId": request_id }),
        ),
        (ApprovalKind::Elicitation, _) => {
            ("cancel_elicitation", json!({ "requestId": request_id }))
        }
        (ApprovalKind::Firewall, _) => (
            "submit_firewall_approval",
            json!({ "requestId": request_id, "action": action }),
        ),
        (ApprovalKind::Sampling, _) => (
            "submit_sampling_approval",
            json!({ "requestId": request_id, "action": action }),
        ),
    };
    call::<Value>(client, command, args).await.map(drop)
}
