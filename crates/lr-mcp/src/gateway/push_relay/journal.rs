//! Normalised occurrences and the per-client journal they are delivered to.
//!
//! Every occurrence a client may read (after permissions and Ask) is
//! appended to that client's journal with a sequence number. Every delivery
//! mode reads from it from its own position: `events/poll`, `events/stream`,
//! the fallback tools, `/events/watch`, Claude Channels and webhooks. The
//! journal is bounded by count, total size and age; a reader whose position
//! fell behind what was dropped is told `truncated`. So is a reader whose
//! events could not be received for a while: that is a gap
//! ([`ClientJournal::mark_gap`]), which takes a sequence number of its own.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tokio::sync::watch;

/// How an occurrence reached LocalRouter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IngressMode {
    /// Upstream `events/stream`.
    Push,
    /// Upstream `events/poll`.
    Poll,
    /// Upstream `notifications/claude/channel` (and the verdicts of its
    /// permission relay, `notifications/claude/channel/permission`).
    Channel,
    /// Upstream `notifications/resources/updated`.
    Resource,
    /// The built-in test source (`send_push_test_event`), not an upstream.
    Test,
    /// Built-in LocalRouter administrative event.
    Local,
}

impl IngressMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Poll => "poll",
            Self::Channel => "channel",
            Self::Resource => "resource",
            Self::Test => "test",
            Self::Local => "local",
        }
    }
}

/// One event an upstream emitted, normalised.
#[derive(Debug, Clone, PartialEq)]
pub struct Occurrence {
    /// Namespaced like the name: `<server>__<upstream event id>`.
    pub event_id: String,
    /// Server-qualified name, `<server>__<upstream name>`.
    pub name: String,
    pub server_id: String,
    /// The server's slug (the prefix of `name`).
    pub server_slug: String,
    /// The upstream's own event name.
    pub upstream_name: String,
    pub timestamp: DateTime<Utc>,
    pub data: Value,
    pub upstream_cursor: Option<String>,
    pub ingress: IngressMode,
    /// Canonical arguments of the upstream subscription it came from.
    pub args_key: String,
    /// The downstream session whose own upstream connection produced it (a
    /// stdio subscription or a channel message on that session's process);
    /// `None` for a relay-owned connection shared by every consumer.
    pub origin_session: Option<String>,
    /// Delivery outside the journal, made when the occurrence is released to
    /// the client (allowed, or approved after an Ask hold).
    pub direct: Option<DirectDelivery>,
}

/// A delivery the relay makes itself when an occurrence is released.
#[derive(Debug, Clone, PartialEq)]
pub enum DirectDelivery {
    /// The session subscribed to the resource itself (`resources/subscribe`):
    /// it also receives the native `notifications/resources/updated`, as the
    /// notification of `server_id` on its own connection.
    ResourceUpdated {
        session_key: String,
        server_id: String,
        /// The upstream notification's params, forwarded with the delivered
        /// `uri`.
        params: Value,
        /// Also append the occurrence to the journal. `false` when the same
        /// update reaches the client's journal through the relay's own
        /// subscription on another connection, so it is not read twice.
        journal: bool,
    },
    /// A Claude Channels permission verdict for a prompt this session has
    /// open. It reaches that session as
    /// `notifications/claude/channel/permission` and is never journaled: no
    /// other reader can use it.
    PermissionVerdict {
        session_key: String,
        request_id: String,
    },
}

impl Occurrence {
    /// Size of `data` on the wire.
    pub fn data_bytes(data: &Value) -> usize {
        serde_json::to_vec(data).map(|v| v.len()).unwrap_or(0)
    }
}

/// An occurrence as one client receives it.
#[derive(Debug, Clone)]
pub struct JournalEntry {
    pub seq: u64,
    pub occurrence: Arc<Occurrence>,
    /// Delivered data: the original, or the user's edit.
    pub data: Value,
    bytes: u64,
    appended_at: Instant,
}

impl JournalEntry {
    /// An entry for an occurrence that is not (yet) in any journal, to
    /// render it for an approval.
    pub fn preview(occurrence: Arc<Occurrence>) -> Self {
        Self {
            seq: 0,
            data: occurrence.data.clone(),
            occurrence,
            bytes: 0,
            appended_at: Instant::now(),
        }
    }

    /// The SEP-3415 occurrence object.
    pub fn wire(&self) -> Value {
        json!({
            "eventId": self.occurrence.event_id,
            "name": self.occurrence.name,
            "timestamp": self.occurrence.timestamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "data": self.data,
        })
    }
}

/// Which entries a reader wants.
#[derive(Debug, Clone, Default)]
pub struct ReadScope {
    /// Server-qualified names; `None` reads every name.
    pub names: Option<HashSet<String>>,
    /// Canonical subscription arguments; `None` reads any. Channel
    /// occurrences carry no arguments and match every scope. A resource
    /// update carries `{"uri": …}`; a reader without arguments (`{}`) reads
    /// the updates of every URI.
    pub args_key: Option<String>,
    /// The session (or sessions) the reader belongs to; `None` reads the
    /// events of every session's own servers.
    pub sessions: Option<ReaderSessions>,
}

/// Whose events a reader gets from servers that run one process per session:
/// those of its own session, and those left by sessions that have ended.
#[derive(Debug, Clone, Default)]
pub struct ReaderSessions {
    /// Sessions the reader belongs to.
    pub own: HashSet<String>,
    /// The client's other live sessions, which read their own events.
    pub others: HashSet<String>,
    /// Servers that run one process per session.
    pub per_session_servers: HashSet<String>,
}

impl ReaderSessions {
    fn belongs_to_another(&self, occurrence: &Occurrence) -> bool {
        // A resource update of a shared server also names the session whose
        // connection it arrived on; every session may read that one.
        occurrence
            .origin_session
            .as_ref()
            .is_some_and(|origin| self.others.contains(origin))
            && (occurrence.ingress == IngressMode::Channel
                || self.per_session_servers.contains(&occurrence.server_id))
    }
}

/// What a gap concerns: one event type with one set of arguments, on the
/// shared connection (`session: None`) or on one session's own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GapScope {
    pub name: String,
    pub args_key: String,
    pub session: Option<String>,
}

/// Canonical JSON of no arguments.
const NO_ARGUMENTS: &str = "{}";

impl ReadScope {
    pub fn matches(&self, entry: &JournalEntry) -> bool {
        let occurrence = &entry.occurrence;
        self.names
            .as_ref()
            .is_none_or(|names| names.contains(&occurrence.name))
            && (occurrence.ingress == IngressMode::Channel
                || self.args_key.as_ref().is_none_or(|key| {
                    key == &occurrence.args_key
                        || (occurrence.ingress == IngressMode::Resource && key == NO_ARGUMENTS)
                }))
            && !self
                .sessions
                .as_ref()
                .is_some_and(|sessions| sessions.belongs_to_another(occurrence))
    }

    fn matches_gap(&self, gap: &GapScope) -> bool {
        self.names
            .as_ref()
            .is_none_or(|names| names.contains(&gap.name))
            && self
                .args_key
                .as_ref()
                .is_none_or(|key| *key == gap.args_key)
            && match (&self.sessions, &gap.session) {
                (Some(sessions), Some(session)) => sessions.own.contains(session),
                _ => true,
            }
    }
}

/// The result of one read.
#[derive(Debug, Clone)]
pub struct ReadBatch {
    pub entries: Vec<JournalEntry>,
    /// Position after this read (a cursor for the next one).
    pub position: u64,
    /// Where the read started after any truncation.
    pub start: u64,
    /// Entries the reader had not seen were dropped, or events may have been
    /// missed between its position and `position`.
    pub truncated: bool,
    /// More matching entries are waiting past `position`.
    pub has_more: bool,
}

/// Bounds of one journal.
#[derive(Debug, Clone, Copy)]
pub struct JournalLimits {
    pub max_events: usize,
    pub max_bytes: u64,
    pub retention: Duration,
}

impl JournalLimits {
    pub fn from_limits(limits: &super::limits::PushRelayLimits) -> Self {
        Self {
            max_events: limits.journal_max_events.max(1),
            max_bytes: limits.journal_max_bytes.max(1),
            retention: limits.journal_retention(),
        }
    }
}

/// One client's journal.
pub struct ClientJournal {
    entries: VecDeque<JournalEntry>,
    next_seq: u64,
    bytes: u64,
    /// Highest sequence number dropped (0 = none).
    dropped_through: u64,
    /// Sequence number of the last gap per scope.
    gaps: HashMap<GapScope, u64>,
    /// Highest gap no longer remembered by scope: it counts for every scope.
    gap_floor: u64,
    changed: watch::Sender<u64>,
}

/// Gaps remembered per journal. A reader is behind them only until its next
/// read, so older ones matter to nobody but a client that stayed away.
const MAX_GAPS: usize = 256;

impl Default for ClientJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientJournal {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            next_seq: 1,
            bytes: 0,
            dropped_through: 0,
            gaps: HashMap::new(),
            gap_floor: 0,
            changed: watch::channel(0).0,
        }
    }

    /// The current position: a reader starting "now" sees only later entries.
    pub fn now(&self) -> u64 {
        self.next_seq - 1
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> u64 {
        self.bytes
    }

    /// Wakes whenever an entry is appended.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Append an occurrence with the data to deliver. Returns its sequence.
    pub fn append(
        &mut self,
        occurrence: Arc<Occurrence>,
        data: Value,
        limits: &JournalLimits,
    ) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        let bytes = Occurrence::data_bytes(&data) as u64;
        self.bytes += bytes;
        self.entries.push_back(JournalEntry {
            seq,
            occurrence,
            data,
            bytes,
            appended_at: Instant::now(),
        });
        self.prune(limits);
        self.changed.send_replace(seq);
        seq
    }

    /// Record that events of `scope` may be missing from here: a reader with
    /// an earlier position is told `truncated` once.
    pub fn mark_gap(&mut self, scope: GapScope) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.set_gap(scope, seq);
    }

    /// A session starts receiving the events of `scope` on its own
    /// connection. A gap left by a session that has ended also concerns a
    /// reader that continues here with that session's position.
    pub fn inherit_gap(&mut self, scope: GapScope, live: impl Fn(&str) -> bool) {
        let inherited = self
            .gaps
            .iter()
            .filter(|(gap, _)| {
                gap.name == scope.name
                    && gap.args_key == scope.args_key
                    && gap.session.as_deref().is_some_and(|s| !live(s))
            })
            .map(|(_, seq)| *seq)
            .max();
        if let Some(seq) = inherited {
            self.set_gap(scope, seq);
        }
    }

    fn set_gap(&mut self, scope: GapScope, seq: u64) {
        let last = self.gaps.entry(scope).or_default();
        *last = seq.max(*last);
        if self.gaps.len() > MAX_GAPS {
            let oldest = self
                .gaps
                .iter()
                .min_by_key(|(_, seq)| **seq)
                .map(|(scope, _)| scope.clone());
            if let Some(seq) = oldest.and_then(|scope| self.gaps.remove(&scope)) {
                self.gap_floor = self.gap_floor.max(seq);
            }
        }
        self.changed.send_replace(seq);
    }

    /// Drop entries beyond the count, size and age bounds.
    pub fn prune(&mut self, limits: &JournalLimits) {
        let now = Instant::now();
        while let Some(front) = self.entries.front() {
            let expired = now.duration_since(front.appended_at) > limits.retention;
            if !(expired || self.entries.len() > limits.max_events || self.bytes > limits.max_bytes)
            {
                break;
            }
            let dropped = self.entries.pop_front().expect("front exists");
            self.bytes -= dropped.bytes;
            self.dropped_through = dropped.seq;
        }
    }

    /// Read up to `limit` matching entries after position `after`. The
    /// position advances over entries that do not match, too.
    pub fn read(&self, after: u64, scope: &ReadScope, limit: usize) -> ReadBatch {
        let start = after.max(self.dropped_through).min(self.now());
        let mut entries = Vec::new();
        let mut position = start;
        let mut has_more = false;
        for entry in self.entries.iter().filter(|e| e.seq > start) {
            if !scope.matches(entry) {
                position = entry.seq;
                continue;
            }
            if entries.len() >= limit.max(1) {
                has_more = true;
                break;
            }
            position = entry.seq;
            entries.push(entry.clone());
        }
        if !has_more {
            position = position.max(self.now());
        }
        // A gap past `position` is reported by the read that gets there
        let truncated = after < self.dropped_through
            || after < self.gap_floor
            || self
                .gaps
                .iter()
                .any(|(gap, seq)| after < *seq && *seq <= position && scope.matches_gap(gap));
        ReadBatch {
            entries,
            position,
            start,
            truncated,
            has_more,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn occurrence(name: &str, args_key: &str, data: Value) -> Arc<Occurrence> {
        Arc::new(Occurrence {
            event_id: format!("srv__{}", uuid::Uuid::new_v4()),
            name: name.to_string(),
            server_id: "srv-id".into(),
            server_slug: "srv".into(),
            upstream_name: name.trim_start_matches("srv__").into(),
            timestamp: Utc::now(),
            data,
            upstream_cursor: None,
            ingress: IngressMode::Push,
            args_key: args_key.to_string(),
            origin_session: None,
            direct: None,
        })
    }

    fn limits(max_events: usize, max_bytes: u64) -> JournalLimits {
        JournalLimits {
            max_events,
            max_bytes,
            retention: Duration::from_secs(3600),
        }
    }

    fn scope(names: &[&str]) -> ReadScope {
        ReadScope {
            names: Some(names.iter().map(|s| s.to_string()).collect()),
            args_key: Some("{}".into()),
            sessions: None,
        }
    }

    fn gap(name: &str, session: Option<&str>) -> GapScope {
        GapScope {
            name: name.into(),
            args_key: "{}".into(),
            session: session.map(str::to_string),
        }
    }

    fn reader(name: &str, own: &str, others: &[&str]) -> ReadScope {
        ReadScope {
            sessions: Some(ReaderSessions {
                own: HashSet::from([own.to_string()]),
                others: others.iter().map(|s| s.to_string()).collect(),
                per_session_servers: HashSet::from(["srv-id".to_string()]),
            }),
            ..scope(&[name])
        }
    }

    #[test]
    fn a_gap_is_reported_once_to_the_readers_it_concerns() {
        let mut journal = ClientJournal::new();
        let l = limits(100, 1 << 20);
        journal.append(occurrence("srv__a", "{}", json!(1)), json!(1), &l);
        let before = journal.now();
        journal.mark_gap(gap("srv__a", None));
        journal.append(occurrence("srv__a", "{}", json!(2)), json!(2), &l);

        let batch = journal.read(before, &scope(&["srv__a"]), 10);
        assert!(batch.truncated);
        assert_eq!(batch.entries.len(), 1);
        assert!(
            !journal
                .read(batch.position, &scope(&["srv__a"]), 10)
                .truncated
        );
        assert!(!journal.read(before, &scope(&["srv__b"]), 10).truncated);
        // A page that ends before the gap does not report it yet
        let page = journal.read(0, &scope(&["srv__a"]), 1);
        assert!(page.has_more && !page.truncated);
        assert!(
            journal
                .read(page.position, &scope(&["srv__a"]), 1)
                .truncated
        );
        // Gaps are bounded; one no longer remembered counts for every scope
        for n in 0..=MAX_GAPS {
            journal.mark_gap(gap(&format!("srv__{n}"), None));
        }
        assert_eq!(journal.gaps.len(), MAX_GAPS);
        assert!(journal.read(before, &scope(&["srv__a"]), 10).truncated);
        assert!(
            !journal
                .read(journal.now(), &scope(&["srv__a"]), 10)
                .truncated
        );
    }

    #[test]
    fn a_session_reads_its_own_events_and_those_of_ended_sessions() {
        let mut journal = ClientJournal::new();
        let l = limits(100, 1 << 20);
        let mut own = (*occurrence("srv__a", "{}", json!(1))).clone();
        own.origin_session = Some("A".into());
        journal.append(Arc::new(own.clone()), json!(1), &l);
        let count = |scope: &ReadScope| journal.read(0, scope, 10).entries.len();
        assert_eq!(count(&reader("srv__a", "A", &["B"])), 1);
        assert_eq!(count(&reader("srv__a", "B", &["A"])), 0);
        assert_eq!(count(&reader("srv__a", "B", &[])), 1, "A has ended");
        assert_eq!(count(&scope(&["srv__a"])), 1);

        // A shared server's resource update belongs to every session
        own.server_id = "shared".into();
        own.ingress = IngressMode::Resource;
        journal.append(Arc::new(own), json!(2), &l);
        let batch = journal.read(1, &reader("srv__a", "B", &["A"]), 10);
        assert_eq!(batch.entries.len(), 1);
    }

    #[test]
    fn a_gap_of_one_session_reaches_it_and_its_successor_only() {
        let mut journal = ClientJournal::new();
        journal.mark_gap(gap("srv__a", Some("A")));
        assert!(
            journal
                .read(0, &reader("srv__a", "A", &["B"]), 10)
                .truncated
        );
        assert!(
            !journal
                .read(0, &reader("srv__a", "B", &["A"]), 10)
                .truncated
        );
        journal.inherit_gap(gap("srv__a", Some("C")), |s| s == "A");
        assert!(
            !journal
                .read(0, &reader("srv__a", "C", &["A"]), 10)
                .truncated
        );
        journal.inherit_gap(gap("srv__a", Some("C")), |_| false);
        assert!(journal.read(0, &reader("srv__a", "C", &[]), 10).truncated);
        assert!(!journal.read(0, &reader("srv__a", "B", &[]), 10).truncated);
    }

    #[test]
    fn reads_from_position_and_skips_other_names() {
        let mut journal = ClientJournal::new();
        let l = limits(100, 1 << 20);
        assert_eq!(journal.now(), 0);
        journal.append(occurrence("srv__a", "{}", json!(1)), json!(1), &l);
        journal.append(occurrence("srv__b", "{}", json!(2)), json!(2), &l);
        journal.append(occurrence("srv__a", "{}", json!(3)), json!(3), &l);
        let batch = journal.read(0, &scope(&["srv__a"]), 10);
        assert_eq!(batch.entries.len(), 2);
        assert_eq!(batch.position, 3);
        assert!(!batch.truncated && !batch.has_more);
        let batch = journal.read(batch.position, &scope(&["srv__a"]), 10);
        assert!(batch.entries.is_empty());
        assert_eq!(batch.position, 3);
        // Other arguments are another subscription
        let mut other = scope(&["srv__a"]);
        other.args_key = Some(r#"{"x":1}"#.into());
        assert!(journal.read(0, &other, 10).entries.is_empty());
    }

    #[test]
    fn pages_with_has_more() {
        let mut journal = ClientJournal::new();
        let l = limits(100, 1 << 20);
        for i in 0..5 {
            journal.append(occurrence("srv__a", "{}", json!(i)), json!(i), &l);
        }
        let first = journal.read(0, &scope(&["srv__a"]), 2);
        assert_eq!(first.entries.len(), 2);
        assert!(first.has_more);
        assert_eq!(first.position, 2);
        let rest = journal.read(first.position, &scope(&["srv__a"]), 10);
        assert_eq!(rest.entries.len(), 3);
        assert!(!rest.has_more);
    }

    #[test]
    fn count_bound_drops_oldest_and_reports_truncation() {
        let mut journal = ClientJournal::new();
        let l = limits(3, 1 << 20);
        for i in 0..5 {
            journal.append(occurrence("srv__a", "{}", json!(i)), json!(i), &l);
        }
        assert_eq!(journal.len(), 3);
        let batch = journal.read(0, &scope(&["srv__a"]), 10);
        assert!(batch.truncated);
        assert_eq!(batch.start, 2);
        assert_eq!(
            batch
                .entries
                .iter()
                .map(|e| e.data.clone())
                .collect::<Vec<_>>(),
            vec![json!(2), json!(3), json!(4)]
        );
        // A reader that had seen everything dropped is not truncated
        assert!(!journal.read(2, &scope(&["srv__a"]), 10).truncated);
    }

    #[test]
    fn byte_bound_drops_oldest() {
        let mut journal = ClientJournal::new();
        let big = json!("x".repeat(100));
        let size = Occurrence::data_bytes(&big) as u64;
        let l = limits(100, size * 2);
        for _ in 0..3 {
            journal.append(occurrence("srv__a", "{}", big.clone()), big.clone(), &l);
        }
        assert_eq!(journal.len(), 2);
        assert_eq!(journal.total_bytes(), size * 2);
    }

    #[test]
    fn retention_drops_old_entries() {
        let mut journal = ClientJournal::new();
        let mut l = limits(100, 1 << 20);
        journal.append(occurrence("srv__a", "{}", json!(1)), json!(1), &l);
        l.retention = Duration::ZERO;
        std::thread::sleep(Duration::from_millis(5));
        journal.prune(&l);
        assert!(journal.is_empty());
        assert!(journal.read(0, &scope(&["srv__a"]), 10).truncated);
    }

    #[test]
    fn channel_occurrences_match_any_arguments() {
        let mut journal = ClientJournal::new();
        let l = limits(100, 1 << 20);
        let mut channel = (*occurrence("srv__channel.message", "", json!({}))).clone();
        channel.ingress = IngressMode::Channel;
        journal.append(Arc::new(channel), json!({}), &l);
        let mut s = scope(&["srv__channel.message"]);
        s.args_key = Some(r#"{"x":1}"#.into());
        assert_eq!(journal.read(0, &s, 10).entries.len(), 1);
    }

    #[test]
    fn resource_updates_match_their_uri_or_a_reader_without_arguments() {
        let mut journal = ClientJournal::new();
        let l = limits(100, 1 << 20);
        let name = "srv__resource.updated";
        let mut update = (*occurrence(name, r#"{"uri":"file:///a"}"#, json!({}))).clone();
        update.ingress = IngressMode::Resource;
        journal.append(Arc::new(update), json!({"uri": "file:///a"}), &l);

        // A reader that names no URI reads the updates of every URI
        assert_eq!(journal.read(0, &scope(&[name]), 10).entries.len(), 1);
        let mut same = scope(&[name]);
        same.args_key = Some(r#"{"uri":"file:///a"}"#.into());
        assert_eq!(journal.read(0, &same, 10).entries.len(), 1);
        let mut other = scope(&[name]);
        other.args_key = Some(r#"{"uri":"file:///b"}"#.into());
        assert!(journal.read(0, &other, 10).entries.is_empty());

        // Only resource updates get the wildcard: an event with arguments
        // still needs a reader with the same arguments
        journal.append(occurrence("srv__a", r#"{"x":1}"#, json!(1)), json!(1), &l);
        assert!(journal.read(0, &scope(&["srv__a"]), 10).entries.is_empty());
    }

    #[test]
    fn wire_form_carries_delivered_data() {
        let mut journal = ClientJournal::new();
        let l = limits(100, 1 << 20);
        let occ = occurrence("srv__a", "{}", json!({"orig": true}));
        journal.append(occ.clone(), json!({"edited": true}), &l);
        let wire = journal.read(0, &ReadScope::default(), 10).entries[0].wire();
        assert_eq!(wire["eventId"], json!(occ.event_id));
        assert_eq!(wire["name"], json!("srv__a"));
        assert_eq!(wire["data"], json!({"edited": true}));
        assert!(wire["timestamp"].as_str().unwrap().ends_with('Z'));
    }
}
