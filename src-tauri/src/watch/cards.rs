//! What the notifications say.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use chrono::Utc;
use lr_config::TrayUsageShows;
use lr_control::ClientError;
use lr_core::control::approvals::{ApprovalKind, ApprovalRequest};
use lr_core::control::tray_usage;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::{ConnectionState, ConnectionStatus, ServerEntry, ServerKind};

/// More lines than this do not fit in a notification.
const MAX_LINES: usize = 6;
/// Longer texts are cut by the system anyway.
const MAX_TEXT: usize = 600;

/// Read by `WatchService.kt`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// The servers that are watched. No others have notifications.
    Servers {
        ids: Vec<String>,
    },
    /// Always shown, so it only says whether there is a connection.
    Server(ServerCard),
    /// Shown while something is wrong.
    Problems(ProblemCard),
    Approval(ApprovalCard),
    /// The request needs no answer any more.
    ApprovalGone {
        server: String,
        kind: ApprovalKind,
        request_id: String,
    },
    /// More follows shortly: the phone should not fall asleep.
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Ok,
    Pending,
    /// The server answers, but its gateway does not run.
    Problem,
    Down,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerCard {
    pub id: String,
    pub name: String,
    pub tone: Tone,
    pub text: String,
    /// Shown instead of `text` until the notification is expanded.
    pub brief: Option<String>,
    /// Shown when the notification is expanded.
    pub lines: Vec<String>,
    /// Milliseconds since 1970, when the server went down.
    pub since: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProblemCard {
    pub server: String,
    /// What is wrong. Nothing is shown if it is empty.
    pub keys: Vec<String>,
    /// Problems not among `keys` are solved, except for those in `unknown`.
    /// Otherwise nothing is known of them.
    pub complete: bool,
    pub unknown: Vec<String>,
    /// The server cannot be reached.
    pub down: bool,
    pub title: String,
    pub text: String,
    /// Shown when the notification is expanded.
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Action {
    pub id: String,
    pub label: String,
    /// Lets something happen, so the phone has to be unlocked for it.
    pub unlock: bool,
}

/// A type of approval, as the dialogs of the app show it too.
#[derive(Deserialize)]
struct Type {
    title: String,
    /// Labels by the id of the action, in their order.
    actions: serde_json::Map<String, Value>,
}

impl Type {
    fn named(name: &str) -> &'static Self {
        static TYPES: LazyLock<HashMap<String, Type>> = LazyLock::new(|| {
            serde_json::from_str(include_str!("../../../src/constants/approval-types.json"))
                .expect("a test reads it")
        });
        &TYPES[name]
    }

    fn actions(&self) -> Vec<Action> {
        // A form, or a password, can only be filled in in the app.
        let here = self.actions.iter().filter(|(id, _)| *id != "submit");
        here.map(|(id, label)| Action {
            id: id.clone(),
            label: label.as_str().unwrap_or_default().to_string(),
            unlock: !["deny", "dismiss", "cancel"].contains(&&**id),
        })
        .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ApprovalCard {
    pub server: String,
    pub server_name: String,
    /// The app shows this server, and asks as well when it is on screen.
    pub active: bool,
    pub kind: ApprovalKind,
    pub request_id: String,
    /// Its name in `approval-types.json`, for its icon. `None` if unknown.
    pub topic: Option<&'static str>,
    pub title: String,
    pub text: String,
    /// Shown when the notification is expanded.
    pub details: String,
    /// What happened to the answer.
    pub note: Option<String>,
    pub actions: Vec<Action>,
    pub seconds_left: Option<u64>,
}

impl ApprovalCard {
    pub fn with_note(&self, note: &str, can_answer: bool) -> Self {
        let mut card = self.clone();
        card.note = Some(note.to_string());
        if !can_answer {
            card.actions.clear();
        }
        card
    }
}

/// Part of `HealthCacheState`, as servers of other versions send it too.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Health {
    server_running: bool,
    server_error: Option<String>,
    providers: HashMap<String, Item>,
    mcp_servers: HashMap<String, Item>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Item {
    name: String,
    status: String,
    error: Option<String>,
}

impl Health {
    /// Providers and MCP servers with the keys of their problems.
    fn items(&self) -> impl Iterator<Item = (String, &Item)> {
        let providers = self.providers.iter().map(|item| ("provider", item));
        let mcp_servers = self.mcp_servers.iter().map(|item| ("mcp", item));
        let all = providers.chain(mcp_servers);
        all.map(|(kind, (id, item))| (format!("{kind}/{id}"), item))
    }
}

impl Item {
    fn is_problem(&self) -> bool {
        ["unhealthy", "degraded"].contains(&&*self.status)
    }

    fn line(&self) -> String {
        let state = if self.status == "degraded" {
            "limited"
        } else {
            "down"
        };
        let error = self.error.as_deref().map(first_line);
        let error = error.filter(|error| !error.is_empty());
        let error = error.map_or(String::new(), |error| format!(" – {error}"));
        format!("{}: {state}{error}", self.name)
    }
}

/// Part of `UsageSnapshot`, as servers of other versions send it too.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Usage {
    enabled: bool,
    accounts: Vec<Account>,
    /// As the server's menu bar shows it.
    #[serde(skip)]
    pub shows: TrayUsageShows,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Account {
    provider: String,
    provider_label: String,
    kind: String,
    login_label: Option<String>,
    hidden: bool,
    windows: Vec<Window>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Window {
    label: String,
    used_percent: f64,
    resets_at: Option<i64>,
    limit_eta: Option<i64>,
    stale: bool,
}

impl Usage {
    /// Subscriptions with the limits known now, and their names. The same ones
    /// as in the menu bar (`tray_usage::menu_accounts`).
    fn subscriptions(&self) -> Vec<(String, Vec<&Window>)> {
        let shown = |a: &&Account| {
            self.enabled
                && a.kind == "subscription"
                && !a.hidden
                && a.windows.iter().any(|window| !window.stale)
        };
        let accounts: Vec<&Account> = self.accounts.iter().filter(shown).collect();
        let named = accounts.iter().map(|account| {
            let name = tray_usage::family_name(&account.provider, &account.provider_label);
            let same = accounts.iter().filter(|a| a.provider == account.provider);
            let name = match &account.login_label {
                Some(login) if same.count() > 1 => format!("{name} ({login})"),
                _ => name.to_string(),
            };
            let windows = account.windows.iter().filter(|window| !window.stale);
            (name, windows.collect())
        });
        named.collect()
    }

    /// Each subscription at the limit it is closest to: `Claude 45% · Codex 10%`.
    fn brief(&self) -> Option<String> {
        let parts = self.subscriptions().into_iter().map(|(name, windows)| {
            let used = windows.iter().map(|window| window.used_percent);
            let used = used.fold(0.0, f64::max);
            format!("{name} {}", tray_usage::share(used, self.shows))
        });
        let parts: Vec<String> = parts.collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// One for each limit: `Claude Weekly 45% · renews Tue 09:00`.
    fn lines(&self, now: i64) -> Vec<String> {
        let line = |name: &str, window: &Window| {
            let label = window.label.replace(" · ", " ");
            let share = tray_usage::share(window.used_percent, self.shows);
            let date = |at| tray_usage::short_date(at, now);
            let renews = window.resets_at.map(|at| format!("renews {}", date(at)));
            let ends = window.limit_eta.map(|at| format!("runs out ~{}", date(at)));
            let parts = [Some(format!("{name} {label} {share}")), renews, ends];
            parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
        };
        let subscriptions = self.subscriptions();
        let lines = subscriptions
            .iter()
            .flat_map(|(name, windows)| windows.iter().map(|window| line(name, window)));
        limited(lines.collect())
    }
}

/// The gateway of the server, among the keys of its problems.
const GATEWAY: &str = "gateway";

/// Whether something is down, for the notification about problems.
#[derive(Debug, Default)]
struct Verdict {
    /// `None` until it is known for the first time.
    down: Option<bool>,
    /// Since when it looks different from that.
    differs: Option<SystemTime>,
    /// The last time it was down.
    item: Item,
}

/// What is known of a server. Outlives its connections.
#[derive(Debug, Default)]
pub struct State {
    health: Option<Health>,
    pub usage: Usage,
    /// A change counts once it lasted this long: a server that restarts or
    /// connects anew is no news.
    grace: Duration,
    /// By the key of the problem.
    verdicts: HashMap<String, Verdict>,
}

impl State {
    pub fn new(grace: Duration) -> Self {
        Self {
            grace,
            ..Default::default()
        }
    }

    /// Decide what is down, now that it is `now`.
    pub fn settle(&mut self, now: SystemTime) {
        let Some(health) = &self.health else {
            return;
        };
        let mut seen = vec![(GATEWAY.to_string(), Some(!health.server_running), None)];
        for (key, item) in health.items() {
            let down = match &*item.status {
                // A stopped gateway checks nothing.
                _ if !health.server_running => None,
                "pending" => None,
                status => Some(status == "unhealthy"),
            };
            seen.push((key, down, Some(item)));
        }
        if health.server_running {
            self.verdicts
                .retain(|key, _| seen.iter().any(|(seen, ..)| seen == key));
        }
        // Only what is seen to be different is waited for.
        for (key, verdict) in &mut self.verdicts {
            let known = |(seen, down, _): &(String, Option<bool>, _)| seen == key && down.is_some();
            if !seen.iter().any(known) {
                verdict.differs = None;
            }
        }
        for (key, down, item) in seen {
            let verdict = self.verdicts.entry(key).or_default();
            let Some(down) = down else {
                continue;
            };
            if let Some(item) = item.filter(|_| down) {
                verdict.item = item.clone();
            }
            if verdict.down == Some(down) {
                verdict.differs = None;
                continue;
            }
            let since = *verdict.differs.get_or_insert(now);
            // The clock may have been set back.
            let lasted = now.duration_since(since).unwrap_or(self.grace);
            if lasted >= self.grace || (verdict.down.is_none() && !down) {
                (verdict.down, verdict.differs) = (Some(down), None);
            }
        }
    }

    /// How long until `settle` may decide something new.
    pub fn settles_in(&self, now: SystemTime) -> Option<Duration> {
        let differs = self.verdicts.values().filter_map(|v| v.differs);
        let left = differs.map(|since| {
            let lasted = now.duration_since(since).unwrap_or(self.grace);
            self.grace.saturating_sub(lasted)
        });
        left.min()
    }

    /// While something is checked again, what was known of it still counts.
    pub fn update(&mut self, mut health: Health) {
        if let Some(old) = &self.health {
            for (new, old) in [
                (&mut health.providers, &old.providers),
                (&mut health.mcp_servers, &old.mcp_servers),
            ] {
                for (id, item) in new.iter_mut().filter(|(_, item)| item.status == "pending") {
                    if let Some(old) = old.get(id).filter(|old| old.is_problem()) {
                        *item = old.clone();
                    }
                }
            }
        }
        self.health = Some(health);
    }

    /// The name of the MCP server `id`, which may also be a name already.
    fn mcp_name<'a>(&'a self, id: &'a str) -> &'a str {
        if id == lr_mcp::gateway::firewall::CODING_AGENT_TOOLS_ID {
            return "Coding agent";
        }
        let known = self.health.as_ref().and_then(|h| h.mcp_servers.get(id));
        known.map_or(id, |item| &item.name)
    }
}

fn name(entry: &ServerEntry) -> String {
    match entry.kind {
        ServerKind::Builtin => "This phone".into(),
        _ => entry.name.clone(),
    }
}

fn card(entry: &ServerEntry, tone: Tone, text: String, lines: Vec<String>) -> ServerCard {
    ServerCard {
        id: entry.id.clone(),
        name: name(entry),
        tone,
        text,
        brief: None,
        lines,
        since: (tone == Tone::Down).then(|| Utc::now().timestamp_millis()),
    }
}

pub fn connecting(entry: &ServerEntry) -> ServerCard {
    let text = match entry.kind {
        ServerKind::Builtin => "Starting…",
        _ => "Connecting…",
    };
    card(entry, Tone::Pending, text.into(), vec![])
}

pub fn lost(entry: &ServerEntry, error: &ClientError) -> ServerCard {
    let text = match ConnectionStatus::lost(entry, error).state {
        ConnectionState::Unauthorized => "Access token rejected",
        ConnectionState::Incompatible => "Runs a version this app cannot control",
        _ if entry.kind == ServerKind::Builtin => "Not running",
        _ => "Not reachable",
    };
    card(entry, Tone::Down, text.into(), vec![error.to_string()])
}

/// It has been like this for a while.
pub fn unreachable(entry: &ServerEntry, error: &ClientError) -> ProblemCard {
    let lost = lost(entry, error);
    ProblemCard {
        server: lost.id,
        keys: vec!["down".into()],
        complete: false,
        unknown: vec![],
        down: true,
        title: format!("{}: {}", lost.name, lower_first(&lost.text)),
        text: lost.lines[0].clone(),
        lines: vec![],
    }
}

/// What is down on a connected server. What only answers slowly is not worth
/// an interruption.
pub fn problems(entry: &ServerEntry, state: &State) -> ProblemCard {
    let server = entry.id.clone();
    let Some(health) = &state.health else {
        return ProblemCard {
            server,
            ..Default::default()
        };
    };
    let items = || state.verdicts.iter().filter(|(key, _)| *key != GATEWAY);
    let is_down = |verdict: &Verdict| verdict.down == Some(true);
    if state.verdicts.get(GATEWAY).is_some_and(is_down) {
        let error = health.server_error.as_deref().map(first_line);
        let error = error.filter(|error| !error.is_empty());
        return ProblemCard {
            server,
            keys: vec![GATEWAY.into()],
            complete: true,
            unknown: sorted(items().map(|(key, _)| key.clone())),
            title: format!("{}: gateway stopped", name(entry)),
            text: error.unwrap_or("Apps cannot use it").to_string(),
            ..Default::default()
        };
    }
    let mut down: Vec<(&String, &Item)> = items()
        .filter(|(_, verdict)| is_down(verdict))
        .map(|(key, verdict)| (key, &verdict.item))
        .collect();
    down.sort_by_key(|(key, item)| (&item.name, *key));
    let (title, text, lines) = match &*down {
        [] => Default::default(),
        [(_, item)] => {
            let error = first_line(item.error.as_deref().unwrap_or_default());
            let title = format!("{}: {} is down", name(entry), item.name);
            (title, error.to_string(), vec![])
        }
        many => {
            let names: Vec<_> = many.iter().map(|(_, item)| &*item.name).collect();
            let title = format!("{}: {} are down", name(entry), many.len());
            let lines = limited(many.iter().map(|(_, item)| item.line()).collect());
            (title, names.join(", "), lines)
        }
    };
    let unknown = items().filter(|(_, verdict)| verdict.down.is_none());
    ProblemCard {
        server,
        keys: down.iter().map(|(key, _)| key.to_string()).collect(),
        complete: true,
        unknown: sorted(unknown.map(|(key, _)| key.clone())),
        down: false,
        title,
        text,
        lines,
    }
}

fn sorted(keys: impl Iterator<Item = String>) -> Vec<String> {
    let mut keys: Vec<_> = keys.collect();
    keys.sort();
    keys
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_ascii_lowercase());
    first.into_iter().chain(chars).collect()
}

/// As many lines as fit.
fn limited(mut lines: Vec<String>) -> Vec<String> {
    if lines.len() > MAX_LINES {
        let more = lines.len() - MAX_LINES;
        lines.truncate(MAX_LINES);
        lines.push(format!("and {more} more"));
    }
    lines
}

fn count(number: usize, one: &str) -> String {
    format!("{number} {one}{}", if number == 1 { "" } else { "s" })
}

pub fn connected(entry: &ServerEntry, state: &State, waiting: usize) -> ServerCard {
    let approvals = (waiting > 0).then(|| format!("{} waiting", count(waiting, "approval")));
    let with_approvals = |text: String| match &approvals {
        Some(approvals) => format!("{approvals} · {text}"),
        None => text,
    };
    let with_usage = |text: String, problems: Vec<String>| {
        let lines = [state.usage.lines(Utc::now().timestamp()), problems].concat();
        ServerCard {
            brief: state.usage.brief().map(with_approvals),
            ..card(entry, Tone::Ok, with_approvals(text), lines)
        }
    };
    let Some(health) = &state.health else {
        return with_usage("Connected".into(), vec![]);
    };
    if !health.server_running {
        let lines = health.server_error.iter().cloned().collect();
        return card(
            entry,
            Tone::Problem,
            with_approvals("Gateway stopped".into()),
            lines,
        );
    }
    let on = |items: &HashMap<String, Item>| {
        let on = items.values().filter(|item| item.status != "disabled");
        on.cloned().collect::<Vec<_>>()
    };
    let (providers, mcp_servers) = (on(&health.providers), on(&health.mcp_servers));
    let parts = [
        (providers.len(), "provider"),
        (mcp_servers.len(), "MCP server"),
    ];
    let parts = parts.into_iter().filter(|(number, _)| *number > 0);
    let parts: Vec<String> = parts.map(|(number, one)| count(number, one)).collect();

    let text = [vec!["Connected".to_string()], parts].concat().join(" · ");
    let all = providers.into_iter().chain(mcp_servers);
    let mut problems: Vec<Item> = all.filter(Item::is_problem).collect();
    // What is down first: "unhealthy" comes after "degraded".
    problems.sort_by(|a, b| (&b.status, &a.name).cmp(&(&a.status, &b.name)));
    with_usage(text, limited(problems.iter().map(Item::line).collect()))
}

fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default()
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// The arguments of a tool, one per line, or whatever else the text is.
fn arguments(json: &str) -> String {
    let Ok(Value::Object(object)) = serde_json::from_str(json) else {
        return json.to_string();
    };
    let lines = object.iter().map(|(name, value)| match value {
        Value::String(text) => format!("{name}: {text}"),
        value => format!("{name}: {value}"),
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// `details` come from the server's command for this kind of request; null if
/// they could not be loaded.
pub fn approval(
    entry: &ServerEntry,
    active: bool,
    request: &ApprovalRequest,
    details: &Value,
    state: &State,
) -> ApprovalCard {
    let about = match request.kind {
        ApprovalKind::Firewall => firewall(request, details, state),
        ApprovalKind::Sampling => sampling(details, state),
        ApprovalKind::Elicitation => About {
            kind: "elicitation",
            subject: String::new(),
            text: state.mcp_name(text(details, "server_id")).to_string(),
            details: text(details, "message").to_string(),
        },
    };
    let known = !details.is_null();
    let kind = Type::named(about.kind);
    let title = match &*about.subject {
        _ if !known => "Approval needed".to_string(),
        "" => kind.title.clone(),
        subject => format!("{}: {subject}", kind.title),
    };
    let seconds = |name: &str| details[name].as_u64();
    // Held push events wait for as long as it takes.
    let ends = details["is_push_event_request"] != true;
    let seconds_left = seconds("timeout_seconds")
        .filter(|_| ends)
        .map(|all| all.saturating_sub(seconds("created_at_secs_ago").unwrap_or(0)));
    ApprovalCard {
        server: entry.id.clone(),
        server_name: entry.name.clone(),
        active,
        kind: request.kind,
        request_id: request.request_id.clone(),
        topic: known.then_some(about.kind),
        title,
        text: if known {
            cut(&about.text)
        } else {
            "Open the app for details".into()
        },
        details: cut(&about.details),
        note: None,
        // Nothing is decided about what cannot be seen.
        actions: if known { kind.actions() } else { vec![] },
        seconds_left,
    }
}

struct About {
    /// Its name in `approval-types.json`.
    kind: &'static str,
    subject: String,
    text: String,
    details: String,
}

fn text<'a>(details: &'a Value, name: &str) -> &'a str {
    details[name].as_str().unwrap_or_default()
}

/// The parts that are not empty.
fn joined(parts: &[&str]) -> String {
    let parts = parts.iter().filter(|part| !part.is_empty()).copied();
    parts.collect::<Vec<_>>().join(" · ")
}

fn sampling(details: &Value, state: &State) -> About {
    let messages = details["messages_preview"].as_array().into_iter().flatten();
    let messages = messages.map(|m| format!("{}: {}", text(m, "role"), text(m, "content")));
    About {
        kind: "sampling",
        subject: String::new(),
        text: state.mcp_name(text(details, "server_id")).to_string(),
        details: messages.collect::<Vec<_>>().join("\n"),
    }
}

/// The same cases as `getRequestType` in `src/utils/approval-request.ts`.
fn firewall(request: &ApprovalRequest, details: &Value, state: &State) -> About {
    let is = |name: &str| details[name] == true;
    let (client, tool) = (text(details, "client_name"), text(details, "tool_name"));
    // Of a tool, the id of its server. An MCP server cannot choose its own.
    let server_id = text(details, "server_name");

    let unlock = &details["password_unlock"];
    if unlock.is_object() {
        return About {
            kind: "password_unlock",
            subject: text(unlock, "name").to_string(),
            text: client.to_string(),
            details: joined(&[text(unlock, "account"), text(unlock, "server")]),
        };
    }
    let used = &details["password_use"];
    if used.is_object() {
        return About {
            kind: "password_use",
            subject: text(used, "item").to_string(),
            text: joined(&[client, text(used, "name"), tool]),
            details: text(details, "arguments_preview").to_string(),
        };
    }
    let written = &details["password_write"];
    if written.is_object() {
        let file = text(written, "file");
        return About {
            kind: "password_write",
            subject: text(written, "item").to_string(),
            text: joined(&[
                client,
                text(written, "name"),
                match (written["new"] == true, written["note"] == true) {
                    (true, true) => "New note",
                    (true, false) => "New login",
                    (false, _) if written["delete"] == true => "Delete",
                    (false, _) => "Change",
                },
            ]),
            details: joined(&[
                match text(written, "password") {
                    "generated" => "New random password",
                    "given" => "Password from the client",
                    _ => "",
                },
                if written["notes"] == true {
                    "Notes from the client"
                } else {
                    file
                },
                text(written, "renamed"),
                text(written, "username"),
                text(written, "url"),
            ]),
        };
    }
    if is("is_push_event_request") {
        let push = &details["push_event_details"];
        let is_url = push["kind"] == "webhook_url";
        return About {
            kind: if is_url { "webhook_url" } else { "push_event" },
            subject: text(push, "event_name").to_string(),
            text: joined(&[client, text(push, "server_name")]),
            details: text(
                push,
                if is_url {
                    "webhook_url"
                } else {
                    "rendered_content"
                },
            )
            .into(),
        };
    }
    if is("is_secret_scan_request") {
        let findings = details["secret_scan_details"]["findings"].as_array();
        let findings = findings.into_iter().flatten();
        let mut found: Vec<&str> = findings.map(|f| text(f, "rule_description")).collect();
        found.dedup();
        let notice = request.notify_only || is("is_notify_only");
        return About {
            kind: if notice {
                "secret_notice"
            } else {
                "secret_scan"
            },
            subject: String::new(),
            text: joined(&[client, tool]),
            details: found.join("\n"),
        };
    }
    let kind = if is("is_auto_router_request") {
        "auto_router"
    } else if is("is_free_tier_fallback") {
        "free_tier_fallback"
    } else if is("is_guardrail_request") {
        "guardrail"
    } else if details["mcp_item"]["kind"] == "resource" {
        "resource"
    } else if details["mcp_item"]["kind"] == "prompt" {
        "prompt"
    } else if is("is_model_request") {
        "model"
    } else if server_id == "_marketplace" {
        "marketplace"
    } else if server_id == "_skills" {
        "skill"
    } else {
        "tool"
    };
    let shown = match kind {
        // They may be longer than the preview.
        "marketplace" | "skill" | "tool" => details["full_arguments"].as_str(),
        _ => None,
    };
    let flagged = &details["guardrail_details"]["flagged_text"];
    About {
        kind,
        subject: match kind {
            "auto_router" | "free_tier_fallback" | "guardrail" => String::new(),
            _ => tool.to_string(),
        },
        text: match kind {
            "guardrail" => joined(&[client, tool]),
            "auto_router" | "free_tier_fallback" | "marketplace" | "skill" => client.to_string(),
            _ if server_id == "_coding_agents" => joined(&[client, "Coding Agents"]),
            _ => {
                // LocalRouter's own servers are not among those it checks.
                let server = details["server_label"].as_str();
                joined(&[client, server.unwrap_or(state.mcp_name(server_id))])
            }
        },
        details: match flagged.as_str() {
            Some(flagged) => flagged.to_string(),
            None => arguments(shown.unwrap_or(text(details, "arguments_preview"))),
        },
    }
}
