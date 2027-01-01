//! Self-describing secret references and scoped native credential storage.
//! Originals use OS credentials in release builds and explicit development storage in debug builds.
use crate::known::KnownSecrets;
use aho_corasick::{AhoCorasick, AhoCorasickKind};
use lr_api_keys::KeychainStorage;
use lr_types::{secret_context::SecretContext, AppError, AppResult};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use zeroize::Zeroizing;

pub const TAG: &str = "localrouter-redacted";
/// Original mappings expire after fourteen days without client activity.
pub const RETENTION_SECS: u64 = 14 * 24 * 60 * 60;
pub const MAX_TAG_BYTES: usize = 16 * 1024 * 1024; // The existing gateway request/response body budget.
const SERVICE: &str = "LocalRouter-Redacted-Secrets-v1";
const OWNERS: &str = "owner-index-v1";
/// How exactly the last activity of a client is recorded. Requests in between
/// write nothing: macOS rewrites the whole keychain each time.
const ACTIVITY_SECS: u64 = 10 * 60;
/// One for all clients, and requests wait for it on the threads that serve
/// everything. Hold it for reading and changing records, not while going
/// through the content of a request.
static STORE_LOCK: Mutex<()> = Mutex::new(());
static ACTIVE: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn pin(account: &str) {
    *ACTIVE
        .lock()
        .expect("active secret scopes")
        .entry(account.into())
        .or_default() += 1;
}
fn unpin(account: &str) {
    let mut active = ACTIVE.lock().expect("active secret scopes");
    if let Some(n) = active.get_mut(account) {
        *n -= 1;
        if *n == 0 {
            active.remove(account);
        }
    }
}

fn error() -> AppError {
    AppError::InvalidParams(
        "Secret placeholder could not be resolved for this authenticated client".into(),
    )
}
fn parse_index(raw: &str) -> AppResult<Value> {
    let mut value: Value = serde_json::from_str(raw)
        .map_err(|error| AppError::Storage(format!("Invalid secret index JSON: {error}")))?;
    let map = value
        .as_object_mut()
        .ok_or_else(|| AppError::Storage("Secret index must be a JSON object".into()))?;
    for name in [
        "scopes",
        "responses",
        "revoked_scopes",
        "opaque",
        "revoked_ids",
    ] {
        let item = map.entry(name).or_insert_with(|| serde_json::json!({}));
        if !item.is_object() {
            return Err(AppError::Storage(format!(
                "Secret index field '{name}' must be an object"
            )));
        }
    }
    Ok(value)
}
fn storage_error() -> AppError {
    AppError::Internal("OS credential storage for secret redaction is unavailable".into())
}
fn key(owner: &str, scope: &str) -> String {
    let encoded = serde_json::to_vec(&(owner, scope)).expect("strings serialize");
    digest::digest(&digest::SHA256, &encoded)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn marker(id: &str) -> String {
    format!("<localrouter-redacted id='{id}' usage='Unmasked when returned verbatim'/>")
}

/// Scan a literal opening tag. This intentionally accepts XML-style markers,
/// not XML documents. The returned range never includes surrounding content.
pub(crate) fn candidate(text: &str, start: usize) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    let name = [TAG, "localrouter-secret"].into_iter().find(|name| {
        text.get(start + 1..start + 1 + name.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
    })?;
    let name_end = start.checked_add(1 + name.len())?;
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    if !bytes
        .get(name_end)
        .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'))
    {
        return None;
    }
    let limit = bytes.len().min(start.saturating_add(MAX_TAG_BYTES));
    let mut i = name_end;
    let mut id = None;
    loop {
        while i < limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= limit {
            return None;
        }
        if bytes[i] == b'/' {
            i += 1;
            if bytes.get(i) != Some(&b'>') {
                return None;
            }
        }
        if bytes.get(i) == Some(&b'>') {
            return Some((i + 1, id?));
        }
        let attr_start = i;
        while i < limit
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':'))
        {
            i += 1;
        }
        if attr_start == i {
            return None;
        }
        let is_id = text[attr_start..i].eq_ignore_ascii_case("id");
        while i < limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            return None;
        }
        i += 1;
        while i < limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = *bytes.get(i)?;
        let value;
        if matches!(quote, b'\'' | b'"') {
            i += 1;
            let begin = i;
            while i < limit && bytes[i] != quote {
                if bytes[i] == b'<' {
                    return None;
                }
                i += 1;
            }
            if i >= limit {
                return None;
            }
            value = &text[begin..i];
            i += 1;
        } else {
            let begin = i;
            while i < limit && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if begin == i {
                return None;
            }
            value = &text[begin..i];
        }
        if is_id {
            if id.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return None;
            }
            id = Some(value.to_ascii_lowercase());
        }
        if !bytes
            .get(i)
            .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'))
        {
            return None;
        }
    }
}

// JSON/code content may contain a tag whose attribute quotes are JSON escaped.
// Decode only a complete tag and JSON-escape only the inserted original.
fn reference(text: &str, start: usize) -> Option<(usize, String, bool)> {
    if let Some((end, id)) = candidate(text, start) {
        return Some((end, id, false));
    }
    let name_end = start.checked_add(1 + TAG.len())?;
    if !text.get(start + 1..name_end)?.eq_ignore_ascii_case(TAG) {
        return None;
    }
    let mut quote = None;
    for (offset, ch) in text.get(name_end..)?.char_indices() {
        if name_end + offset - start > MAX_TAG_BYTES {
            break;
        }
        match (quote, ch) {
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, '>') => {
                let end = name_end + offset + 1;
                let decoded: String =
                    serde_json::from_str(&format!("\"{}\"", &text[start..end])).ok()?;
                let (decoded_end, id) = candidate(&decoded, 0)?;
                return (decoded_end == decoded.len()).then_some((end, id, true));
            }
            (_, '<') => return None,
            _ => {}
        }
    }
    None
}

/// Transform recognized references in one pass; do not recursively inspect inserted originals.
pub fn restore_text(
    text: &str,
    strict: bool,
    mut resolve: impl FnMut(&str) -> AppResult<Option<String>>,
) -> AppResult<String> {
    restore_text_depth(text, strict, &mut resolve, 0)
}

fn restore_text_depth(
    text: &str,
    _strict: bool,
    resolve: &mut dyn FnMut(&str) -> AppResult<Option<String>>,
    depth: usize,
) -> AppResult<String> {
    if depth > 32 {
        return Ok(text.to_owned());
    }
    // Decode only complete JSON values, one layer at a time. Serialize the
    // modified value again so inserted quotes, control characters and slashes
    // cannot change the surrounding JSON syntax.
    if text.to_ascii_lowercase().contains(TAG) || text.contains("\\u") {
        if let Ok(mut value) = serde_json::from_str::<Value>(text) {
            if value.is_object() || value.is_array() || value.is_string() {
                let original = value.clone();
                visit(
                    &mut value,
                    &mut |s, executable| {
                        restore_text_depth(s, _strict || executable, resolve, depth + 1)
                    },
                    false,
                )?;
                if value != original {
                    return serde_json::to_string(&value).map_err(|_| error());
                }
                return Ok(text.to_owned());
            }
        }
    }
    crate::encoding::rewrite(text, &mut |source| {
        let mut edits = Vec::new();
        let mut offset = 0;
        let mut size = source.len();
        for (start, _) in source.match_indices('<') {
            if start < offset {
                continue;
            }
            if let Some((end, id)) = candidate(source, start) {
                if let Some(value) = resolve(&id)? {
                    size = size.saturating_sub(end - start).saturating_add(value.len());
                    if size > MAX_TAG_BYTES {
                        return Ok(Vec::new());
                    }
                    edits.push(crate::encoding::Edit { start, end, value });
                }
                offset = end;
            }
        }
        Ok(edits)
    })
}

/// Bounded streaming tag recognizer. UTF-8 and SSE frames are decoded by callers.
#[derive(Clone, Default)]
pub struct TextStream {
    pending: String,
    quote: bool,
    bypass: Option<(char, bool)>,
    limited: bool,
    marker_name: bool,
    encoded_quote: bool,
    bypass_all: bool,
    context_lost: bool,
    backticks: u8,
    fence_run: bool,
    word: String,
}
impl TextStream {
    pub(crate) fn buffered_bytes(&self) -> usize {
        self.pending.len() + usize::from(self.backticks)
    }
    pub(crate) fn at_boundary(&self) -> bool {
        self.pending.is_empty()
            && !self.quote
            && self.bypass.is_none()
            && !self.bypass_all
            && !self.context_lost
            && self.backticks == 0
    }
    pub(crate) fn take_limited(&mut self) -> bool {
        std::mem::take(&mut self.limited)
    }
    pub fn push(
        &mut self,
        text: &str,
        finish: bool,
        mut restore: impl FnMut(&str) -> AppResult<String>,
    ) -> AppResult<String> {
        let mut ready = String::new();
        for ch in text.chars() {
            let quote_allowed = ch != '\'' || crate::encoding::apostrophe_starts_quote(&self.word);
            if ch.is_alphanumeric() || ch == '_' {
                if self.word.len() < 16 {
                    self.word.push(ch);
                }
            } else {
                self.word.clear();
            }
            if self.bypass_all {
                ready.push(ch);
                continue;
            }
            if let Some((quote, escaped)) = self.bypass.as_mut() {
                ready.push(ch);
                if *escaped {
                    *escaped = false;
                } else if ch == '\\' {
                    *escaped = true;
                } else if ch == *quote {
                    self.bypass = None;
                }
                continue;
            }
            if self.pending.is_empty() && !self.quote && ch == '\'' && !quote_allowed {
                ready.push(ch);
                continue;
            }
            if self.pending.is_empty() && !self.quote {
                if ch == '`' {
                    if self.fence_run {
                        ready.push(ch);
                        continue;
                    }
                    self.backticks += 1;
                    if self.backticks == 3 {
                        ready.push_str("```");
                        self.backticks = 0;
                        self.fence_run = true;
                    }
                    continue;
                }
                self.fence_run = false;
                if self.backticks == 1 {
                    self.pending.push('`');
                    self.quote = true;
                } else if self.backticks == 2 {
                    ready.push_str("``");
                }
                self.backticks = 0;
            }
            if self.pending.is_empty() && !matches!(ch, '<' | '&' | '%' | '\\' | '\'' | '"' | '`') {
                ready.push(ch);
                continue;
            }
            if self.pending.is_empty() {
                self.quote = matches!(ch, '\'' | '"' | '`');
            }
            self.pending.push(ch);
            if !self.quote && !self.marker_name {
                match crate::encoding::marker_prefix(&self.pending) {
                    crate::encoding::Prefix::Ordinary => {
                        let mut prefix = std::mem::take(&mut self.pending);
                        prefix.pop();
                        ready.push_str(&prefix);
                        if ch == '\'' && !quote_allowed {
                            ready.push(ch);
                        } else if matches!(ch, '<' | '&' | '%' | '\\' | '\'' | '"' | '`') {
                            if ch == '`' {
                                self.backticks = 1;
                                continue;
                            }
                            self.pending.push(ch);
                            self.quote = matches!(ch, '\'' | '"' | '`');
                        } else {
                            ready.push(ch);
                        }
                        continue;
                    }
                    crate::encoding::Prefix::Quoted => {
                        self.quote = true;
                        self.encoded_quote = !self.pending.starts_with(['\'', '"', '`']);
                    }
                    crate::encoding::Prefix::Marker => self.marker_name = true,
                    crate::encoding::Prefix::Partial => {}
                }
            }
            if self.quote {
                if self.pending.len() >= 64 * 1024 {
                    self.context_lost = true;
                    self.limited = crate::encoding::has_marker(&self.pending);
                    self.bypass_all = self.encoded_quote;
                    self.marker_name = false;
                    self.encoded_quote = false;
                    self.bypass = self
                        .pending
                        .chars()
                        .next()
                        .map(|quote| (quote, self.pending.ends_with('\\')));
                    ready.push_str(&std::mem::take(&mut self.pending));
                    self.quote = false;
                    continue;
                }
                let closes_quote = matches!(ch, '\'' | '"' | '`')
                    && self.pending.len() > 1
                    && self.pending.starts_with(ch)
                    && self.pending.as_bytes()[..self.pending.len() - 1]
                        .iter()
                        .rev()
                        .take_while(|b| **b == b'\\')
                        .count()
                        % 2
                        == 0;
                if (closes_quote
                    || (self.encoded_quote
                        && (matches!(ch, ';' | '\'' | '"' | '`')
                            || self.pending.ends_with("22")
                            || self.pending.ends_with("27")
                            || self.pending.ends_with("60"))))
                    && crate::encoding::complete_quoted(&self.pending)
                {
                    ready.push_str(&restore(&std::mem::take(&mut self.pending))?);
                    self.quote = false;
                    self.encoded_quote = false;
                    self.marker_name = false;
                } else if closes_quote && !crate::encoding::has_marker_name(&self.pending) {
                    // Closed, but not decodable (`"\d+"`, `"C:\Users"`): it
                    // holds no reference, so there is nothing to wait for.
                    ready.push_str(&std::mem::take(&mut self.pending));
                    self.quote = false;
                    self.encoded_quote = false;
                    self.marker_name = false;
                }
                continue;
            }
            // Do not attempt a decode on every character of a long tag. All
            // supported closing representations terminate with these bytes.
            if matches!(ch, '>' | ';' | 'e' | 'E')
                && crate::encoding::complete_marker(&self.pending)
            {
                ready.push_str(&restore(&std::mem::take(&mut self.pending))?);
                self.marker_name = false;
            } else if matches!(ch, '>' | ';' | 'e' | 'E')
                && crate::encoding::complete_nonreference_markup(&self.pending)
            {
                ready.push_str(&std::mem::take(&mut self.pending));
                self.marker_name = false;
            } else if self.pending.len() >= 64 * 1024
                || (self.pending.len() > 512 && !crate::encoding::has_marker_name(&self.pending))
            {
                self.context_lost |= self.pending.len() >= 64 * 1024;
                ready.push_str(&std::mem::take(&mut self.pending));
                self.marker_name = false;
                self.encoded_quote = false;
            }
        }
        if finish {
            for _ in 0..self.backticks {
                ready.push('`');
            }
            self.backticks = 0;
            self.fence_run = false;
            ready.push_str(&restore(&std::mem::take(&mut self.pending))?);
            self.quote = false;
            self.bypass = None;
            self.marker_name = false;
            self.encoded_quote = false;
            self.bypass_all = false;
            self.context_lost = false;
            self.word.clear();
        }
        Ok(ready)
    }
}

// Opaque provider reasoning/compaction must stay byte-for-byte intact. A
// fingerprint authorizes only the references carried by that exact returned
// state, within the same authenticated owner and explicit conversation.
fn opaque_values(value: &Value) -> Vec<&str> {
    fn collect<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
        match value {
            Value::Object(map) => {
                if map.get("type").and_then(Value::as_str).is_some_and(|kind| {
                    matches!(kind, "reasoning" | "compaction" | "compaction_summary")
                }) {
                    if let Some(text) = map
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        out.push(text);
                    }
                }
                for value in map.values() {
                    collect(value, out);
                }
            }
            Value::Array(values) => {
                for value in values {
                    collect(value, out);
                }
            }
            _ => {}
        }
    }
    let mut values = Vec::new();
    collect(value, &mut values);
    values
}
/// A request capability over a durable owner/session record. Each request has
/// its own allowed-reference set; OS records are never searched globally.
type Detector = dyn Fn(&mut Value) -> AppResult<Vec<String>> + Send + Sync;
type AsyncDetector = dyn Fn(Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<Value>> + Send>>
    + Send
    + Sync;
/// Safe store inventory; browsing does not refresh the owner's inactivity timer.
#[derive(Clone, Debug, serde::Serialize)]
pub struct StoredSecret {
    pub reference_id: String,
    pub placeholder: String,
    pub masked_value: String,
    pub last_used_at: u64,
    pub expires_at: u64,
    pub expired: bool,
    pub revoked: bool,
}

/// Metadata-only notification: original credential bytes never leave the vault.
#[derive(Clone, Debug)]
pub struct SecretOperation {
    pub action: &'static str,
    pub reference_id: String,
    pub location: String,
    pub occurrences: usize,
    /// Text around the reference's first occurrence, taken from the side of
    /// the exchange that carries the reference tag, never the original.
    pub excerpt: Option<String>,
}

/// Characters of surrounding text kept on each side of a reference.
const EXCERPT_CONTEXT: usize = 120;

/// Text around the first occurrence of each reference tag in `text`.
fn reference_excerpts(text: &str) -> BTreeMap<String, String> {
    let mut excerpts = BTreeMap::new();
    let mut offset = 0;
    for (start, _) in text.match_indices('<') {
        if start < offset {
            continue;
        }
        if let Some((end, id, _)) = reference(text, start) {
            excerpts.entry(id).or_insert_with(|| {
                let mut from = start.saturating_sub(EXCERPT_CONTEXT);
                while !text.is_char_boundary(from) {
                    from += 1;
                }
                let mut to = (end + EXCERPT_CONTEXT).min(text.len());
                while !text.is_char_boundary(to) {
                    to -= 1;
                }
                let mut excerpt = String::new();
                if from > 0 {
                    excerpt.push('…');
                }
                excerpt.push_str(&text[from..to]);
                if to < text.len() {
                    excerpt.push('…');
                }
                excerpt
            });
            offset = end;
        }
    }
    excerpts
}
type OperationObserver = dyn Fn(SecretOperation) + Send + Sync;
/// True means the original is explicitly allowed and must not be newly masked.
type MaskExemptions = dyn Fn(&[&str]) -> Vec<bool> + Send + Sync;

fn reference_counts(text: &str) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let mut offset = 0;
    for (start, _) in text.match_indices('<') {
        if start < offset {
            continue;
        }
        if let Some((end, id, _)) = reference(text, start) {
            *counts.entry(id).or_default() += 1;
            offset = end;
        }
    }
    counts
}

type Originals = BTreeMap<String, Zeroizing<String>>;

/// Finds all originals in one pass, however many there are.
struct Finder(Option<AhoCorasick>);
impl Finder {
    fn new<'a>(originals: impl Iterator<Item = &'a str>) -> AppResult<Self> {
        let originals: Vec<_> = originals.collect();
        if originals.iter().all(|original| original.is_empty()) {
            return Ok(Self(None));
        }
        AhoCorasick::builder()
            // The faster kind takes far more memory for long originals.
            .kind(Some(AhoCorasickKind::ContiguousNFA))
            .build(originals)
            .map(|finder| Self(Some(finder)))
            .map_err(|_| AppError::Internal("Too many secrets to search for".into()))
    }
    fn found_in(&self, text: &str) -> bool {
        self.0.as_ref().is_some_and(|finder| {
            let mut found = finder.find_overlapping_iter(text);
            found.any(|m| !m.is_empty())
        })
    }
    /// Start, end and number of every original in the text. They may overlap.
    fn all(&self, text: &str) -> Vec<(usize, usize, usize)> {
        let found = self.0.iter();
        let found = found.flat_map(|finder| finder.find_overlapping_iter(text));
        found
            .map(|m| (m.start(), m.end(), m.pattern().as_usize()))
            .filter(|(start, end, _)| start < end)
            .collect()
    }
}

/// Whether a secret may be put in for its reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Allowed,
    Refused,
    /// The user wants to be asked.
    Ask,
}

/// Decides about the secrets whose use the user wants to be asked about.
#[async_trait::async_trait]
pub trait UseGuard: Send + Sync {
    /// Whether it asks about anything at all.
    fn active(&self) -> bool;
    fn check(&self, client: &str, secret: &str) -> Use;
    /// Whether `client` may use a reference to this secret that another
    /// client got.
    fn shares(&self, client: &str, secret: &str) -> bool;
    /// Ask whether `client` may have it for `tool`, or for what its model
    /// wrote if that is empty. `context` has the reference in its place.
    async fn ask(&self, client: &str, secret: &str, tool: &str, context: &str) -> bool;
}

/// A reference that was left in place until the user has decided.
struct Undecided {
    id: String,
    secret: Zeroizing<String>,
    excerpt: String,
}

/// What the content of a request is masked with.
struct Masking {
    /// As they were read, to see what was added.
    entries: Originals,
    /// Without those the user exempted, and with those added since.
    masking: Originals,
    finder: Finder,
    /// Secrets that are masked whether or not this client has used them.
    known: Option<Arc<KnownSecrets>>,
}

struct RestoredText {
    value: String,
    counts: BTreeMap<String, usize>,
    excerpts: BTreeMap<String, String>,
    changed: bool,
    unresolved: bool,
    /// The user has to decide first, and then it is done again.
    undecided: bool,
}

pub struct Vault {
    storage: Arc<dyn KeychainStorage>,
    account: String,
    owner: String,
    allowed: Mutex<HashSet<String>>,
    ephemeral: bool,
    retention_pin: bool,
    observer: Mutex<Option<Arc<OperationObserver>>>,
    mask_exemptions: Mutex<Option<Arc<MaskExemptions>>>,
    epoch: Mutex<Option<u64>>,
    generation: Mutex<Option<u64>>,
    restored: AtomicBool,
    protection_limited: AtomicBool,
    signed_unmasked: AtomicBool,
    identity_unmasked: AtomicBool,
    scanned: AtomicBool,
    restore_only: AtomicBool,
    known: Mutex<Option<Arc<KnownSecrets>>>,
    guard: Mutex<Option<Arc<dyn UseGuard>>>,
    /// What the user decided for this request, by the id of the reference.
    decisions: Mutex<BTreeMap<String, bool>>,
    undecided: Mutex<Vec<Undecided>>,
    detector: Mutex<Option<Arc<Detector>>>,
    async_detector: Mutex<Option<Arc<AsyncDetector>>>,
    contract: Mutex<crate::schema::ResponseContract>,
}
impl Vault {
    pub fn new(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        session: &str,
        ephemeral: bool,
    ) -> Self {
        let account = key(owner, session);
        pin(&account);
        Self {
            storage,
            account,
            owner: owner.into(),
            allowed: Mutex::new(HashSet::new()),
            ephemeral,
            retention_pin: true,
            observer: Mutex::new(None),
            mask_exemptions: Mutex::new(None),
            epoch: Mutex::new(None),
            generation: Mutex::new(None),
            restored: AtomicBool::new(false),
            protection_limited: AtomicBool::new(false),
            signed_unmasked: AtomicBool::new(false),
            identity_unmasked: AtomicBool::new(false),
            scanned: AtomicBool::new(false),
            restore_only: AtomicBool::new(false),
            known: Mutex::new(None),
            guard: Mutex::new(None),
            decisions: Mutex::new(BTreeMap::new()),
            undecided: Mutex::new(Vec::new()),
            detector: Mutex::new(None),
            async_detector: Mutex::new(None),
            contract: Mutex::new(crate::schema::ResponseContract::default()),
        }
    }
    /// Continue resolving issued references without masking new outbound data,
    /// except for [known secrets](Self::set_known).
    pub fn set_restore_only(&self) {
        self.restore_only.store(true, Ordering::Release);
    }
    /// Mask these wherever they occur, also when only restoring.
    pub fn set_known(&self, known: Arc<KnownSecrets>) {
        *self.known.lock().expect("known secrets") = Some(known);
    }
    pub fn set_guard(&self, guard: Arc<dyn UseGuard>) {
        *self.guard.lock().expect("use guard") = Some(guard);
    }
    fn guard(&self) -> Option<Arc<dyn UseGuard>> {
        let guard = self.guard.lock().ok()?.clone()?;
        guard.active().then_some(guard)
    }
    /// Whether [`decide`](Self::decide) may have something to ask.
    pub fn asks(&self) -> bool {
        self.guard().is_some()
    }
    fn may_use(&self, guard: &dyn UseGuard, id: &str, secret: &str) -> Use {
        let decided = self.decisions.lock().ok();
        match decided.and_then(|decided| decided.get(id).copied()) {
            Some(true) => Use::Allowed,
            Some(false) => Use::Refused,
            None => guard.check(&self.owner, secret),
        }
    }
    /// Whether references were left in place until the user has decided.
    pub fn waits(&self) -> bool {
        self.undecided.lock().is_ok_and(|u| !u.is_empty())
    }
    /// Ask the user about the references that were left in place. Returns
    /// whether there were any: then it has to be restored again.
    pub async fn decide(&self, tool: &str, context: Option<&str>) -> bool {
        let undecided = match self.undecided.lock() {
            Ok(mut undecided) => std::mem::take(&mut *undecided),
            Err(_) => return false,
        };
        if undecided.is_empty() {
            return false;
        }
        for Undecided {
            id,
            secret,
            excerpt,
        } in undecided
        {
            let decided = |id: &str| self.decisions.lock().map_or(true, |d| d.contains_key(id));
            if decided(&id) {
                continue;
            }
            let allowed = match self.guard() {
                Some(guard) => {
                    let context = context.unwrap_or(&excerpt);
                    guard.ask(&self.owner, &secret, tool, context).await
                }
                None => true,
            };
            if let Ok(mut decisions) = self.decisions.lock() {
                decisions.insert(id, allowed);
            }
        }
        true
    }
    /// The known secrets, if there are any to look for.
    fn known(&self) -> Option<Arc<KnownSecrets>> {
        let known = self.known.lock().ok()?.clone()?;
        known.in_use().then_some(known)
    }
    /// Nothing in a request is to be masked.
    fn masks_nothing(&self) -> bool {
        self.restore_only.load(Ordering::Acquire) && self.known().is_none()
    }
    fn exempt(&self, value: &str) -> bool {
        let policy = self.mask_exemptions.lock().ok().and_then(|p| p.clone());
        policy.is_some_and(|policy| policy(&[value]).first() == Some(&true))
    }
    /// Take known secrets out of a text without leaving a reference; `None`
    /// if there are none.
    fn remove_known(&self, text: &str) -> AppResult<Option<String>> {
        let Some(known) = self.known() else {
            return Ok(None);
        };
        known.mask(text, &|value| self.exempt(value))
    }
    /// Say when known secrets cannot be looked for now; the request goes on.
    /// A lost key stays lost, and is not reported with every request.
    fn report_known_problem(&self) {
        let problem = self.known().and_then(|known| known.problem());
        if let Some(problem @ crate::known::Problem::Unavailable { .. }) = problem {
            self.protection_diagnostic(&problem.message());
        }
    }
    pub fn set_detector(&self, detector: Arc<Detector>) {
        *self.detector.lock().expect("detector lock") = Some(detector);
    }
    pub fn set_request_contract(&self, request: &Value) -> AppResult<()> {
        if self.set_request_contract_inner(request).is_err() {
            self.protection_diagnostic(
                "Restoration contract unavailable; request forwarded without contract validation",
            );
            if let Ok(mut contract) = self.contract.lock() {
                *contract = Default::default();
            }
        }
        Ok(())
    }
    fn set_request_contract_inner(&self, request: &Value) -> AppResult<()> {
        // The provider sees masked schemas. Validate the eventual local values
        // against the original schema, including secret-valued enums and keys.
        let mut request = request.clone();
        fn restore_schemas(vault: &Vault, tools: &mut Value) -> AppResult<()> {
            if let Some(tools) = tools.as_array_mut() {
                for tool in tools {
                    if tool["type"] == "namespace" {
                        restore_schemas(vault, &mut tool["tools"])?;
                    } else {
                        let function = if tool.get("function").is_some() {
                            &mut tool["function"]
                        } else {
                            tool
                        };
                        for key in ["parameters", "input_schema"] {
                            if let Some(schema) = function.get_mut(key) {
                                visit(
                                    schema,
                                    &mut |text, _| {
                                        vault.restore_text_impl(
                                            text,
                                            false,
                                            "Contract validation",
                                            false,
                                        )
                                    },
                                    false,
                                )?;
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        if let Some(tools) = request.get_mut("tools") {
            restore_schemas(self, tools)?;
        }
        if let Some(items) = request.get_mut("input").and_then(Value::as_array_mut) {
            for item in items
                .iter_mut()
                .filter(|item| item["type"] == "additional_tools")
            {
                restore_schemas(self, &mut item["tools"])?;
            }
        }
        for path in ["/response_format/json_schema/schema", "/text/format/schema"] {
            if let Some(schema) = request.pointer_mut(path) {
                visit(
                    schema,
                    &mut |text, _| {
                        self.restore_text_impl(text, false, "Contract validation", false)
                    },
                    false,
                )?;
            }
        }
        *self.contract.lock().map_err(|_| error())? =
            crate::schema::ResponseContract::from_request(&request, false).unwrap_or_default();
        Ok(())
    }
    pub fn set_mask_exemptions(&self, exemptions: Arc<MaskExemptions>) {
        *self.mask_exemptions.lock().expect("secret mask exemptions") = Some(exemptions);
    }
    fn exemption_ids(&self, entries: &BTreeMap<String, Zeroizing<String>>) -> HashSet<String> {
        let policy = self
            .mask_exemptions
            .lock()
            .ok()
            .and_then(|policy| policy.clone());
        let Some(policy) = policy else {
            return HashSet::new();
        };
        let decisions = policy(
            &entries
                .values()
                .map(|value| value.as_str())
                .collect::<Vec<_>>(),
        );
        if decisions.len() != entries.len() {
            return HashSet::new();
        }
        entries
            .keys()
            .zip(decisions)
            .filter(|(_, exempt)| *exempt)
            .map(|(id, _)| id.clone())
            .collect()
    }
    /// Read policy status without touching activity timestamps or removing capabilities.
    pub fn mask_exempt_references(&self) -> AppResult<HashSet<String>> {
        let entries = {
            let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
            self.load()?
        };
        // Outside the lock: a decision may need a slow key derivation per
        // value, and every masked request of every client waits for the lock.
        Ok(self.exemption_ids(&entries))
    }

    pub fn set_operation_observer(&self, observer: Arc<OperationObserver>) {
        let persistence = observer.clone();
        self.storage.observe_persistence(Arc::new(move |event| {
            persistence(SecretOperation {
                action: if event.recovered {
                    "storage_recovered"
                } else {
                    "storage_warning"
                },
                reference_id: String::new(),
                excerpt: None,
                location: event.message(),
                occurrences: 1,
            });
        }));
        *self.observer.lock().expect("secret operation observer") = Some(observer);
        self.report_persistence_events();
    }
    fn report_persistence_events(&self) {
        if !self
            .observer
            .lock()
            .is_ok_and(|observer| observer.is_some())
        {
            return;
        }
        for event in self.storage.take_persistence_events() {
            self.notify_operations(
                if event.recovered {
                    "storage_recovered"
                } else {
                    "storage_warning"
                },
                &event.message(),
                BTreeMap::from([(String::new(), 1)]),
            );
        }
    }
    fn notify_operations(
        &self,
        action: &'static str,
        location: &str,
        counts: BTreeMap<String, usize>,
    ) {
        self.notify_operations_with(action, location, counts, BTreeMap::new());
    }
    fn notify_operations_with(
        &self,
        action: &'static str,
        location: &str,
        counts: BTreeMap<String, usize>,
        mut excerpts: BTreeMap<String, String>,
    ) {
        let observer = self
            .observer
            .lock()
            .ok()
            .and_then(|observer| observer.clone());
        if let Some(observer) = observer {
            for (reference_id, occurrences) in counts {
                observer(SecretOperation {
                    action,
                    excerpt: excerpts.remove(&reference_id),
                    reference_id,
                    location: location.into(),
                    occurrences,
                });
            }
        }
    }
    fn resolve_text(&self, text: &str, strict: bool) -> AppResult<RestoredText> {
        if !crate::encoding::has_marker(text) {
            return Ok(RestoredText {
                value: text.into(),
                counts: BTreeMap::new(),
                excerpts: BTreeMap::new(),
                changed: false,
                unresolved: false,
                undecided: false,
            });
        }
        let entries = {
            let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
            self.load()?
        };
        let allowed = self.allowed.lock().map_err(|_| storage_error())?.clone();
        let guard = self.guard();
        let mut counts = BTreeMap::new();
        let mut unresolved = false;
        let mut refused = false;
        let mut undecided = Vec::new();
        let value = restore_text(text, strict, |id| {
            let own = entries.get(id).filter(|_| allowed.contains(id));
            if let Some(secret) = own.cloned().or_else(|| self.shared(id)) {
                let secret = &secret;
                let allowed = guard.as_ref().map_or(Use::Allowed, |guard| {
                    self.may_use(guard.as_ref(), id, secret)
                });
                match allowed {
                    Use::Allowed => {}
                    Use::Refused => {
                        refused = true;
                        return Ok(None);
                    }
                    Use::Ask => {
                        undecided.push((id.to_owned(), Zeroizing::new(secret.to_string())));
                        return Ok(None);
                    }
                }
                *counts.entry(id.to_owned()).or_default() += 1;
                Ok(Some(secret.to_string()))
            } else {
                unresolved = true;
                Ok(None)
            }
        })?;
        let changed = value != text;
        unresolved |= !changed && !refused && undecided.is_empty();
        if refused {
            self.diagnostic(
                "The user did not allow the use of a password; its reference was left in place",
            );
        }
        let waits = !undecided.is_empty();
        if waits {
            let mut excerpts = reference_excerpts(text);
            let undecided = undecided.into_iter().map(|(id, secret)| Undecided {
                excerpt: excerpts.remove(&id).unwrap_or_default(),
                id,
                secret,
            });
            self.undecided
                .lock()
                .map_err(|_| storage_error())?
                .extend(undecided);
        }
        // Context comes from the incoming text, which carries the tags.
        let excerpts = if changed {
            let mut excerpts = reference_excerpts(text);
            excerpts.retain(|id, _| counts.contains_key(id));
            excerpts
        } else {
            BTreeMap::new()
        };
        Ok(RestoredText {
            value,
            counts,
            excerpts,
            changed,
            unresolved,
            undecided: waits,
        })
    }
    /// The secret of a reference another client got, if this one may use it
    /// too: what goes through the user's tools and what their model writes
    /// are often two clients.
    fn shared(&self, id: &str) -> Option<Zeroizing<String>> {
        let guard = self.guard.lock().ok()?.clone()?;
        let secret = {
            let _lock = STORE_LOCK.lock().ok()?;
            let owners = Self::registered_owners(self.storage.as_ref()).ok()?;
            let others = owners.iter().filter(|owner| **owner != self.owner);
            others.into_iter().find_map(|owner| {
                let other = Self::for_client(self.storage.clone(), owner);
                let index = other.index().ok()?;
                let used = index["scopes"][&other.account].as_u64()?;
                if now().saturating_sub(used) >= RETENTION_SECS {
                    return None;
                }
                other.load_with(&index).ok()?.remove(id)
            })?
        };
        guard.shares(&self.owner, &secret).then_some(secret)
    }
    fn restore_text_impl(
        &self,
        text: &str,
        strict: bool,
        location: &str,
        notify: bool,
    ) -> AppResult<String> {
        match self.resolve_text(text, strict) {
            Ok(restored) => {
                if notify && !restored.undecided {
                    if restored.changed {
                        self.restored.store(true, Ordering::Release);
                        self.notify_operations_with(
                            "restore",
                            location,
                            restored.counts,
                            restored.excerpts,
                        );
                    }
                    if restored.unresolved {
                        self.diagnostic("Possible secret reference was not restored; content passed through unchanged");
                    }
                }
                Ok(restored.value)
            }
            Err(_) => {
                if notify {
                    self.diagnostic("Possible secret could not be restored safely; content passed through unchanged");
                }
                Ok(text.into())
            }
        }
    }
    pub fn diagnostic(&self, message: &str) {
        self.notify_operations(
            "restore_warning",
            message,
            BTreeMap::from([(String::new(), 1)]),
        );
    }
    /// Explicit local administration distinguishes a missing mapping from a
    /// literal reference; response restoration itself always permits fallback.
    pub fn reveal_reference(&self, id: &str) -> AppResult<Option<String>> {
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let entries = self.load()?;
        let id = id.to_ascii_lowercase();
        let allowed = self.allowed.lock().map_err(|_| storage_error())?;
        Ok(entries
            .get(&id)
            .filter(|_| allowed.contains(&id))
            .map(|s| s.to_string()))
    }
    pub fn set_async_detector(&self, detector: Arc<AsyncDetector>) {
        *self.async_detector.lock().expect("async secret detector") = Some(detector);
    }
    pub fn knows(&self, secret: &str) -> AppResult<bool> {
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        Ok(self.load()?.values().any(|s| s.as_str() == secret))
    }
    fn activity_due(&self, index: &Value) -> bool {
        let recorded = index["scopes"][&self.account].as_u64();
        recorded.is_none_or(|at| now().abs_diff(at) >= ACTIVITY_SECS)
    }
    /// Keep the references from expiring.
    fn record_activity(&self) -> AppResult<()> {
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let mut index = self.index()?;
        let revoked = index["revoked"] == true || index["revoked_scopes"][&self.account] == true;
        // They may have been purged during the request.
        if revoked || self.check_epoch(&index).is_err() || !self.activity_due(&index) {
            return Ok(());
        }
        index["scopes"][&self.account] = Value::from(now());
        self.save_index(&index)
    }
    fn index_key(&self) -> String {
        format!("index-{}", key(&self.owner, ""))
    }
    fn index(&self) -> AppResult<Value> {
        match self
            .storage
            .get(SERVICE, &self.index_key())
            .map_err(|_| storage_error())?
        {
            Some(raw) => match parse_index(&raw) {
                Ok(index) => Ok(index),
                Err(error)
                    if self.storage.quarantine_unreadable_with_reason(
                        SERVICE,
                        &self.index_key(),
                        &error.to_string(),
                    ) =>
                {
                    Ok(serde_json::json!({"scopes":{},"responses":{},"revoked_scopes":{}}))
                }
                Err(error) => Err(error),
            },
            None => Ok(serde_json::json!({"scopes":{},"responses":{},"revoked_scopes":{}})),
        }
    }
    fn save_index(&self, index: &Value) -> AppResult<()> {
        // Metadata only. Written first so removed clients and interrupted native
        // deletions remain discoverable across application restarts.
        let mut owners = Self::registered_owners(self.storage.as_ref())?;
        if owners.insert(self.owner.clone()) {
            self.storage
                .store(
                    SERVICE,
                    OWNERS,
                    &serde_json::to_string(&owners).map_err(|_| storage_error())?,
                )
                .map_err(|_| storage_error())?;
        }
        self.storage
            .store(SERVICE, &self.index_key(), &index.to_string())
            .map_err(|_| storage_error())
    }
    pub fn bind_opaque(&self, value: &Value) -> AppResult<()> {
        // Every request of the client may use all of its references anyway.
        if self.client_scoped() {
            return Ok(());
        }
        let values = opaque_values(value);
        if values.is_empty() || !self.active() {
            return Ok(());
        }
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let entries = self.load()?;
        let ids = self
            .allowed
            .lock()
            .map_err(|_| storage_error())?
            .iter()
            .filter(|id| entries.contains_key(*id))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let mut index = self.index()?;
        if index.get("opaque").is_none() {
            index["opaque"] = serde_json::json!({});
        }
        for value in values {
            index["opaque"][key("opaque", value)] =
                serde_json::json!({"account":self.account,"ids":ids});
        }
        index["scopes"][&self.account] = Value::from(now());
        self.save_index(&index)
    }
    pub fn bind_response(&self, id: &str) -> AppResult<()> {
        if self.client_scoped() {
            return Ok(());
        }
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let entries = self.load()?;
        self.save(&entries)?;
        let mut index = self.index()?;
        index["responses"][id] = Value::String(self.account.clone());
        self.save_index(&index)
    }
    /// Resolve an owned provider response binding. Provider IDs are opaque;
    /// an untracked ID is not an invalid request and grants no secret access.
    /// Storage failures and explicit revocations still fail closed.
    pub fn find_response(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        id: &str,
    ) -> AppResult<Option<Self>> {
        let mut vault = Self::new(storage, owner, "", false);
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let index = vault.index()?;
        if index["revoked"] == true {
            return Err(error());
        }
        let Some(binding) = index["responses"].get(id) else {
            return Ok(None);
        };
        let account = binding.as_str().ok_or_else(storage_error)?.to_owned();
        if index["revoked_scopes"][&account] == true {
            return Err(error());
        }
        unpin(&vault.account);
        vault.account = account;
        pin(&vault.account);
        if vault
            .storage
            .get(SERVICE, &vault.account)
            .map_err(|_| storage_error())?
            .is_none()
        {
            return Ok(None);
        }
        let entries = vault.load()?;
        vault
            .allowed
            .lock()
            .map_err(|_| storage_error())?
            .extend(entries.keys().cloned());
        Ok(Some(vault))
    }
    /// An explicit authenticated owner/session identity can recover only its
    /// own native record, including when the provider omits continuation IDs.
    pub fn find_session(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        session: &str,
    ) -> AppResult<Option<Self>> {
        let vault = Self::new(storage, owner, session, false);
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let index = vault.index()?;
        if index["revoked"] == true || index["revoked_scopes"][&vault.account] == true {
            return Err(error());
        }
        if vault
            .storage
            .get(SERVICE, &vault.account)
            .map_err(|_| storage_error())?
            .is_none()
        {
            return Ok(None);
        }
        let entries = vault.load()?;
        vault
            .allowed
            .lock()
            .map_err(|_| storage_error())?
            .extend(entries.keys().cloned());
        Ok(Some(vault))
    }
    pub fn find_scope(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        previous: Option<&str>,
        session: Option<&str>,
    ) -> AppResult<Option<Self>> {
        if let Some(id) = previous {
            if let Some(vault) = Self::find_response(storage.clone(), owner, id)? {
                return Ok(Some(vault));
            }
        }
        match session {
            Some(id) => Self::find_session(storage, owner, id),
            None => Ok(None),
        }
    }
    /// Persistent mappings belong to an authenticated client. Session/response
    /// identities are diagnostic links, never required to recover its secrets.
    /// Preserve existing IDs when upgrading conversation-based records.
    pub fn find_client(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        retention_secs: u64,
    ) -> AppResult<Option<Self>> {
        let vault = Self::new(storage.clone(), owner, "client-secret-map-v2", false);
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let mut index = vault.index()?;
        if index["revoked"] == true {
            return Err(error());
        }
        if index["scopes"][&vault.account]
            .as_u64()
            .is_some_and(|updated| now().saturating_sub(updated) >= retention_secs)
            && ACTIVE
                .lock()
                .map_err(|_| storage_error())?
                .get(&vault.account)
                .copied()
                .unwrap_or_default()
                <= 1
        {
            index["revoked_scopes"][&vault.account] = Value::Bool(true);
            vault.save_index(&index)?;
            vault
                .storage
                .delete(SERVICE, &vault.account)
                .map_err(|_| storage_error())?;
            index["scopes"]
                .as_object_mut()
                .ok_or_else(storage_error)?
                .remove(&vault.account);
            index["responses"]
                .as_object_mut()
                .ok_or_else(storage_error)?
                .retain(|_, v| v.as_str() != Some(&vault.account));
            index["opaque"]
                .as_object_mut()
                .ok_or_else(storage_error)?
                .retain(|_, v| v["account"].as_str() != Some(&vault.account));
            index["revoked_scopes"]
                .as_object_mut()
                .ok_or_else(storage_error)?
                .remove(&vault.account);
            vault.save_index(&index)?;
            return Ok(None);
        }
        let mut entries = vault.load()?;
        if index["client_record"].as_str() != Some(&vault.account) {
            let scopes = index["scopes"]
                .as_object()
                .ok_or_else(storage_error)?
                .clone();
            let mut migrated = HashSet::new();
            for (account, updated) in scopes {
                if account == vault.account
                    || index["revoked_scopes"][&account] == true
                    || now().saturating_sub(updated.as_u64().ok_or_else(storage_error)?)
                        >= retention_secs
                {
                    continue;
                }
                let mut legacy = Self::new(storage.clone(), owner, "", false);
                unpin(&legacy.account);
                legacy.account = account.clone();
                pin(&legacy.account);
                for (id, value) in legacy.load()? {
                    if entries.get(&id).is_some_and(|existing| existing != &value) {
                        return Err(storage_error());
                    }
                    entries.insert(id, value);
                }
                migrated.insert(account);
            }
            if entries.is_empty() {
                return Ok(None);
            }
            vault.save(&entries)?;
            index = vault.index()?;
            if let Some(responses) = index["responses"].as_object_mut() {
                for account in responses.values_mut() {
                    if account.as_str().is_some_and(|a| migrated.contains(a)) {
                        *account = Value::String(vault.account.clone());
                    }
                }
            }
            if let Some(opaque) = index["opaque"].as_object_mut() {
                for binding in opaque.values_mut() {
                    if binding["account"]
                        .as_str()
                        .is_some_and(|a| migrated.contains(a))
                    {
                        binding["account"] = Value::String(vault.account.clone());
                    }
                }
            }
            index["client_record"] = Value::String(vault.account.clone());
            vault.save_index(&index)?;
        }
        if entries.is_empty() {
            return Ok(None);
        }
        if vault.activity_due(&index) {
            index["scopes"][&vault.account] = Value::from(now());
            // Written for each response by earlier versions, and never read.
            for name in ["responses", "opaque"] {
                index[name] = serde_json::json!({});
            }
            vault.save_index(&index)?;
        }
        vault
            .allowed
            .lock()
            .map_err(|_| storage_error())?
            .extend(entries.keys().cloned());
        Ok(Some(vault))
    }

    pub fn client_scoped(&self) -> bool {
        self.account == key(&self.owner, "client-secret-map-v2")
    }

    pub fn for_client(storage: Arc<dyn KeychainStorage>, owner: &str) -> Self {
        Self::new(storage, owner, "client-secret-map-v2", false)
    }

    pub fn continue_response(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        id: &str,
    ) -> AppResult<Self> {
        Self::find_response(storage, owner, id)?.ok_or_else(error)
    }
    fn registered_owners(
        storage: &dyn KeychainStorage,
    ) -> AppResult<std::collections::BTreeSet<String>> {
        let raw = storage.get(SERVICE, OWNERS).map_err(|_| storage_error())?;
        match raw {
            None => Ok(Default::default()),
            Some(raw) => match serde_json::from_str(&raw) {
                Ok(owners) => Ok(owners),
                Err(error)
                    if storage.quarantine_unreadable_with_reason(
                        SERVICE,
                        OWNERS,
                        &format!("Invalid secret owner registry: {error}"),
                    ) =>
                {
                    Ok(Default::default())
                }
                Err(_) => Err(storage_error()),
            },
        }
    }
    pub fn stored_owners(
        storage: &dyn KeychainStorage,
    ) -> AppResult<std::collections::BTreeSet<String>> {
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        Self::registered_owners(storage)
    }
    /// Retry cleanup for owners removed from settings, including after restart.
    pub fn cleanup_registered(
        storage: Arc<dyn KeychainStorage>,
        live_owners: &[String],
        ttl_secs: u64,
    ) -> AppResult<()> {
        let mut owners = {
            let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
            Self::registered_owners(storage.as_ref())?
        };
        // Adopt live scopes created before the durable owner registry existed.
        owners.extend(live_owners.iter().cloned());
        let mut failed = false;
        for owner in owners {
            let result = if live_owners.contains(&owner) {
                Self::cleanup_client(storage.clone(), &owner, ttl_secs)
            } else {
                Self::forget_client(storage.clone(), &owner)
            };
            if result.is_err() {
                failed = true;
            }
        }
        if failed {
            Err(storage_error())
        } else {
            Ok(())
        }
    }
    pub fn cleanup_client(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        ttl_secs: u64,
    ) -> AppResult<()> {
        let vault = Self::new(storage, owner, "\0cleanup", false);
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let Some(raw) = vault
            .storage
            .get(SERVICE, &vault.index_key())
            .map_err(|_| storage_error())?
        else {
            return Ok(());
        };
        let mut index = parse_index(&raw)?;
        let scopes = index["scopes"].as_object().ok_or_else(storage_error)?;
        let expired: Vec<_> = scopes
            .iter()
            .filter(|(account, updated)| {
                now().saturating_sub(updated.as_u64().unwrap_or_default()) >= ttl_secs
                    && !ACTIVE
                        .lock()
                        .expect("active secret scopes")
                        .contains_key(*account)
            })
            .map(|(account, _)| account.clone())
            .collect();
        // Clients of versions without the registry are added to it.
        if expired.is_empty() && vault.is_registered()? {
            return Ok(());
        }
        for account in &expired {
            index["revoked_scopes"][account] = Value::Bool(true);
            // Revoke references before attempting native deletion. Failed deletion
            // leaves the account indexed for a future cleanup attempt.
            if let Some(responses) = index["responses"].as_object_mut() {
                responses.retain(|_, v| v.as_str() != Some(account));
            }
            if let Some(opaque) = index.get_mut("opaque").and_then(Value::as_object_mut) {
                opaque.retain(|_, value| value["account"].as_str() != Some(account));
            }
        }
        vault.save_index(&index)?;
        for account in expired {
            vault
                .storage
                .delete(SERVICE, &account)
                .map_err(|_| storage_error())?;
            index["scopes"]
                .as_object_mut()
                .expect("scope index")
                .remove(&account);
            if let Some(revoked) = index["revoked_scopes"].as_object_mut() {
                revoked.remove(&account);
            }
        }
        vault.save_index(&index)
    }
    pub fn list_client(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
    ) -> AppResult<Vec<StoredSecret>> {
        let vault = Self::for_client(storage, owner);
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let index = vault.index()?;
        let mut values: BTreeMap<String, (Zeroizing<String>, u64, bool)> = BTreeMap::new();
        for (account, updated) in index["scopes"].as_object().ok_or_else(storage_error)? {
            let updated = updated.as_u64().ok_or_else(storage_error)?;
            for (id, original) in vault.load_record(account)? {
                let revoked = index["revoked"] == true
                    || index["revoked_scopes"][account] == true
                    || index["revoked_ids"][&id] == true;
                if let Some((existing, timestamp, existing_revoked)) = values.get_mut(&id) {
                    if existing.as_str() != original.as_str() {
                        return Err(storage_error());
                    }
                    *timestamp = (*timestamp).max(updated);
                    *existing_revoked |= revoked;
                } else {
                    values.insert(id, (original, updated, revoked));
                }
            }
        }
        Ok(values
            .into_iter()
            .map(|(reference_id, (original, last_used_at, revoked))| {
                let chars: Vec<_> = original.chars().collect();
                let masked_value = if chars.len() <= crate::regex_engine::FULLY_MASKED_CHARS {
                    "********".into()
                } else {
                    format!(
                        "{}…{}",
                        chars[..6].iter().collect::<String>(),
                        chars[chars.len() - 4..].iter().collect::<String>()
                    )
                };
                let expires_at = last_used_at.saturating_add(RETENTION_SECS);
                StoredSecret {
                    placeholder: marker(&reference_id),
                    reference_id,
                    masked_value,
                    last_used_at,
                    expires_at,
                    expired: now() >= expires_at,
                    revoked,
                }
            })
            .collect())
    }

    /// Purge one original and all its aliases, or the whole client map. Revocation
    /// precedes native writes/deletes; an interrupted purge cannot restore it.
    pub fn purge_client(
        storage: Arc<dyn KeychainStorage>,
        owner: &str,
        reference_id: Option<&str>,
    ) -> AppResult<usize> {
        let vault = Self::for_client(storage, owner);
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let mut index = vault.index()?;
        let accounts: Vec<_> = index["scopes"]
            .as_object()
            .ok_or_else(storage_error)?
            .keys()
            .cloned()
            .collect();
        let mut records = BTreeMap::new();
        for account in accounts {
            records.insert(account.clone(), vault.load_record(&account)?);
        }
        let target = if let Some(id) = reference_id {
            let id = id.to_ascii_lowercase();
            let Some(target) = records
                .values()
                .find_map(|entries| entries.get(&id))
                .cloned()
            else {
                return Ok(0);
            };
            Some(target)
        } else {
            None
        };
        let mut removed = HashSet::new();
        for entries in records.values_mut() {
            entries.retain(|id, secret| {
                if target
                    .as_ref()
                    .is_none_or(|target| target.as_str() == secret.as_str())
                {
                    removed.insert(id.clone());
                    false
                } else {
                    true
                }
            });
        }
        if records.is_empty() {
            return Ok(0);
        }
        let generation = index["purge_generation"]
            .as_u64()
            .unwrap_or_default()
            .checked_add(1)
            .ok_or_else(storage_error)?;
        index["purge_generation"] = generation.into();
        if let Some(target) = &target {
            if !index["revoked_values"].is_object() {
                index["revoked_values"] = serde_json::json!({});
            }
            index["revoked_values"][key(owner, target)] = generation.into();
        }
        if reference_id.is_none() {
            let epoch = index["epoch"]
                .as_u64()
                .unwrap_or_default()
                .checked_add(1)
                .ok_or_else(storage_error)?;
            index["epoch"] = epoch.into();
            index["revoked"] = true.into();
        }
        for id in &removed {
            index["revoked_ids"][id] = true.into();
        }
        vault.save_index(&index)?;
        for (account, entries) in records {
            if entries.is_empty() {
                vault
                    .storage
                    .delete(SERVICE, &account)
                    .map_err(|_| storage_error())?;
                index["scopes"]
                    .as_object_mut()
                    .ok_or_else(storage_error)?
                    .remove(&account);
                index["responses"]
                    .as_object_mut()
                    .ok_or_else(storage_error)?
                    .retain(|_, value| value.as_str() != Some(&account));
                index["opaque"]
                    .as_object_mut()
                    .ok_or_else(storage_error)?
                    .retain(|_, value| value["account"].as_str() != Some(&account));
                index["revoked_scopes"]
                    .as_object_mut()
                    .ok_or_else(storage_error)?
                    .remove(&account);
            } else {
                let entries: serde_json::Map<_, _> = entries
                    .iter()
                    .map(|(id, secret)| (id.clone(), Value::String(secret.to_string())))
                    .collect();
                let record = Zeroizing::new(
                    serde_json::json!({"owner":owner,"entries":entries}).to_string(),
                );
                vault
                    .storage
                    .store(SERVICE, &account, &record)
                    .map_err(|_| storage_error())?;
            }
        }
        if reference_id.is_none() {
            index["revoked"] = false.into();
            index["revoked_ids"] = serde_json::json!({});
            index["revoked_values"] = serde_json::json!({});
            index["client_record"] = vault.account.clone().into();
        }
        vault.save_index(&index)?;
        Ok(removed.len())
    }

    fn is_registered(&self) -> AppResult<bool> {
        Ok(Self::registered_owners(self.storage.as_ref())?.contains(&self.owner))
    }
    pub fn forget_client(storage: Arc<dyn KeychainStorage>, owner: &str) -> AppResult<()> {
        let vault = Self::new(storage, owner, "", false);
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let Some(raw) = vault
            .storage
            .get(SERVICE, &vault.index_key())
            .map_err(|_| storage_error())?
        else {
            return Ok(());
        };
        let mut index = parse_index(&raw)?;
        let empty = |name: &str| index[name].as_object().is_some_and(|map| map.is_empty());
        if index["revoked"] == true
            && ["scopes", "responses", "opaque"].into_iter().all(empty)
            && vault.is_registered()?
        {
            return Ok(());
        }
        let accounts: Vec<String> = index["scopes"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        index["revoked"] = Value::Bool(true);
        vault.save_index(&index)?;
        for account in accounts {
            vault
                .storage
                .delete(SERVICE, &account)
                .map_err(|_| storage_error())?;
        }
        // Retain the revocation tombstone: an already-running request cannot re-create this client's secrets.
        index["scopes"] = serde_json::json!({});
        index["responses"] = serde_json::json!({});
        index["opaque"] = serde_json::json!({});
        vault.save_index(&index)
    }
    fn check_epoch(&self, index: &Value) -> AppResult<()> {
        let current = index["epoch"].as_u64().unwrap_or_default();
        let mut epoch = self.epoch.lock().map_err(|_| storage_error())?;
        if epoch.is_some_and(|epoch| epoch != current) {
            return Err(error());
        }
        *epoch = Some(current);
        let mut generation = self.generation.lock().map_err(|_| storage_error())?;
        if generation.is_none() {
            *generation = Some(index["purge_generation"].as_u64().unwrap_or_default());
        }
        Ok(())
    }
    /// `index` as it is now, under the store lock.
    fn check_original(&self, index: &Value, secret: &str) -> AppResult<()> {
        let snapshot = self
            .generation
            .lock()
            .map_err(|_| storage_error())?
            .unwrap_or_default();
        if index["revoked_values"][key(&self.owner, secret)]
            .as_u64()
            .is_some_and(|g| g > snapshot)
        {
            return Err(AppError::InvalidParams(
                "A purged secret cannot be re-created by an older request".into(),
            ));
        }
        Ok(())
    }
    fn load(&self) -> AppResult<BTreeMap<String, Zeroizing<String>>> {
        self.load_with(&self.index()?)
    }
    fn load_with(&self, index: &Value) -> AppResult<Originals> {
        if index["revoked"] == true || index["revoked_scopes"][&self.account] == true {
            return Err(error());
        }
        self.check_epoch(index)?;
        let mut entries = self.load_record(&self.account)?;
        entries.retain(|id, _| index["revoked_ids"][id] != true);
        Ok(entries)
    }
    fn load_record(&self, account: &str) -> AppResult<BTreeMap<String, Zeroizing<String>>> {
        let Some(raw) = self
            .storage
            .get(SERVICE, account)
            .map_err(|_| storage_error())?
        else {
            return Ok(BTreeMap::new());
        };
        let decoded = (|| -> AppResult<BTreeMap<String, Zeroizing<String>>> {
            let raw = Zeroizing::new(raw);
            let data: Value = serde_json::from_str(&raw).map_err(|error| {
                AppError::Storage(format!("Invalid stored secret record JSON: {error}"))
            })?;
            if data["owner"].as_str() != Some(&self.owner) {
                return Err(AppError::Storage(
                    "Stored secret record belongs to a different authenticated client".into(),
                ));
            }
            let entries = data["entries"].as_object().ok_or_else(|| {
                AppError::Storage("Stored secret record has no entries object".into())
            })?;
            entries
                .iter()
                .map(|(id, value)| {
                    Ok((
                        id.clone(),
                        Zeroizing::new(
                            value
                                .as_str()
                                .ok_or_else(|| {
                                    AppError::Storage("Stored secret entry must be a string".into())
                                })?
                                .to_owned(),
                        ),
                    ))
                })
                .collect()
        })();
        match decoded {
            Ok(entries) => Ok(entries),
            Err(error)
                if self.storage.quarantine_unreadable_with_reason(
                    SERVICE,
                    account,
                    &error.to_string(),
                ) =>
            {
                Ok(Default::default())
            }
            Err(error) => Err(error),
        }
    }
    fn save(&self, entries: &BTreeMap<String, Zeroizing<String>>) -> AppResult<()> {
        let values: serde_json::Map<String, Value> = entries
            .iter()
            .map(|(id, s)| (id.clone(), Value::String(s.to_string())))
            .collect();
        let data = Zeroizing::new(
            serde_json::to_string(&serde_json::json!({"owner":self.owner,"entries":values}))
                .map_err(|_| storage_error())?,
        );
        let mut index = self.index()?;
        if index["revoked"] == true {
            return Err(error());
        }
        self.check_epoch(&index)?;
        index["scopes"][&self.account] = Value::from(now());
        // Index first: a failed value write remains discoverable for cleanup.
        self.save_index(&index)?;
        self.storage
            .store(SERVICE, &self.account, &data)
            .map_err(|_| storage_error())
    }
    pub fn forget(&self) -> AppResult<()> {
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        self.allowed.lock().map_err(|_| storage_error())?.clear();
        let mut index = self.index()?;
        index["revoked_scopes"][&self.account] = Value::Bool(true);
        if let Some(responses) = index["responses"].as_object_mut() {
            responses.retain(|_, v| v.as_str() != Some(&self.account));
        }
        if let Some(opaque) = index.get_mut("opaque").and_then(Value::as_object_mut) {
            opaque.retain(|_, value| value["account"].as_str() != Some(&self.account));
        }
        self.save_index(&index)?;
        self.storage
            .delete(SERVICE, &self.account)
            .map_err(|_| storage_error())?;
        if let Some(scopes) = index["scopes"].as_object_mut() {
            scopes.remove(&self.account);
        }
        if let Some(revoked) = index["revoked_scopes"].as_object_mut() {
            revoked.remove(&self.account);
        }
        self.save_index(&index)
    }
    fn transform(&self, text: &str, known: &mut Masking) -> AppResult<String> {
        let longest = known.known.as_ref().map_or(0, |known| known.longest());
        if longest == 0 && known.finder.0.is_none() {
            return Ok(text.into());
        }
        let (masked, limited) = crate::encoding::rewrite_mask(
            text,
            known
                .masking
                .values()
                .map(|s| s.len())
                .max()
                .unwrap_or(0)
                .max(longest),
            &mut |source| self.transform_plain(source, known),
        )?;
        if limited {
            self.protection_limited.store(true, Ordering::Release);
        }
        Ok(masked)
    }
    fn transform_plain(
        &self,
        text: &str,
        known: &mut Masking,
    ) -> AppResult<Vec<crate::encoding::Edit>> {
        // Those added since the finder was made consist of ones it knows.
        let mut spans: Vec<_> = known
            .finder
            .all(text)
            .into_iter()
            .map(|(start, end, _)| (start, end))
            .collect();
        if let Some(index) = &known.known {
            spans.extend(
                index
                    .find(text)
                    .into_iter()
                    .filter(|range| !self.exempt(&text[range.clone()]))
                    .map(|range| (range.start, range.end)),
            );
        }
        if spans.is_empty() {
            return Ok(Vec::new());
        }
        let entries = &mut known.masking;
        let preserved: Vec<_> = text
            .match_indices('<')
            .filter_map(|(start, _)| {
                candidate(text, start)
                    .filter(|(_, id)| entries.contains_key(id))
                    .map(|(end, _)| (start, end))
            })
            .collect();
        spans.retain(|(start, end)| !preserved.iter().any(|(a, b)| start < b && end > a));
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (a, b) in spans {
            if let Some(last) = merged.last_mut().filter(|last| a < last.1) {
                last.1 = last.1.max(b);
            } else {
                merged.push((a, b));
            }
        }
        let mut out = Vec::new();
        for (a, b) in merged {
            let original = &text[a..b];
            let id = match entries.iter().find(|(_, s)| s.as_str() == original) {
                Some((id, _)) => id.clone(),
                None => {
                    match self.check_original(&self.index()?, original) {
                        Ok(()) => Self::insert(entries, original)?,
                        // Purged while this request was on its way: no new
                        // reference, but a known secret still has to go.
                        Err(_) if known.known.is_some() => {
                            out.push(crate::encoding::Edit {
                                start: a,
                                end: b,
                                value: crate::redaction::REDACTION_MESSAGE.into(),
                            });
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
            };
            self.allowed
                .lock()
                .map_err(|_| storage_error())?
                .insert(id.clone());
            out.push(crate::encoding::Edit {
                start: a,
                end: b,
                value: marker(&id),
            });
        }
        Ok(out)
    }
    fn insert(
        entries: &mut BTreeMap<String, Zeroizing<String>>,
        secret: &str,
    ) -> AppResult<String> {
        loop {
            let mut bytes = [0u8; 16];
            SystemRandom::new()
                .fill(&mut bytes)
                .map_err(|_| storage_error())?;
            let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            if !entries.contains_key(&id) {
                entries.insert(id.clone(), Zeroizing::new(secret.to_owned()));
                return Ok(id);
            }
        }
    }
}
impl Vault {
    /// Mask known originals in one request string, authorizing the existing
    /// references it carries and counting what was newly masked.
    fn mask_request_text(
        &self,
        text: &str,
        known: &mut Masking,
        redacted: &mut BTreeMap<String, usize>,
        redacted_excerpts: &mut BTreeMap<String, String>,
    ) -> AppResult<String> {
        // Existing references in the authenticated session history are capabilities
        // for this request, too. Never authorize references from another record.
        if crate::encoding::has_marker_name(text) {
            restore_text(text, false, |id| {
                if known.entries.contains_key(id) {
                    self.allowed
                        .lock()
                        .map_err(|_| storage_error())?
                        .insert(id.into());
                }
                Ok(None)
            })?;
        }
        let masked = self.transform(text, known)?;
        if masked != text {
            let before = reference_counts(text);
            let mut excerpts = reference_excerpts(&masked);
            for (id, count) in reference_counts(&masked) {
                let added = count.saturating_sub(before.get(&id).copied().unwrap_or_default());
                if added > 0 {
                    if let Some(excerpt) = excerpts.remove(&id) {
                        redacted_excerpts.entry(id.clone()).or_insert(excerpt);
                    }
                    *redacted.entry(id).or_default() += added;
                }
            }
        }
        Ok(masked)
    }
    /// Read what to mask, and authorize the references that provider state in
    /// the request stands for.
    fn masking(&self, opaque: Vec<&str>) -> AppResult<Masking> {
        let entries = {
            let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
            let index = self.index()?;
            let entries = self.load_with(&index)?;
            let mut allowed = self.allowed.lock().map_err(|_| storage_error())?;
            for opaque in opaque {
                let binding = &index["opaque"][key("opaque", opaque)];
                if binding["account"].as_str() != Some(&self.account) {
                    continue;
                }
                let ids = binding["ids"].as_array().into_iter().flatten();
                let ids = ids.filter_map(Value::as_str);
                allowed.extend(
                    ids.filter(|id| entries.contains_key(*id))
                        .map(str::to_owned),
                );
            }
            entries
        };
        let exempt = self.exemption_ids(&entries);
        // Their references are needed, but they are not looked for.
        let restore_only = self.restore_only.load(Ordering::Acquire);
        let masking: Originals = entries
            .iter()
            .filter(|(id, _)| !exempt.contains(*id))
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        let finder = if restore_only {
            Finder(None)
        } else {
            Finder::new(masking.values().map(|value| value.as_str()))?
        };
        Ok(Masking {
            entries,
            masking,
            finder,
            known: self.known(),
        })
    }
    /// Save the originals that were added while masking.
    fn save_added(&self, known: Masking) -> AppResult<()> {
        let mut added = known.masking;
        added.retain(|id, _| !known.entries.contains_key(id));
        if added.is_empty() {
            return Ok(());
        }
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        // Others may have changed them meanwhile.
        let index = self.index()?;
        let mut entries = self.load_with(&index)?;
        for (id, original) in added {
            self.check_original(&index, &original)?;
            entries.insert(id, original);
        }
        self.save(&entries)
    }
    fn protect_inner(&self, value: &mut Value) -> AppResult<()> {
        if self.masks_nothing() {
            return Ok(());
        }
        let detector = self.detector.lock().map_err(|_| storage_error())?.clone();
        let detector = detector.filter(|_| !self.restore_only.load(Ordering::Acquire));
        if let Some(detector) = detector {
            let secrets = detector(value)?;
            self.register_all(&secrets.iter().map(|s| s.as_str()).collect::<Vec<_>>())?;
        }
        let mut known = self.masking(opaque_values(value))?;
        let mut redacted = BTreeMap::new();
        let mut redacted_excerpts = BTreeMap::new();
        if signed_secret(value, &known.finder) {
            self.signed_unmasked.store(true, Ordering::Release);
        }
        if identity_contains_original(value, &known.finder, true) {
            self.identity_unmasked.store(true, Ordering::Release);
        }
        visit_with_mode(
            value,
            &mut |text, _| {
                self.mask_request_text(text, &mut known, &mut redacted, &mut redacted_excerpts)
            },
            false,
            true,
        )?;
        self.save_added(known)?;
        if self.active() {
            self.record_activity()?;
        }
        self.notify_operations_with("redact", "Outbound request", redacted, redacted_excerpts);
        Ok(())
    }
}
/// Where one unit of a streamed request body sits in its document.
///
/// A streamed request is masked one unit at a time: each member of the
/// top-level request object, except that the `messages`/`input` arrays are
/// split into their elements. The top-level object is a protocol request (a
/// string `model` next to `messages`, `input` or `prompt`), which is what
/// makes the walk of each unit equal to the walk of the whole document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamUnitScope {
    /// The value of the top-level member with this key.
    RootMember(String),
    /// One element of a top-level `messages`/`input` array.
    Element,
}

/// Running state of a streamed [`Vault`] protection, kept across the units of
/// one request and closed with [`Vault::finish_stream_protect`].
#[derive(Default)]
pub struct StreamProtect {
    redacted: BTreeMap<String, usize>,
    excerpts: BTreeMap<String, String>,
    signed: bool,
    identity: bool,
}

/// The context [`visit_member`] gets for a member of the request root.
const REQUEST_ROOT: MemberContext = MemberContext {
    response: false,
    opaque: true,
    protocol_object: true,
    request_input: true,
};

impl Vault {
    /// Mask known originals in consecutive units of a streamed request, as
    /// [`SecretContext::protect`] masks them in the whole document. The store
    /// is read once per call, so every original registered before the call
    /// is masked. Unlike the whole-document path, a failure is returned
    /// rather than forwarding the unit unchanged.
    pub fn protect_stream_units(
        &self,
        state: &mut StreamProtect,
        units: &mut [(StreamUnitScope, &mut Value)],
    ) -> AppResult<()> {
        if self.masks_nothing() || units.is_empty() {
            return Ok(());
        }
        let opaque = units.iter().flat_map(|(_, value)| opaque_values(value));
        let mut known = self.masking(opaque.collect())?;
        for (scope, value) in units.iter_mut() {
            match scope {
                StreamUnitScope::Element => {
                    state.signed |= signed_secret(value, &known.finder);
                    state.identity |= identity_contains_original(value, &known.finder, true);
                    visit_with_mode(
                        value,
                        &mut |text, _| {
                            self.mask_request_text(
                                text,
                                &mut known,
                                &mut state.redacted,
                                &mut state.excerpts,
                            )
                        },
                        false,
                        true,
                    )?;
                }
                StreamUnitScope::RootMember(name) => {
                    // The root's own members, as `signed_secret` and
                    // `identity_contains_original` judge them on the root.
                    let contains = |text: &str| known.finder.found_in(text);
                    state.signed |=
                        if matches!(name.as_str(), "encrypted_content" | "encrypted_output") {
                            signed_secret(
                                &Value::Object(serde_json::Map::from_iter([(
                                    name.clone(),
                                    (*value).clone(),
                                )])),
                                &known.finder,
                            )
                        } else {
                            signed_secret(value, &known.finder)
                        };
                    state.identity |= contains(name)
                        || (is_protocol_identity(name) && value.as_str().is_some_and(contains))
                        || identity_contains_original(
                            value,
                            &known.finder,
                            !matches!(name.as_str(), "arguments" | "partial_json"),
                        );
                    visit_member(
                        name.clone(),
                        value,
                        &mut |text, _| {
                            self.mask_request_text(
                                text,
                                &mut known,
                                &mut state.redacted,
                                &mut state.excerpts,
                            )
                        },
                        REQUEST_ROOT,
                    )?;
                }
            }
        }
        self.save_added(known)
    }

    /// Close a streamed protection: report what was masked and the same
    /// diagnostics [`SecretContext::protect`] reports.
    pub fn finish_stream_protect(&self, state: StreamProtect) {
        if self.active() && !self.masks_nothing() {
            // As the whole-document path does for a request that used
            // references: record the scope as active.
            if self.record_activity().is_err() {
                self.protection_diagnostic(
                    "Secret references could not be refreshed; they may expire early",
                );
            }
        }
        self.notify_operations_with("redact", "Outbound request", state.redacted, state.excerpts);
        if self.protection_limited.swap(false, Ordering::AcqRel) {
            self.protection_diagnostic("Secret masking reached its processing limit; coverage is incomplete and remaining content was forwarded");
        }
        if state.signed {
            self.protection_diagnostic("A known original occurs in signed or opaque provider content; that content was forwarded unchanged");
        }
        self.report_persistence_events();
        self.report_known_problem();
        if state.identity {
            self.protection_diagnostic("A known original overlaps provider protocol identities; those fields were forwarded unchanged to preserve the request");
        }
    }
}
impl Vault {
    /// Add what is not stored yet and save once. An error stands for the
    /// values that could not be added; the others are saved.
    fn register_inner(&self, secrets: &[&str]) -> AppResult<()> {
        if secrets.iter().all(|secret| secret.is_empty()) {
            return Ok(());
        }
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let index = self.index()?;
        let mut entries = self.load_with(&index)?;
        let known = entries.len();
        let mut outcome = Ok(());
        for secret in secrets {
            if secret.is_empty() || entries.values().any(|s| s.as_str() == *secret) {
                continue;
            }
            match self.check_original(&index, secret) {
                Ok(()) => {
                    Self::insert(&mut entries, secret)?;
                }
                Err(error) => outcome = Err(error),
            }
        }
        if entries.len() > known {
            self.save(&entries)?;
        }
        outcome
    }
    fn references_inner(&self, secrets: &[&str]) -> AppResult<Vec<String>> {
        let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
        let index = self.index()?;
        let mut entries = self.load_with(&index)?;
        let known = entries.len();
        let mut ids = Vec::with_capacity(secrets.len());
        for secret in secrets {
            if secret.is_empty() {
                return Err(error());
            }
            let stored = entries.iter().find(|(_, s)| s.as_str() == *secret);
            ids.push(match stored {
                Some((id, _)) => id.clone(),
                None => {
                    self.check_original(&index, secret)?;
                    Self::insert(&mut entries, secret)?
                }
            });
        }
        if entries.len() > known {
            self.save(&entries)?;
        }
        self.allowed
            .lock()
            .map_err(|_| storage_error())?
            .extend(ids.iter().cloned());
        Ok(ids)
    }
    /// Allow the references in `value`, which the client itself sent, to be
    /// restored.
    pub fn authorize(&self, value: &Value) -> AppResult<()> {
        fn references(value: &Value, found: &mut HashSet<String>) -> AppResult<()> {
            match value {
                Value::String(text) if crate::encoding::has_marker_name(text) => {
                    restore_text(text, false, |id| {
                        found.insert(id.to_owned());
                        Ok(None)
                    })?;
                }
                Value::Array(items) => {
                    for item in items {
                        references(item, found)?;
                    }
                }
                Value::Object(map) => {
                    for (key, item) in map {
                        if crate::encoding::has_marker_name(key) {
                            restore_text(key, false, |id| {
                                found.insert(id.to_owned());
                                Ok(None)
                            })?;
                        }
                        references(item, found)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        let mut found = HashSet::new();
        references(value, &mut found)?;
        if found.is_empty() {
            return Ok(());
        }
        let entries = {
            let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
            self.load()?
        };
        found.retain(|id| entries.contains_key(id));
        let used = !found.is_empty();
        self.allowed
            .lock()
            .map_err(|_| storage_error())?
            .extend(found);
        if used {
            self.record_activity()?;
        }
        Ok(())
    }
}
impl Drop for Vault {
    fn drop(&mut self) {
        if self.retention_pin {
            unpin(&self.account);
        }
        if self.ephemeral {
            if self.forget().is_err() {
                tracing::warn!("Could not clean up request-local secret credential record");
            }
        }
    }
}
impl SecretContext for Vault {
    fn monitor_context(&self) -> Option<Arc<dyn SecretContext>> {
        let mut context = Self::new(self.storage.clone(), &self.owner, "", false);
        unpin(&context.account);
        context.account = self.account.clone();
        context.retention_pin = false;
        *context
            .mask_exemptions
            .lock()
            .expect("diagnostic mask exemptions") = self
            .mask_exemptions
            .lock()
            .expect("secret mask exemptions")
            .clone();
        let epoch = *self.epoch.lock().expect("secret owner epoch");
        *context.epoch.lock().expect("diagnostic owner epoch") = epoch;
        if self.restore_only.load(Ordering::Acquire) {
            context.set_restore_only();
        }
        if let Some(known) = self.known() {
            context.set_known(known);
        }
        Some(Arc::new(context))
    }
    fn redact_monitor(&self, value: &mut Value) -> AppResult<()> {
        if self.masks_nothing() {
            return Ok(());
        }
        let known = self.known();
        let mut entries = {
            let _lock = STORE_LOCK.lock().map_err(|_| storage_error())?;
            self.load()?
        };
        let ids: HashSet<_> = entries.keys().cloned().collect();
        if self.restore_only.load(Ordering::Acquire) {
            entries.retain(|_, secret| known.as_ref().is_some_and(|known| known.found_in(secret)));
        }
        let exempt = self.exemption_ids(&entries);
        let mut replacements = Vec::new();
        for (id, secret) in &entries {
            if exempt.contains(id) {
                continue;
            }
            let tag = marker(id);
            let encoded = serde_json::to_string(secret.as_str()).map_err(|_| storage_error())?;
            let escaped = &encoded[1..encoded.len() - 1];
            if escaped != secret.as_str() {
                let encoded_tag = serde_json::to_string(&tag).map_err(|_| storage_error())?;
                replacements.push((
                    escaped.to_owned(),
                    encoded_tag[1..encoded_tag.len() - 1].to_owned(),
                ));
            }
            replacements.push((secret.to_string(), tag));
        }
        replacements.sort_by_key(|(secret, _)| std::cmp::Reverse(secret.len()));
        let finder = Finder::new(replacements.iter().map(|(original, _)| original.as_str()))?;
        fn mask(
            text: &str,
            finder: &Finder,
            replacements: &[(String, String)],
            ids: &HashSet<String>,
        ) -> String {
            if !finder.found_in(text) {
                return text.to_owned();
            }
            let preserved: Vec<_> = text
                .match_indices('<')
                .filter_map(|(start, _)| {
                    reference(text, start)
                        .filter(|(_, id, _)| ids.contains(id))
                        .map(|(end, _, _)| (start, end))
                })
                .collect();
            let mut found = finder.all(text);
            found.retain(|(start, end, _)| !preserved.iter().any(|(a, b)| start < b && end > a));
            // The first one counts, and the longest of those that start there.
            found.sort_unstable_by_key(|(start, end, at)| (*start, std::cmp::Reverse(*end), *at));
            let mut masked = String::new();
            let mut offset = 0;
            for (start, end, at) in found {
                if start < offset {
                    continue;
                }
                masked.push_str(&text[offset..start]);
                masked.push_str(&replacements[at].1);
                offset = end;
            }
            masked.push_str(&text[offset..]);
            masked
        }
        fn walk(
            value: &mut Value,
            finder: &Finder,
            replacements: &[(String, String)],
            ids: &HashSet<String>,
            root: bool,
        ) {
            match value {
                Value::String(text) => *text = mask(text, finder, replacements, ids),
                Value::Array(items) => items
                    .iter_mut()
                    .for_each(|v| walk(v, finder, replacements, ids, false)),
                Value::Object(map) => {
                    let entries = std::mem::take(map);
                    for (key, mut value) in entries {
                        walk(&mut value, finder, replacements, ids, false);
                        map.insert(
                            if root {
                                key
                            } else {
                                mask(&key, finder, replacements, ids)
                            },
                            value,
                        );
                    }
                }
                _ => {}
            }
        }
        walk(value, &finder, &replacements, &ids, true);
        // Those this client has no reference for.
        if self.known().is_some() {
            mask_strings(value, &|text| self.remove_known(text), true)?;
        }
        Ok(())
    }
    fn register(&self, secret: &str) -> AppResult<()> {
        self.register_all(&[secret])
    }
    fn register_all(&self, secrets: &[&str]) -> AppResult<()> {
        if self.register_inner(secrets).is_err() {
            self.protection_diagnostic("A detected original could not be mapped; content will proceed without that replacement");
        }
        self.report_persistence_events();
        Ok(())
    }
    fn references(&self, secrets: &[&str]) -> AppResult<Vec<String>> {
        let result = self.references_inner(secrets);
        self.report_persistence_events();
        let ids = result?;
        self.record_activity()?;
        let mut counts = BTreeMap::new();
        for id in &ids {
            *counts.entry(id.clone()).or_default() += 1;
        }
        self.notify_operations("redact", "Password manager", counts);
        Ok(ids.iter().map(|id| marker(id)).collect())
    }
    fn detect<'a>(
        &'a self,
        value: &'a mut Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<()>> + Send + 'a>> {
        Box::pin(async move {
            let detector = self
                .async_detector
                .lock()
                .map_err(|_| storage_error())?
                .clone();
            if let Some(detector) = detector {
                match detector(value.clone()).await {
                    Ok(candidate) => *value = candidate,
                    Err(AppError::SecretScanDenied) => return Err(AppError::SecretScanDenied),
                    Err(_) => self.protection_diagnostic(
                        "Follow-up Secret Scan unavailable; content forwarded",
                    ),
                }
            }
            Ok(())
        })
    }
    fn protect(&self, value: &mut Value) -> AppResult<()> {
        let mut candidate = value.clone();
        match self.protect_inner(&mut candidate) {
            Ok(()) => *value = candidate,
            Err(_) => {
                self.protection_diagnostic(
                    "Secret masking could not safely complete; original content forwarded",
                );
                // Known secrets go all the same, without a reference.
                let mut candidate = value.clone();
                let mut remove =
                    |text: &str, _| Ok(self.remove_known(text)?.unwrap_or_else(|| text.into()));
                if visit_with_mode(&mut candidate, &mut remove, false, true).is_ok() {
                    *value = candidate;
                }
            }
        }
        if self.protection_limited.swap(false, Ordering::AcqRel) {
            self.protection_diagnostic("Secret masking reached its processing limit; coverage is incomplete and remaining content was forwarded");
        }
        if self.signed_unmasked.swap(false, Ordering::AcqRel) {
            self.protection_diagnostic("A known original occurs in signed or opaque provider content; that content was forwarded unchanged");
        }
        self.report_persistence_events();
        self.report_known_problem();
        if self.identity_unmasked.swap(false, Ordering::AcqRel) {
            self.protection_diagnostic("A known original overlaps provider protocol identities; those fields were forwarded unchanged to preserve the request");
        }
        Ok(())
    }
    fn restore_text(&self, text: &str, strict: bool) -> AppResult<String> {
        self.restore_text_impl(text, strict, "Response text", true)
    }
    fn restore_text_at(&self, text: &str, strict: bool, location: &str) -> AppResult<String> {
        self.restore_text_impl(text, strict, location, true)
    }
    fn restore_for_tool<'a>(
        &'a self,
        value: &'a mut Value,
        tool: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<()>> + Send + 'a>> {
        Box::pin(async move {
            loop {
                let mut candidate = value.clone();
                self.restore(&mut candidate, true)?;
                let shown = self
                    .asks()
                    .then(|| serde_json::to_string_pretty(&*value).unwrap_or_default());
                if !self.decide(tool, shown.as_deref()).await {
                    *value = candidate;
                    return Ok(());
                }
            }
        })
    }
    fn restore(&self, value: &mut Value, strict: bool) -> AppResult<()> {
        let mut restored = value.clone();
        let mut operations = Vec::new();
        let mut unresolved = false;
        let mut undecided = false;
        let result = visit(
            &mut restored,
            &mut |text, executable| {
                let location = if strict || executable {
                    "Tool arguments"
                } else {
                    "Response text"
                };
                match self.resolve_text(text, strict || executable) {
                    Ok(outcome) => {
                        unresolved |= outcome.unresolved;
                        undecided |= outcome.undecided;
                        if outcome.changed {
                            operations.push((location, outcome.counts, outcome.excerpts));
                        }
                        Ok(outcome.value)
                    }
                    Err(_) => {
                        unresolved = true;
                        Ok(text.into())
                    }
                }
            },
            !strict,
        );
        if result.is_err() {
            self.diagnostic(
                "Restoration would alter the response structure; original content preserved",
            );
            return Ok(());
        }
        *value = restored;
        if undecided {
            return Ok(());
        }
        if !operations.is_empty() {
            self.restored.store(true, Ordering::Release);
        }
        for (location, counts, excerpts) in operations {
            self.notify_operations_with("restore", location, counts, excerpts);
        }
        if unresolved {
            self.diagnostic(
                "Possible secret reference was not restored; content passed through unchanged",
            );
        }
        Ok(())
    }
    fn diagnostic(&self, message: &str) {
        Vault::diagnostic(self, message);
    }
    fn protection_diagnostic(&self, message: &str) {
        self.notify_operations(
            "protect_warning",
            message,
            BTreeMap::from([(String::new(), 1)]),
        );
    }
    fn validates_arguments(&self) -> bool {
        !self.restore_only.load(Ordering::Acquire)
    }
    fn validate_tool(&self, name: Option<&str>, arguments: &Value) -> AppResult<()> {
        if self.restored.load(Ordering::Acquire) {
            let result = self
                .contract
                .lock()
                .map_err(|_| error())
                .and_then(|contract| contract.tool(name, arguments));
            if result.is_err() {
                self.diagnostic(
                    "Restored tool schema could not be validated locally; response preserved",
                );
            }
        }
        Ok(())
    }
    fn validate_output(&self, text: &str) -> AppResult<()> {
        if self.restored.load(Ordering::Acquire) {
            let result = self
                .contract
                .lock()
                .map_err(|_| error())
                .and_then(|contract| contract.output(text));
            if result.is_err() {
                self.diagnostic(
                    "Restored output schema could not be validated locally; response preserved",
                );
            }
        }
        Ok(())
    }
    fn validate_response(&self, value: &Value) -> AppResult<()> {
        if self.restored.load(Ordering::Acquire) {
            let result = self
                .contract
                .lock()
                .map_err(|_| error())
                .and_then(|contract| contract.response(value));
            if result.is_err() {
                self.diagnostic(
                    "Restored response schema could not be validated locally; response preserved",
                );
            }
        }
        Ok(())
    }
    fn structured_output(&self) -> bool {
        self.contract.lock().is_ok_and(|c| c.structured())
    }
    fn scanned(&self) -> bool {
        self.scanned.load(Ordering::Acquire)
    }
    fn mark_scanned(&self) {
        self.scanned.store(true, Ordering::Release);
    }
    fn active(&self) -> bool {
        self.allowed.lock().is_ok_and(|s| !s.is_empty())
    }
}

/// Replace strings and, except at the root, keys for which `mask` has an
/// answer.
pub(crate) fn mask_strings(
    value: &mut Value,
    mask: &dyn Fn(&str) -> AppResult<Option<String>>,
    root: bool,
) -> AppResult<()> {
    match value {
        Value::String(text) => {
            if let Some(masked) = mask(text)? {
                *text = masked;
            }
        }
        Value::Array(items) => {
            for item in items {
                mask_strings(item, mask, false)?;
            }
        }
        Value::Object(map) => {
            for (key, mut value) in std::mem::take(map) {
                mask_strings(&mut value, mask, false)?;
                let masked = if root { None } else { mask(&key)? };
                map.insert(masked.unwrap_or(key), value);
            }
        }
        _ => {}
    }
    Ok(())
}
fn signed_secret(value: &Value, finder: &Finder) -> bool {
    fn contains(value: &Value, finder: &Finder) -> bool {
        match value {
            Value::String(text) => finder.found_in(text),
            Value::Object(map) => map.values().any(|v| contains(v, finder)),
            Value::Array(values) => values.iter().any(|v| contains(v, finder)),
            _ => false,
        }
    }
    match value {
        Value::Object(map) => {
            if ["signature", "thought_signature"].iter().any(|key| {
                map.get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            }) {
                contains(value, finder)
            } else {
                ["encrypted_content", "encrypted_output"]
                    .iter()
                    .any(|key| map.get(*key).is_some_and(|v| contains(v, finder)))
                    || map.values().any(|v| signed_secret(v, finder))
            }
        }
        Value::Array(values) => values.iter().any(|v| signed_secret(v, finder)),
        _ => false,
    }
}
fn identity_contains_original(value: &Value, finder: &Finder, opaque: bool) -> bool {
    if !opaque {
        return false;
    }
    match value {
        Value::Object(map) => {
            let request_input = map.get("model").and_then(Value::as_str).is_some()
                || map.get("type").and_then(Value::as_str) == Some("response.create");
            (is_protocol_object(map)
                && map.iter().any(|(key, value)| {
                    finder.found_in(key)
                        || (is_protocol_identity(key)
                            && value.as_str().is_some_and(|value| finder.found_in(value)))
                }))
                || map.iter().any(|(key, value)| {
                    identity_contains_original(
                        value,
                        finder,
                        !matches!(key.as_str(), "arguments" | "partial_json")
                            && (key != "input" || request_input),
                    )
                })
        }
        Value::Array(values) => values
            .iter()
            .any(|value| identity_contains_original(value, finder, true)),
        _ => false,
    }
}

fn is_protocol_object(map: &serde_json::Map<String, Value>) -> bool {
    (map.get("model").and_then(Value::as_str).is_some()
        && (map.contains_key("messages")
            || map.contains_key("input")
            || map.contains_key("prompt")
            || map.get("commands").is_some_and(Value::is_object)))
        || (map.get("encrypted_output").is_some_and(Value::is_string)
            && map.get("output").is_some_and(Value::is_string))
        || (map.get("encrypted_content").is_some_and(Value::is_string)
            && map.get("type").is_some_and(Value::is_string))
        || (map.get("name").and_then(Value::as_str).is_some()
            && (map.contains_key("parameters") || map.contains_key("input_schema")))
        || map.get("choices").is_some_and(Value::is_array)
        || map.get("role").is_some_and(Value::is_string)
        || map.get("object").is_some_and(Value::is_string)
        || map.get("type").and_then(Value::as_str).is_some_and(|kind| {
            matches!(
                kind,
                "message"
                    | "function_call"
                    | "custom_tool_call"
                    | "function"
                    | "text"
                    | "output_text"
                    | "thinking"
                    | "reasoning"
                    | "compaction"
                    | "compaction_summary"
            ) || kind.starts_with("response.")
                || kind.starts_with("content_block")
        })
        || (map.get("name").and_then(Value::as_str).is_some() && map.contains_key("arguments"))
}
fn is_protocol_identity(key: &str) -> bool {
    matches!(
        key,
        "id" | "call_id"
            | "item_id"
            | "model"
            | "type"
            | "object"
            | "role"
            | "name"
            | "status"
            | "finish_reason"
            | "stop_reason"
    )
}
/// Walk content values without touching protocol identities or signed state.
/// Arguments are JSON *inside* a JSON string and need their own parse/serialize.
pub fn visit(
    value: &mut Value,
    f: &mut dyn FnMut(&str, bool) -> AppResult<String>,
    response: bool,
) -> AppResult<()> {
    visit_with_mode(value, f, response, response)
}
fn visit_with_mode(
    value: &mut Value,
    f: &mut dyn FnMut(&str, bool) -> AppResult<String>,
    response: bool,
    opaque: bool,
) -> AppResult<()> {
    match value {
        Value::String(s) => *s = f(s, false)?,
        Value::Array(items) => {
            for item in items {
                visit_with_mode(item, f, response, opaque)?;
            }
        }
        Value::Object(map) => {
            if (response || opaque)
                && ["signature", "thought_signature"].iter().any(|key| {
                    map.get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                })
            {
                return Ok(());
            }
            let protocol_object = is_protocol_object(map);
            let request_input = map.get("model").and_then(Value::as_str).is_some()
                || map.get("type").and_then(Value::as_str) == Some("response.create");
            let mut replaced = serde_json::Map::new();
            for (key, mut item) in std::mem::take(map) {
                let (new_key, visited) = visit_member(
                    key,
                    &mut item,
                    f,
                    MemberContext {
                        response,
                        opaque,
                        protocol_object,
                        request_input,
                    },
                )?;
                // Members kept verbatim are inserted as they were; only a
                // visited member can collide with a rewritten key.
                if replaced.insert(new_key, item).is_some() && visited {
                    return Err(AppError::InvalidParams(
                        "Secret restoration produced a duplicate JSON key".into(),
                    ));
                }
            }
            *map = replaced;
        }
        _ => {}
    }
    Ok(())
}

/// What [`visit_member`] needs to know about the object a member belongs to.
#[derive(Clone, Copy)]
struct MemberContext {
    response: bool,
    opaque: bool,
    /// The enclosing object is a provider protocol object.
    protocol_object: bool,
    /// The enclosing object is a request (string `model`, or a websocket
    /// `response.create`), so its `input` is conversation, not tool input.
    request_input: bool,
}

/// Visit one `key: item` member of an object; returns the (possibly
/// rewritten) key, and whether the member was visited rather than kept
/// verbatim. Shared by the whole-document walk and the streamed
/// request path, which visits the top-level members one at a time.
fn visit_member(
    key: String,
    item: &mut Value,
    f: &mut dyn FnMut(&str, bool) -> AppResult<String>,
    cx: MemberContext,
) -> AppResult<(String, bool)> {
    let MemberContext {
        response,
        opaque,
        protocol_object,
        request_input,
    } = cx;
    if opaque
        && protocol_object
        && matches!(
            key.as_str(),
            "encrypted_content" | "encrypted_output" | "signature" | "thought_signature"
        )
    {
        return Ok((key, false));
    }
    if opaque && !response && protocol_object && is_protocol_identity(&key) && item.is_string() {
        return Ok((key, false));
    }
    if response
        && protocol_object
        && matches!(
            key.as_str(),
            "id" | "call_id"
                | "item_id"
                | "model"
                | "type"
                | "object"
                | "role"
                | "signature"
                | "encrypted_content"
                | "encrypted_output"
                | "finish_reason"
                | "stop_reason"
                | "status"
                | "name"
        )
    {
        return Ok((key, false));
    }
    let executable =
        matches!(key.as_str(), "arguments" | "partial_json") || (key == "input" && !request_input);
    let nested = executable || matches!(key.as_str(), "content" | "text" | "output" | "input");
    let mut decoded = false;
    if nested {
        if let Some(text) = item.as_str() {
            if let Ok(mut inner) = serde_json::from_str::<Value>(text) {
                if inner.is_object() || inner.is_array() {
                    let before = inner.clone();
                    visit(&mut inner, &mut |s, _| f(s, executable), false)?;
                    if inner != before {
                        *item = Value::String(serde_json::to_string(&inner).map_err(|_| error())?);
                    }
                    decoded = true;
                }
            }
        }
    }
    if !decoded {
        visit_with_mode(
            item,
            &mut |s, exec| f(s, executable || exec),
            response && !executable,
            opaque && !executable,
        )?;
    }
    if response || (opaque && protocol_object) {
        Ok((key, true))
    } else {
        Ok((f(&key, false)?, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_api_keys::MockKeychain;
    fn fixture() -> Vault {
        Vault::new(Arc::new(MockKeychain::new()), "client", "session", false)
    }
    fn resolve(id: &str) -> AppResult<Option<String>> {
        Ok((id == "abc123").then(|| "the original 🔐\n\"\\".into()))
    }
    #[test]
    fn accepted_variants() {
        for tag in [
            marker("abc123"),
            "<LOCALROUTER-REDACTED ID=ABC123>".into(),
            "<LocalRouter-Redacted usage='anything > works'\n ID = 'AbC123' extra=ignored />"
                .into(),
            "<localrouter-redacted id=abc123>".into(),
        ] {
            assert_eq!(
                restore_text(&tag, true, resolve).unwrap(),
                resolve("abc123").unwrap().unwrap()
            );
        }
    }
    #[test]
    fn rejects_ambiguous_or_non_tags() {
        for tag in [
            "localrouter-redacted id=abc123",
            "< localrouter-redacted id=abc123>",
            "</localrouter-redacted id=abc123>",
            "<localrouter-redaceted id=abc123>",
            "<localrouter-redacted-more id=abc123>",
            "<localrouter-redacted id='abc123' ID=abc123>",
            "<localrouter-redacted id='abc123 >",
            "<localrouter-redacted id=' abc123'>",
            "<localrouter-redacted id='abc123x'>",
            "<localrouter-redacted usage='id=abc123'>",
            "<localrouter-redacted id=''>",
            "<localrouter-redacted id=abc123/",
            "<unrelated id=abc123>localrouter-redacted</unrelated>",
        ] {
            assert_eq!(restore_text(tag, false, resolve).unwrap(), tag, "{tag}");
        }
    }
    #[test]
    fn unicode_near_markers_does_not_panic() {
        for input in [
            "<éééééééééééééé>",
            "<localrouter-🔐redacted>",
            "💫 <LOCALROUTER-REDACTED ID=ABC123> 日本語",
        ] {
            let mut stream = TextStream::default();
            let a = stream
                .push(input, false, |s| restore_text(s, false, resolve))
                .unwrap();
            let b = stream
                .push("", true, |s| restore_text(s, false, resolve))
                .unwrap();
            assert_eq!(a + b.as_str(), restore_text(input, false, resolve).unwrap());
        }
    }
    #[test]
    fn every_split_and_character_fragmentation() {
        for tag in [
            marker("abc123"),
            "<LOCALROUTER-REDACTED extra='> not end' ID='ABC123'>".into(),
        ] {
            let input = format!("before {tag} middle {tag} after");
            for split in 0..=input.len() {
                let mut stream = TextStream::default();
                let mut output = stream
                    .push(&input[..split], false, |s| restore_text(s, false, resolve))
                    .unwrap();
                output += &stream
                    .push(&input[split..], true, |s| restore_text(s, false, resolve))
                    .unwrap();
                assert_eq!(
                    output,
                    restore_text(&input, false, resolve).unwrap(),
                    "split {split}"
                );
            }
            let mut stream = TextStream::default();
            let mut output = String::new();
            for ch in input.chars() {
                output += &stream
                    .push(&ch.to_string(), false, |s| restore_text(s, false, resolve))
                    .unwrap();
            }
            output += &stream
                .push("", true, |s| restore_text(s, false, resolve))
                .unwrap();
            assert_eq!(output, restore_text(&input, false, resolve).unwrap());
        }
    }
    #[test]
    fn durable_recovery_and_scope_authorization() {
        let store = Arc::new(MockKeychain::new());
        let a = Vault::new(store.clone(), "a", "same", false);
        a.register("synthetic-secret").unwrap();
        let mut protected = serde_json::json!({"content":"synthetic-secret"});
        a.protect(&mut protected).unwrap();
        let canonical = protected.clone();
        drop(a);
        let recovered = Vault::new(store.clone(), "a", "same", false);
        let mut unauthorized = protected.clone();
        recovered.restore(&mut unauthorized, true).unwrap();
        assert_eq!(
            unauthorized, protected,
            "must not resolve references before request authorization"
        );
        recovered.protect(&mut protected).unwrap();
        assert_eq!(protected, canonical);
        recovered.restore(&mut protected, true).unwrap();
        assert_eq!(protected["content"], "synthetic-secret");
        for (owner, session) in [("b", "same"), ("a", "different")] {
            let other = Vault::new(store.clone(), owner, session, false);
            other.protect(&mut canonical.clone()).unwrap();
            let mut unchanged = canonical.clone();
            other.restore(&mut unchanged, true).unwrap();
            assert_eq!(unchanged, canonical);
        }
        recovered.forget().unwrap();
        let mut unchanged = canonical.clone();
        recovered.restore(&mut unchanged, true).unwrap();
        assert_eq!(unchanged, canonical);
    }
    #[test]
    fn stable_masking_json_and_overlap() {
        let vault = fixture();
        for s in ["abc", "bcdef", "another secret"] {
            vault.register(s).unwrap();
        }
        let mut value = serde_json::json!({"content":"abcdef and another secret", "arguments":"{\"x\":\"another secret\"}"});
        let original = value.clone();
        vault.protect(&mut value).unwrap();
        assert!(!value.to_string().contains("another secret"));
        let mut again = original.clone();
        vault.protect(&mut again).unwrap();
        assert_eq!(value, again);
        vault.restore(&mut value, true).unwrap();
        assert_eq!(value, original);
    }
    #[test]
    fn originals_are_not_rescanned() {
        let secret = marker("abc123");
        let output = restore_text(&marker("abc123"), true, |_| Ok(Some(secret.clone()))).unwrap();
        assert_eq!(output, secret);
    }
    #[test]
    fn randomized_round_trip_corpus() {
        let vault = fixture();
        for i in 0..128 {
            let secret = format!("corpus-{i:04x}-é\n\r\"\\🦀");
            vault.register(&secret).unwrap();
            let original = serde_json::json!({"content":format!("before {secret} after"),"arguments":serde_json::json!({"key":secret}).to_string()});
            let mut value = original.clone();
            vault.protect(&mut value).unwrap();
            vault.restore(&mut value, true).unwrap();
            assert_eq!(value, original);
        }
    }
    #[test]
    fn literal_tag_mentions_in_executable_content_are_preserved() {
        for literal in [
            "'<localrouter-redacted' in actual",
            "\"<LOCALROUTER-REDACTED\" in actual",
            "<localrouter-redacted",
            "<localrouter-redactedness>",
        ] {
            for (text, expected) in [
                (
                    format!("{}; {literal}", marker("abc123")),
                    format!("original; {literal}"),
                ),
                (
                    format!("{literal}; {}", marker("abc123")),
                    format!("{literal}; original"),
                ),
            ] {
                let restored = restore_text(&text, true, |_| Ok(Some("original".into()))).unwrap();
                assert_eq!(restored, expected);
                let encoded = serde_json::json!({"code": text}).to_string();
                let restored =
                    restore_text(&encoded, true, |_| Ok(Some("original".into()))).unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&restored).unwrap()["code"],
                    expected
                );
            }
        }
        for malformed in [
            "<localrouter-redacted>",
            "<localrouter-redacted/>",
            "<localrouter-redacted id=",
            "<localrouter-redacted id='unknown'/>",
        ] {
            assert_eq!(
                restore_text(malformed, true, |_| Ok(None)).unwrap(),
                malformed
            );
            let mixed = format!("'<localrouter-redacted' in actual; {malformed}");
            assert_eq!(restore_text(&mixed, true, |_| Ok(None)).unwrap(), mixed);
        }
    }
    #[test]
    fn unknown_executable_tags_pass_through_without_revealing() {
        assert_eq!(
            restore_text("<LOCALROUTER-REDACTED id=unknown>", true, resolve).unwrap(),
            "<LOCALROUTER-REDACTED id=unknown>"
        );
        assert_eq!(
            restore_text("<localrouter-redacted id=abc123", true, resolve).unwrap(),
            "<localrouter-redacted id=abc123"
        );
    }
    #[test]
    fn native_store_failure_is_nonfatal() {
        struct Failed;
        impl KeychainStorage for Failed {
            fn store(&self, _: &str, _: &str, _: &str) -> AppResult<()> {
                Err(storage_error())
            }
            fn get(&self, _: &str, _: &str) -> AppResult<Option<String>> {
                Ok(None)
            }
            fn delete(&self, _: &str, _: &str) -> AppResult<()> {
                Ok(())
            }
        }
        let vault = Vault::new(Arc::new(Failed), "owner", "session", false);
        assert!(vault.register("must not dispatch").is_ok());
    }
    struct NativeProofStore(String);
    impl KeychainStorage for NativeProofStore {
        fn store(&self, service: &str, account: &str, secret: &str) -> AppResult<()> {
            lr_api_keys::keychain_trait::SystemKeychain.store(
                &format!("{service}-{}", self.0),
                account,
                secret,
            )
        }
        fn get(&self, service: &str, account: &str) -> AppResult<Option<String>> {
            lr_api_keys::keychain_trait::SystemKeychain
                .get(&format!("{service}-{}", self.0), account)
        }
        fn delete(&self, service: &str, account: &str) -> AppResult<()> {
            lr_api_keys::keychain_trait::SystemKeychain
                .delete(&format!("{service}-{}", self.0), account)
        }
    }
    #[test]
    #[ignore = "Explicit native keychain proof; creates and deletes only a synthetic isolated credential"]
    fn native_os_store_round_trip() {
        let session = format!("native-proof-{}-{}", std::process::id(), now());
        let owner = format!("synthetic-test-owner-{session}");
        let store = Arc::new(NativeProofStore(session.clone()));
        let vault = Arc::new(Vault::new(store.clone(), &owner, &session, false));
        vault.register("synthetic-native-secret-🔐").unwrap();
        let mut value = serde_json::json!({"content":"synthetic-native-secret-🔐"});
        vault.protect(&mut value).unwrap();
        let mut restorer = crate::wire::ResponseRestorer::new(vault.clone());
        restorer.json(serde_json::json!({"object":"response","id":"opaque-native-process-proof","output":[]}).to_string().as_bytes()).unwrap();
        drop(restorer);
        let proof = serde_json::json!({"owner":owner,"tag":value["content"],"namespace":session});
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "placeholders::tests::native_os_store_child_process",
                "--nocapture",
            ])
            .env("LOCALROUTER_SYNTHETIC_VAULT_PROOF", proof.to_string())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "Fresh process must recover the OS-backed response scope"
        );
        drop(vault);
        let recovered = Vault::new(store.clone(), &owner, &session, false);
        recovered.protect(&mut value).unwrap();
        recovered.restore(&mut value, true).unwrap();
        assert_eq!(value["content"], "synthetic-native-secret-🔐");
        recovered.forget().unwrap();
        recovered
            .storage
            .delete(SERVICE, &recovered.index_key())
            .unwrap();
        store.delete(SERVICE, OWNERS).unwrap();
    }
    #[test]
    #[ignore = "Invoked only by the isolated native OS store proof"]
    fn native_os_store_child_process() {
        let Ok(proof) = std::env::var("LOCALROUTER_SYNTHETIC_VAULT_PROOF") else {
            return;
        };
        let proof: Value = serde_json::from_str(&proof).unwrap();
        let vault = Vault::continue_response(
            Arc::new(NativeProofStore(
                proof["namespace"].as_str().unwrap().into(),
            )),
            proof["owner"].as_str().unwrap(),
            "opaque-native-process-proof",
        )
        .unwrap();
        assert_eq!(
            vault
                .restore_text(proof["tag"].as_str().unwrap(), true)
                .unwrap(),
            "synthetic-native-secret-🔐"
        );
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;
    #[test]
    fn adversarial_parser_and_stream_corpus() {
        let alphabet = [
            '<', '>', '/', '\'', '"', '`', '\\', ' ', '=', 'I', 'd', 'a', '1', 'é', '🦀', '\n',
        ];
        let mut state = 0x973ba229u64;
        for _ in 0..2000 {
            let mut input = String::new();
            for _ in 0..128 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                input.push(alphabet[(state >> 32) as usize % alphabet.len()]);
            }
            let expected = restore_text(&input, false, |_| Ok(None)).unwrap();
            let mut stream = TextStream::default();
            let mut actual = String::new();
            for ch in input.chars() {
                actual += &stream
                    .push(&ch.to_string(), false, |s| {
                        restore_text(s, false, |_| Ok(None))
                    })
                    .unwrap();
            }
            actual += &stream
                .push("", true, |s| restore_text(s, false, |_| Ok(None)))
                .unwrap();
            assert_eq!(actual, expected);
        }
    }
    #[test]
    fn quoted_text_with_ordinary_backslashes_is_released_at_its_closing_quote() {
        let restore =
            |text: &str| restore_text(text, false, |_| Ok(Some("the-original".to_string())));
        for text in [
            r#"re.compile("\d+\.\w") and more"#,
            r"use `\d+` here",
            r"split('\s') now",
            r#"open("C:\Users\me") then"#,
        ] {
            let mut stream = TextStream::default();
            let mut output = String::new();
            for ch in text.chars() {
                output += &stream.push(&ch.to_string(), false, restore).unwrap();
            }
            assert_eq!(output, text);
            assert_eq!(stream.buffered_bytes(), 0);
        }
        // A reference after or inside such a string is still restored.
        let tag = marker("00112233445566778899aabbccddeeff");
        for text in [
            format!(r#"("\d") {tag} end"#),
            format!(r#"("\d {tag}") end"#),
        ] {
            let mut stream = TextStream::default();
            let mut output = String::new();
            for ch in text.chars() {
                output += &stream.push(&ch.to_string(), false, restore).unwrap();
            }
            output += &stream.push("", true, restore).unwrap();
            assert_eq!(output, text.replace(&tag, "the-original"));
        }
    }
    #[test]
    fn authored_keys_and_id_values_restore() {
        let vault = Vault::new(
            Arc::new(lr_api_keys::MockKeychain::new()),
            "test",
            "keys",
            false,
        );
        vault.register("secret-key-value").unwrap();
        let mut protected = serde_json::json!({"content":"secret-key-value"});
        vault.protect(&mut protected).unwrap();
        let tag = protected["content"].as_str().unwrap();
        let mut args = serde_json::json!({"id":tag,tag:"value"});
        vault.restore(&mut args, true).unwrap();
        assert_eq!(args["id"], "secret-key-value");
        assert_eq!(args["secret-key-value"], "value");
    }
    #[test]
    fn durable_response_owner_binding() {
        let store = Arc::new(lr_api_keys::MockKeychain::new());
        let vault = Vault::new(store.clone(), "client", "scope", false);
        vault.register("the-secret").unwrap();
        let mut v = Value::String("the-secret".into());
        vault.protect(&mut v).unwrap();
        vault.bind_response("resp_test").unwrap();
        drop(vault);
        let recovered = Vault::continue_response(store.clone(), "client", "resp_test").unwrap();
        recovered.restore(&mut v, true).unwrap();
        assert_eq!(v, "the-secret");
        assert!(Vault::continue_response(store.clone(), "other", "resp_test").is_err());
        drop(recovered);
        Vault::forget_client(store.clone(), "client").unwrap();
        assert!(Vault::continue_response(store, "client", "resp_test").is_err());
    }
    #[test]
    fn cleanup_pins_active_scopes() {
        let store = Arc::new(lr_api_keys::MockKeychain::new());
        let vault = Vault::new(store.clone(), "cleanup-only-owner", "scope", false);
        vault.register("secret").unwrap();
        Vault::cleanup_client(store.clone(), "cleanup-only-owner", 0).unwrap();
        assert!(vault.knows("secret").unwrap());
        drop(vault);
        Vault::cleanup_client(store.clone(), "cleanup-only-owner", 0).unwrap();
        let recovered = Vault::new(store, "cleanup-only-owner", "scope", false);
        assert!(!recovered.knows("secret").unwrap());
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn owned_session_restores_after_scanning_is_disabled_without_masking_new_data() {
        let store = Arc::new(lr_api_keys::MockKeychain::new());
        let source = Vault::new(store.clone(), "restore-only-owner", "conversation", false);
        source.register("synthetic secret").unwrap();
        let mut marker = Value::String("synthetic secret".into());
        source.protect(&mut marker).unwrap();
        drop(source);
        assert!(
            Vault::find_session(store.clone(), "other-owner", "conversation")
                .unwrap()
                .is_none()
        );
        assert!(
            Vault::find_session(store.clone(), "restore-only-owner", "unrelated")
                .unwrap()
                .is_none()
        );
        let vault = Vault::find_scope(
            store,
            "restore-only-owner",
            Some("untracked-provider-id"),
            Some("conversation"),
        )
        .unwrap()
        .unwrap();
        vault.set_restore_only();
        let mut outgoing = serde_json::json!({"content":"synthetic secret"});
        vault.protect(&mut outgoing).unwrap();
        assert_eq!(outgoing["content"], "synthetic secret");
        vault.restore(&mut marker, true).unwrap();
        assert_eq!(marker, "synthetic secret");
        let unknown = "<localrouter-redacted id=example/>";
        assert_eq!(
            vault.restore_text(unknown, true).unwrap(),
            unknown,
            "Off permits literal examples while restoring matching owned IDs"
        );
        vault.set_request_contract(&serde_json::json!({"tools":[{"type":"function","name":"write","strict":true,"parameters":{"type":"object","properties":{"content":{"enum":["synthetic secret"]}}}}]})).unwrap();
        vault
            .validate_tool(
                Some("write"),
                &serde_json::json!({"content":"synthetic secret"}),
            )
            .unwrap();
        assert!(vault
            .validate_tool(Some("write"), &serde_json::json!({"content":"wrong"}))
            .is_ok());
    }
    #[test]
    fn unknown_expired_and_foreign_response_ids_grant_no_capability() {
        let store = Arc::new(lr_api_keys::MockKeychain::new());
        assert!(
            Vault::find_response(store.clone(), "owner", "before-redaction")
                .unwrap()
                .is_none()
        );
        let vault = Vault::new(store.clone(), "owner", "scope", false);
        vault.register("synthetic secret").unwrap();
        vault.bind_response("opaque/id:ABC").unwrap();
        assert!(
            Vault::find_response(store.clone(), "other-owner", "opaque/id:ABC")
                .unwrap()
                .is_none()
        );
        let account = vault.account.clone();
        drop(vault);
        store.delete(SERVICE, &account).unwrap();
        assert!(Vault::find_response(store, "owner", "opaque/id:ABC")
            .unwrap()
            .is_none());
    }
    #[test]
    fn response_lookup_does_not_hide_revocation_corruption_or_storage_failure() {
        let store = Arc::new(lr_api_keys::MockKeychain::new());
        let vault = Vault::new(store.clone(), "revoked-owner", "scope", false);
        vault.bind_response("opaque").unwrap();
        drop(vault);
        Vault::forget_client(store.clone(), "revoked-owner").unwrap();
        assert!(Vault::find_response(store.clone(), "revoked-owner", "unknown").is_err());
        store
            .store(
                SERVICE,
                &format!("index-{}", key("corrupt", "")),
                r#"{"responses":[]}"#,
            )
            .unwrap();
        assert!(Vault::find_response(store, "corrupt", "unknown").is_err());
        struct Unavailable;
        impl KeychainStorage for Unavailable {
            fn store(&self, _: &str, _: &str, _: &str) -> AppResult<()> {
                Err(storage_error())
            }
            fn get(&self, _: &str, _: &str) -> AppResult<Option<String>> {
                Err(storage_error())
            }
            fn delete(&self, _: &str, _: &str) -> AppResult<()> {
                Err(storage_error())
            }
        }
        assert!(Vault::find_response(Arc::new(Unavailable), "owner", "unknown").is_err());
    }
    #[test]
    fn empty_responses_scopes_can_continue_before_the_first_secret() {
        let store = Arc::new(lr_api_keys::MockKeychain::new());
        let vault = Vault::new(store.clone(), "owner", "scope", false);
        vault.bind_response("resp_empty").unwrap();
        drop(vault);
        let recovered = Vault::continue_response(store, "owner", "resp_empty").unwrap();
        recovered.register("first secret").unwrap();
        let mut content = Value::String("first secret".into());
        recovered.protect(&mut content).unwrap();
        recovered.restore(&mut content, true).unwrap();
        assert_eq!(content, "first secret");
    }
    #[test]
    fn failed_deletion_revokes_other_live_capabilities() {
        struct FailingDelete(lr_api_keys::MockKeychain);
        impl KeychainStorage for FailingDelete {
            fn get(&self, s: &str, k: &str) -> AppResult<Option<String>> {
                self.0.get(s, k)
            }
            fn store(&self, s: &str, k: &str, v: &str) -> AppResult<()> {
                self.0.store(s, k, v)
            }
            fn delete(&self, _: &str, _: &str) -> AppResult<()> {
                Err(storage_error())
            }
        }
        let store = Arc::new(FailingDelete(lr_api_keys::MockKeychain::new()));
        let first = Vault::new(store.clone(), "owner", "scope", false);
        first.register("original").unwrap();
        let mut value = Value::String("original".into());
        first.protect(&mut value).unwrap();
        let other = Vault::new(store, "owner", "scope", false);
        other.protect(&mut value).unwrap();
        assert!(first.forget().is_err());
        let masked = value.clone();
        other.restore(&mut value, true).unwrap();
        assert_eq!(value, masked);
    }
}

#[cfg(test)]
mod owner_cleanup_tests {
    use super::*;
    use lr_api_keys::MockKeychain;
    use std::sync::atomic::AtomicBool;
    struct FlakyDelete {
        inner: MockKeychain,
        fail: AtomicBool,
    }
    impl KeychainStorage for FlakyDelete {
        fn store(&self, s: &str, a: &str, v: &str) -> AppResult<()> {
            self.inner.store(s, a, v)
        }
        fn get(&self, s: &str, a: &str) -> AppResult<Option<String>> {
            self.inner.get(s, a)
        }
        fn delete(&self, s: &str, a: &str) -> AppResult<()> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(storage_error());
            }
            self.inner.delete(s, a)
        }
    }
    #[test]
    fn removed_owner_cleanup_retries_after_restart_and_revokes_active_capabilities() {
        let store = Arc::new(FlakyDelete {
            inner: MockKeychain::new(),
            fail: AtomicBool::new(false),
        });
        let vault = Vault::new(store.clone(), "removed-owner", "conversation", false);
        vault.register("synthetic cleanup original").unwrap();
        vault.bind_response("resp_removed").unwrap();
        let account = vault.account.clone();
        store.fail.store(true, Ordering::Relaxed);
        assert!(Vault::forget_client(store.clone(), "removed-owner").is_err());
        assert!(vault.knows("synthetic cleanup original").is_err());
        drop(vault);
        assert!(Vault::continue_response(store.clone(), "removed-owner", "resp_removed").is_err());
        store.fail.store(false, Ordering::Relaxed);
        // No owner remains in application settings. The OS metadata registry
        // still identifies the failed cleanup after all request objects dropped.
        Vault::cleanup_registered(store.clone(), &[], 3600).unwrap();
        assert!(store.get(SERVICE, &account).unwrap().is_none());
        assert!(Vault::continue_response(store, "removed-owner", "resp_removed").is_err());
    }
}

#[cfg(test)]
mod opaque_history_tests {
    use super::*;
    use lr_api_keys::MockKeychain;
    use serde_json::json;
    #[test]
    fn exact_compaction_or_reasoning_state_recovers_only_its_owned_scope_after_restart() {
        for kind in ["compaction", "compaction_summary", "reasoning"] {
            let storage = Arc::new(MockKeychain::new());
            let vault = Arc::new(Vault::new(
                storage.clone(),
                "opaque-owner",
                "explicit-conversation",
                false,
            ));
            vault.register("synthetic opaque original").unwrap();
            let mut input = json!({"input":"synthetic opaque original"});
            vault.protect(&mut input).unwrap();
            let tag = input["input"].as_str().unwrap().to_owned();
            let response =
                json!({"output":[{"type":kind,"encrypted_content":"provider-owned-opaque-bytes"}]});
            let mut codec = crate::wire::ResponseRestorer::new(vault);
            assert_eq!(
                serde_json::from_slice::<Value>(
                    &codec.json(response.to_string().as_bytes()).unwrap()
                )
                .unwrap(),
                response
            );
            drop(codec);
            let resumed = Vault::new(
                storage.clone(),
                "opaque-owner",
                "explicit-conversation",
                false,
            );
            let mut replay = json!({"input":response["output"]});
            resumed.protect(&mut replay).unwrap();
            assert_eq!(replay["input"], response["output"]);
            assert_eq!(
                resumed.restore_text(&tag, true).unwrap(),
                "synthetic opaque original"
            );
            for (owner, scope, opaque) in [
                (
                    "other-client",
                    "explicit-conversation",
                    "provider-owned-opaque-bytes",
                ),
                (
                    "opaque-owner",
                    "other-conversation",
                    "provider-owned-opaque-bytes",
                ),
                (
                    "opaque-owner",
                    "explicit-conversation",
                    "modified-opaque-bytes",
                ),
            ] {
                let other = Vault::new(storage.clone(), owner, scope, false);
                let mut input = json!({"input":[{"type":kind,"encrypted_content":opaque}]});
                other.protect(&mut input).unwrap();
                assert_eq!(other.restore_text(&tag, true).unwrap(), tag);
            }
            resumed.forget().unwrap();
            let mut replay = json!({"input":response["output"]});
            resumed.protect(&mut replay).unwrap();
            assert_eq!(resumed.restore_text(&tag, true).unwrap(), tag);
        }
    }
}

#[cfg(test)]
mod reasoning_summary_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn visible_reasoning_summary_round_trips_while_encrypted_state_stays_exact() {
        let vault = Arc::new(Vault::new(
            Arc::new(lr_api_keys::MockKeychain::new()),
            "summary",
            "conversation",
            false,
        ));
        vault.register("synthetic reasoning original").unwrap();
        let mut input = json!({"input":"synthetic reasoning original"});
        vault.protect(&mut input).unwrap();
        let tag = input["input"].as_str().unwrap();
        let response = json!({"output":[{"type":"reasoning","encrypted_content":"opaque-bytes","summary":[{"type":"summary_text","text":tag}]}]});
        let mut codec = crate::wire::ResponseRestorer::new(vault.clone());
        let response: Value =
            serde_json::from_slice(&codec.json(response.to_string().as_bytes()).unwrap()).unwrap();
        assert_eq!(response["output"][0]["encrypted_content"], "opaque-bytes");
        assert_eq!(
            response["output"][0]["summary"][0]["text"],
            "synthetic reasoning original"
        );
        let mut replay = json!({"input":response["output"]});
        vault.protect(&mut replay).unwrap();
        assert!(!replay.to_string().contains("synthetic reasoning original"));
        assert_eq!(replay["input"][0]["encrypted_content"], "opaque-bytes");
    }
}

#[cfg(test)]
mod monitor_mask_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn diagnostic_masking_never_rescans_inserted_placeholders() {
        let vault = Vault::for_client(
            Arc::new(lr_api_keys::MockKeychain::new()),
            "overlapping-monitor",
        );
        vault.register("verbatim").unwrap();
        vault.register("long synthetic credential").unwrap();
        let mut value = json!({"content":"long synthetic credential then verbatim"});
        vault.redact_monitor(&mut value).unwrap();
        let masked = value.clone();
        vault.redact_monitor(&mut value).unwrap();
        assert_eq!(value, masked);
        let text = value["content"].as_str().unwrap();
        assert_eq!(text.matches("<localrouter-redacted").count(), 2);
        assert_eq!(
            text.matches("usage='Unmasked when returned verbatim'/>")
                .count(),
            2
        );
    }

    #[test]
    fn diagnostic_masking_retains_payload_and_does_not_authorize_replay() {
        let vault = Vault::new(
            Arc::new(lr_api_keys::MockKeychain::new()),
            "monitor",
            "scope",
            false,
        );
        let secret = "synthetic \"quoted\"\ncredential";
        vault.register(secret).unwrap();
        let mut data = json!({"data":{"request_body":{"content":secret},"raw_request":json!({"content":secret}).to_string(),"error":format!("upstream failed: {secret}")},"client_name":"Codex","session_id":"request","conversation":{"id":"conversation","title":secret}});
        vault.redact_monitor(&mut data).unwrap();
        let serialized = data.to_string();
        assert!(!serialized.contains(
            &serde_json::to_string(secret).unwrap()
                [1..serde_json::to_string(secret).unwrap().len() - 1]
        ));
        assert_eq!(data["client_name"], "Codex");
        assert_eq!(data["session_id"], "request");
        assert_eq!(data["conversation"]["id"], "conversation");
        assert!(data["data"]["error"]
            .as_str()
            .unwrap()
            .starts_with("upstream failed: <localrouter-redacted"));
        let raw: Value =
            serde_json::from_str(data["data"]["raw_request"].as_str().unwrap()).unwrap();
        assert_eq!(raw["content"], data["data"]["request_body"]["content"]);
        assert_eq!(
            vault
                .restore_text(raw["content"].as_str().unwrap(), true)
                .unwrap(),
            raw["content"].as_str().unwrap()
        );
        vault.set_restore_only();
        let mut allowed = json!({"content":secret});
        vault.redact_monitor(&mut allowed).unwrap();
        assert_eq!(allowed["content"], secret);
    }
}

#[cfg(test)]
mod client_map_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn client_migration_preserves_ids_and_isolates_other_clients() {
        let storage = Arc::new(lr_api_keys::MockKeychain::new());
        let owner = "client-map-migration-test".to_owned();
        let mut tags = Vec::new();
        for scope in ["conversation-one", "conversation-two"] {
            let legacy = Vault::new(storage.clone(), &owner, scope, false);
            let secret = format!("synthetic-secret-{scope}");
            legacy.register(&secret).unwrap();
            let mut value = json!({"content":secret});
            legacy.protect(&mut value).unwrap();
            legacy.bind_response(scope).unwrap();
            tags.push((value["content"].as_str().unwrap().to_owned(), secret));
        }
        let client = Vault::find_client(storage.clone(), &owner, RETENTION_SECS)
            .unwrap()
            .unwrap();
        for (tag, secret) in &tags {
            assert_eq!(client.restore_text(tag, true).unwrap(), *secret);
        }
        drop(client);
        let restarted = Vault::find_client(storage.clone(), &owner, RETENTION_SECS)
            .unwrap()
            .unwrap();
        for (tag, secret) in &tags {
            assert_eq!(restarted.restore_text(tag, true).unwrap(), *secret);
            let mut request = json!({"content":secret});
            restarted.protect(&mut request).unwrap();
            assert_eq!(request["content"], *tag);
        }
        let foreign = Vault::for_client(storage.clone(), "foreign-client");
        for (tag, _) in &tags {
            assert_eq!(foreign.restore_text(tag, true).unwrap(), tag.as_str());
        }
        assert!(
            Vault::find_client(storage, "foreign-client", RETENTION_SECS)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn expired_client_maps_are_removed_on_access_and_monitor_does_not_pin_them() {
        let storage = Arc::new(lr_api_keys::MockKeychain::new());
        let owner = "client-map-expiry-test".to_owned();
        let client = Vault::for_client(storage.clone(), &owner);
        client.register("synthetic-expiring-secret").unwrap();
        let monitor = client.monitor_context().unwrap();
        let account = client.account.clone();
        let mut index = client.index().unwrap();
        index["scopes"][&account] = Value::from(now() - RETENTION_SECS - 1);
        client.save_index(&index).unwrap();
        drop(client);
        assert!(Vault::find_client(storage.clone(), &owner, RETENTION_SECS)
            .unwrap()
            .is_none());
        assert!(storage.get(SERVICE, &account).unwrap().is_none());
        drop(monitor);
    }
    #[test]
    fn nested_json_and_unicode_escapes_restore_without_corrupting_syntax() {
        let vault = Vault::for_client(Arc::new(lr_api_keys::MockKeychain::new()), "escaped-client");
        let secret = "synthetic \"quotes\" and 'apostrophe' \\ path\r\n🔐";
        vault.register(secret).unwrap();
        let mut protected = json!({"content":secret});
        vault.protect(&mut protected).unwrap();
        let canonical = protected["content"].as_str().unwrap();
        assert!(canonical.contains("id='"));
        for tag in [
            canonical.to_owned(),
            canonical
                .replace("id='", "ID='")
                .replace("localrouter-redacted", "LOCALROUTER-REDACTED"),
            canonical.replace("'", "\""),
        ] {
            for depth in 0..5 {
                let mut encoded = json!({"token":tag});
                let mut expected = json!({"token":secret});
                for _ in 0..depth {
                    encoded = Value::String(encoded.to_string());
                    expected = Value::String(expected.to_string());
                }
                let text = encoded.to_string();
                let restored = vault.restore_text(&text, true).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&restored).unwrap(), expected);
            }
            let encoded = json!({"token":tag})
                .to_string()
                .replace('<', "\\u003c")
                .replace('>', "\\u003e");
            assert_eq!(
                serde_json::from_str::<Value>(&vault.restore_text(&encoded, true).unwrap())
                    .unwrap(),
                json!({"token":secret})
            );
        }
    }
}

#[cfg(test)]
mod store_management_tests {
    use super::*;
    use serde_json::json;
    const SECRET: &str = "synthetic-original-to-purge-1234567890";
    const OTHER: &str = "synthetic-original-to-keep-0987654321";
    #[test]
    fn inventory_never_touches_activity_and_purge_removes_legacy_aliases_only_for_its_owner() {
        let storage = Arc::new(lr_api_keys::MockKeychain::new());
        let owner = "store-management-owner";
        let mut old_tags = Vec::new();
        for scope in ["one", "two"] {
            let vault = Vault::new(storage.clone(), owner, scope, false);
            vault.register(SECRET).unwrap();
            let mut input = json!({"content":SECRET});
            vault.protect(&mut input).unwrap();
            old_tags.push(input["content"].as_str().unwrap().to_owned());
        }
        let active = Vault::find_client(storage.clone(), owner, RETENTION_SECS)
            .unwrap()
            .unwrap();
        active.register(OTHER).unwrap();
        let foreign = Vault::for_client(storage.clone(), "store-foreign-owner");
        foreign.register(SECRET).unwrap();
        let mut foreign_tag = json!({"content":SECRET});
        foreign.protect(&mut foreign_tag).unwrap();
        let mut index = active.index().unwrap();
        index["scopes"][&active.account] = json!(now() - 3600);
        active.save_index(&index).unwrap();
        let before = storage.get(SERVICE, &active.index_key()).unwrap();
        let entries = Vault::list_client(storage.clone(), owner).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(!serde_json::to_string(&entries).unwrap().contains(SECRET));
        assert_eq!(storage.get(SERVICE, &active.index_key()).unwrap(), before);
        let id = candidate(&old_tags[0], 0).unwrap().1;
        assert_eq!(
            Vault::purge_client(storage.clone(), owner, Some(&id.to_ascii_uppercase())).unwrap(),
            2
        );
        assert_eq!(
            active.restore_text(&old_tags[0], true).unwrap(),
            old_tags[0]
        );
        assert!(
            active.register(SECRET).is_ok(),
            "old request proceeds without recreating purged values"
        );
        let entries = Vault::list_client(storage.clone(), owner).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].last_used_at,
            index["scopes"][&active.account].as_u64().unwrap()
        );
        let recovered = Vault::find_client(storage.clone(), owner, RETENTION_SECS)
            .unwrap()
            .unwrap();
        for tag in &old_tags {
            assert_eq!(recovered.restore_text(tag, true).unwrap(), tag.as_str());
        }
        assert_eq!(
            recovered
                .restore_text(&entries[0].placeholder, true)
                .unwrap(),
            OTHER
        );
        assert_eq!(
            foreign
                .restore_text(foreign_tag["content"].as_str().unwrap(), true)
                .unwrap(),
            SECRET
        );
        assert_eq!(
            Vault::purge_client(
                storage.clone(),
                owner,
                Some(
                    &candidate(foreign_tag["content"].as_str().unwrap(), 0)
                        .unwrap()
                        .1
                )
            )
            .unwrap(),
            0
        );
        recovered.register(SECRET).unwrap();
        let mut fresh = json!({"content":SECRET});
        recovered.protect(&mut fresh).unwrap();
        assert!(!old_tags
            .iter()
            .any(|tag| tag == fresh["content"].as_str().unwrap()));
    }
    #[test]
    fn purge_failure_revokes_first_and_retry_allows_new_requests_without_reviving_old_vaults() {
        struct Failing {
            inner: lr_api_keys::MockKeychain,
            fail: AtomicBool,
        }
        impl KeychainStorage for Failing {
            fn get(&self, s: &str, a: &str) -> AppResult<Option<String>> {
                self.inner.get(s, a)
            }
            fn store(&self, s: &str, a: &str, v: &str) -> AppResult<()> {
                self.inner.store(s, a, v)
            }
            fn delete(&self, s: &str, a: &str) -> AppResult<()> {
                if self.fail.load(Ordering::Relaxed) {
                    Err(storage_error())
                } else {
                    self.inner.delete(s, a)
                }
            }
        }
        let storage = Arc::new(Failing {
            inner: lr_api_keys::MockKeychain::new(),
            fail: AtomicBool::new(false),
        });
        let active = Vault::for_client(storage.clone(), "purge-failure-owner");
        active.register(SECRET).unwrap();
        let mut value = json!({"content":SECRET});
        active.protect(&mut value).unwrap();
        storage.fail.store(true, Ordering::Relaxed);
        assert!(Vault::purge_client(storage.clone(), "purge-failure-owner", None).is_err());
        assert_eq!(
            active
                .restore_text(value["content"].as_str().unwrap(), true)
                .unwrap(),
            value["content"].as_str().unwrap()
        );
        assert!(
            Vault::find_client(storage.clone(), "purge-failure-owner", RETENTION_SECS).is_err()
        );
        assert!(Vault::list_client(storage.clone(), "purge-failure-owner").unwrap()[0].revoked);
        storage.fail.store(false, Ordering::Relaxed);
        assert_eq!(
            Vault::purge_client(storage.clone(), "purge-failure-owner", None).unwrap(),
            1
        );
        assert!(Vault::list_client(storage.clone(), "purge-failure-owner")
            .unwrap()
            .is_empty());
        assert!(active.register(SECRET).is_ok());
        let fresh = Vault::for_client(storage, "purge-failure-owner");
        fresh.register(SECRET).unwrap();
        assert_eq!(
            fresh
                .restore_text(value["content"].as_str().unwrap(), true)
                .unwrap(),
            value["content"].as_str().unwrap()
        );
    }
    #[test]
    fn failed_single_secret_rewrite_revokes_the_original_and_preserves_other_entries() {
        struct Failing {
            inner: lr_api_keys::MockKeychain,
            account: String,
            fail: AtomicBool,
        }
        impl KeychainStorage for Failing {
            fn get(&self, s: &str, a: &str) -> AppResult<Option<String>> {
                self.inner.get(s, a)
            }
            fn store(&self, s: &str, a: &str, v: &str) -> AppResult<()> {
                if a == self.account && self.fail.load(Ordering::Relaxed) {
                    Err(storage_error())
                } else {
                    self.inner.store(s, a, v)
                }
            }
            fn delete(&self, s: &str, a: &str) -> AppResult<()> {
                self.inner.delete(s, a)
            }
        }
        let owner = "single-purge-write-failure";
        let storage = Arc::new(Failing {
            inner: lr_api_keys::MockKeychain::new(),
            account: key(owner, "client-secret-map-v2"),
            fail: AtomicBool::new(false),
        });
        let vault = Vault::for_client(storage.clone(), owner);
        vault.register(SECRET).unwrap();
        vault.register(OTHER).unwrap();
        let entries = vault.load().unwrap();
        let id = entries
            .iter()
            .find(|(_, value)| value.as_str() == SECRET)
            .unwrap()
            .0
            .clone();
        storage.fail.store(true, Ordering::Relaxed);
        assert!(Vault::purge_client(storage.clone(), owner, Some(&id)).is_err());
        let listed = Vault::list_client(storage.clone(), owner).unwrap();
        assert_eq!(listed.len(), 2);
        assert!(
            listed
                .iter()
                .find(|entry| entry.reference_id == id)
                .unwrap()
                .revoked
        );
        assert!(
            !listed
                .iter()
                .find(|entry| entry.reference_id != id)
                .unwrap()
                .revoked
        );
        let current = Vault::for_client(storage.clone(), owner);
        current.allowed.lock().unwrap().insert(id.clone());
        assert_eq!(
            current.restore_text(&marker(&id), true).unwrap(),
            marker(&id)
        );
        storage.fail.store(false, Ordering::Relaxed);
        assert_eq!(
            Vault::purge_client(storage.clone(), owner, Some(&id)).unwrap(),
            1
        );
        let raw = storage
            .inner
            .get(SERVICE, &storage.account)
            .unwrap()
            .unwrap();
        assert!(!raw.contains(SECRET));
        assert!(raw.contains(OTHER));
    }

    #[test]
    fn store_management_survives_file_restart_and_observes_expiry_without_extending_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("originals.json");
        let storage =
            Arc::new(lr_api_keys::keychain_trait::FileKeychain::new(path.clone()).unwrap());
        let vault = Vault::for_client(storage.clone(), "persistent-store-owner");
        vault.register(SECRET).unwrap();
        let inventory = Vault::list_client(storage.clone(), "persistent-store-owner").unwrap();
        drop(vault);
        drop(storage);
        let storage =
            Arc::new(lr_api_keys::keychain_trait::FileKeychain::new(path.clone()).unwrap());
        let restored = Vault::list_client(storage.clone(), "persistent-store-owner").unwrap();
        assert_eq!(inventory[0].placeholder, restored[0].placeholder);
        assert_eq!(inventory[0].expires_at, restored[0].expires_at);
        let vault = Vault::for_client(storage.clone(), "persistent-store-owner");
        let mut index = vault.index().unwrap();
        index["scopes"][&vault.account] = json!(now() - RETENTION_SECS - 1);
        vault.save_index(&index).unwrap();
        drop(vault);
        assert!(Vault::list_client(storage.clone(), "persistent-store-owner").unwrap()[0].expired);
        assert!(
            Vault::find_client(storage.clone(), "persistent-store-owner", RETENTION_SECS)
                .unwrap()
                .is_none()
        );
        assert!(
            Vault::list_client(storage.clone(), "persistent-store-owner")
                .unwrap()
                .is_empty()
        );
        assert!(!std::fs::read_to_string(path).unwrap().contains(SECRET));
    }
    #[test]
    fn operations_carry_surrounding_context_without_the_original() {
        let storage = Arc::new(lr_api_keys::MockKeychain::new());
        let vault = Vault::for_client(storage, "operation-excerpt-owner");
        vault.register(SECRET).unwrap();
        let notices = Arc::new(Mutex::new(Vec::new()));
        let captured = notices.clone();
        vault.set_operation_observer(Arc::new(move |notice| {
            captured.lock().unwrap().push(notice);
        }));
        let mut value =
            json!({"content": format!("deploy with key {SECRET} then restart the worker")});
        vault.protect(&mut value).unwrap();
        let redact = notices.lock().unwrap()[0].clone();
        let excerpt = redact.excerpt.clone().unwrap();
        assert!(excerpt.contains("deploy with key"));
        assert!(excerpt.contains("then restart the worker"));
        assert!(excerpt.contains(&redact.reference_id));
        assert!(!excerpt.contains(SECRET));

        let reply = format!("I used {} as requested.", marker(&redact.reference_id));
        assert_eq!(
            vault
                .restore_text_at(&reply, false, "Response text")
                .unwrap(),
            format!("I used {SECRET} as requested.")
        );
        let restore = notices.lock().unwrap().last().unwrap().clone();
        assert_eq!(restore.action, "restore");
        let excerpt = restore.excerpt.unwrap();
        assert!(excerpt.contains("I used") && excerpt.contains("as requested."));
        assert!(!excerpt.contains(SECRET));
    }

    #[test]
    fn excerpts_are_bounded_and_marked_when_cut() {
        let tag = marker("0123456789abcdef0123456789abcdef");
        let text = format!("{}{tag}{}", "a".repeat(500), "b".repeat(500));
        let excerpt = reference_excerpts(&text)
            .remove("0123456789abcdef0123456789abcdef")
            .unwrap();
        assert!(excerpt.starts_with('…') && excerpt.ends_with('…'));
        assert!(excerpt.len() <= tag.len() + 2 * EXCERPT_CONTEXT + 2 * '…'.len_utf8());
    }

    #[test]
    fn operation_observers_report_only_committed_owned_substitutions_after_releasing_locks() {
        let storage = Arc::new(lr_api_keys::MockKeychain::new());
        let vault = Vault::for_client(storage.clone(), "operation-observer-owner");
        vault.register(SECRET).unwrap();
        let notices = Arc::new(Mutex::new(Vec::new()));
        let captured = notices.clone();
        vault.set_operation_observer(Arc::new(move |notice| {
            assert!(
                !Vault::list_client(storage.clone(), "operation-observer-owner")
                    .unwrap()
                    .is_empty()
            );
            captured.lock().unwrap().push(notice);
        }));
        let mut value = json!({"content":format!("{SECRET} {SECRET}")});
        vault.protect(&mut value).unwrap();
        assert_eq!(notices.lock().unwrap()[0].occurrences, 2);
        // Use an actual single reference rather than the display string containing two.
        let one = marker(&notices.lock().unwrap()[0].reference_id);
        vault.protect(&mut value).unwrap();
        assert_eq!(notices.lock().unwrap().len(), 1);
        assert_eq!(
            vault.restore_text_at(&one, true, "Tool arguments").unwrap(),
            SECRET
        );
        assert_eq!(notices.lock().unwrap()[1].action, "restore");
        assert_eq!(notices.lock().unwrap()[1].location, "Tool arguments");
        let before = notices.lock().unwrap().len();
        assert_eq!(
            vault
                .restore_text(&format!("{one} <localrouter-redacted id='unknown'/>"), true)
                .unwrap(),
            format!("{SECRET} <localrouter-redacted id='unknown'/>")
        );
        assert_eq!(notices.lock().unwrap().len(), before + 2);
        assert_eq!(
            notices.lock().unwrap().last().unwrap().action,
            "restore_warning"
        );
        let before = notices.lock().unwrap().len();
        vault.set_request_contract(&json!({"tools":[{"type":"function","name":"write","parameters":{"type":"object","properties":{"value":{"enum":[one]}}}}]})).unwrap();
        assert_eq!(notices.lock().unwrap().len(), before);
        assert!(!format!("{:?}", notices.lock().unwrap()).contains(SECRET));
    }
}

#[cfg(test)]
mod corrupt_storage_availability_tests {
    use super::*;
    #[test]
    fn corrupt_or_foreign_records_are_quarantined_without_disclosure_or_durable_overwrite() {
        for foreign in [false, true] {
            let durable = Arc::new(lr_api_keys::MockKeychain::new());
            let storage: Arc<dyn KeychainStorage> = Arc::new(
                lr_api_keys::keychain_trait::ResilientSecretStorage::new(durable.clone()),
            );
            let owner = if foreign {
                "foreign-record-client"
            } else {
                "corrupt-record-client"
            };
            let vault = Vault::for_client(storage.clone(), owner);
            vault.register("old-owned-original").unwrap();
            let bad = if foreign {
                serde_json::json!({"owner":"another-client","entries":{"abc123":"foreign-original-must-not-be-revealed"}}).to_string()
            } else {
                "not valid record JSON".into()
            };
            durable.store(SERVICE, &vault.account, &bad).unwrap();
            // Found when it is first read after a restart.
            let storage: Arc<dyn KeychainStorage> = Arc::new(
                lr_api_keys::keychain_trait::ResilientSecretStorage::new(durable.clone()),
            );
            let fresh = Vault::find_client(storage.clone(), owner, RETENTION_SECS)
                .unwrap()
                .unwrap_or_else(|| Vault::for_client(storage.clone(), owner));
            fresh.register("new-owned-original").unwrap();
            let mut value = serde_json::json!({"content":"new-owned-original"});
            fresh.protect(&mut value).unwrap();
            assert_ne!(value["content"], "new-owned-original");
            assert!(storage.persistence_warning());
            assert_eq!(
                fresh
                    .restore_text(value["content"].as_str().unwrap(), true)
                    .unwrap(),
                "new-owned-original"
            );
            let foreign_tag = "<localrouter-secret id='abc123'/>";
            assert_eq!(fresh.restore_text(foreign_tag, true).unwrap(), foreign_tag);
            assert_eq!(durable.get(SERVICE, &vault.account).unwrap().unwrap(), bad);
        }
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;
    use lr_api_keys::MockKeychain;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Counting {
        inner: MockKeychain,
        writes: AtomicUsize,
    }
    impl KeychainStorage for Counting {
        fn store(&self, s: &str, a: &str, v: &str) -> AppResult<()> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            self.inner.store(s, a, v)
        }
        fn get(&self, s: &str, a: &str) -> AppResult<Option<String>> {
            self.inner.get(s, a)
        }
        fn delete(&self, s: &str, a: &str) -> AppResult<()> {
            self.inner.delete(s, a)
        }
    }

    fn request(storage: &Arc<Counting>, text: &str) -> Value {
        let vault = Vault::find_client(storage.clone(), "client", RETENTION_SECS)
            .unwrap()
            .expect("the client has a map");
        let mut body = serde_json::json!({"model":"m","input":[{"role":"user","content":text}]});
        vault.protect(&mut body).unwrap();
        vault
            .bind_opaque(&serde_json::json!({"encrypted_content":text}))
            .unwrap();
        vault.bind_response("resp").unwrap();
        vault
            .restore_text(body["input"][0]["content"].as_str().unwrap(), true)
            .unwrap();
        body
    }

    #[test]
    fn requests_write_nothing_unless_something_changed() {
        let storage = Arc::new(Counting::default());
        let vault = Vault::for_client(storage.clone(), "client");
        vault.register("original-one").unwrap();
        // Gives existing records of earlier versions their final form.
        request(&storage, "first");
        let writes = || storage.writes.swap(0, Ordering::Relaxed);
        writes();
        for _ in 0..5 {
            let body = request(&storage, "say original-one twice: original-one");
            assert!(!body.to_string().contains("original-one"));
        }
        assert_eq!(writes(), 0);

        // The time of the last activity is kept, but not to the second.
        let mut index = vault.index().unwrap();
        index["scopes"][&vault.account] = (now() - ACTIVITY_SECS).into();
        index["responses"]["resp_old"] = vault.account.clone().into();
        index["opaque"]["old"] = serde_json::json!({"account":vault.account,"ids":[]});
        vault.save_index(&index).unwrap();
        writes();
        request(&storage, "again");
        request(&storage, "and again");
        assert_eq!(writes(), 1);
        let index = vault.index().unwrap();
        assert!(now() - index["scopes"][&vault.account].as_u64().unwrap() < 60);
        assert_eq!(index["responses"], serde_json::json!({}));
        assert_eq!(index["opaque"], serde_json::json!({}));

        vault.register("original-two").unwrap();
        assert_eq!(writes(), 2);
    }

    #[test]
    fn a_cleanup_without_anything_to_remove_writes_nothing() {
        let storage = Arc::new(Counting::default());
        for owner in ["live", "removed"] {
            let vault = Vault::for_client(storage.clone(), owner);
            vault.register("original").unwrap();
        }
        // As if the registry did not exist yet.
        storage.delete(SERVICE, OWNERS).unwrap();
        let live = ["live".to_string()];
        let cleanup = || {
            storage.writes.store(0, Ordering::Relaxed);
            Vault::cleanup_registered(storage.clone(), &live, RETENTION_SECS).unwrap();
            Vault::forget_client(storage.clone(), "removed").unwrap();
            storage.writes.load(Ordering::Relaxed)
        };
        assert!(cleanup() > 0);
        let owners = Vault::stored_owners(storage.as_ref()).unwrap();
        assert_eq!(owners.len(), 2);
        assert_eq!(cleanup(), 0);
        let left = |owner| Vault::list_client(storage.clone(), owner).unwrap().len();
        assert_eq!((left("live"), left("removed")), (1, 0));
    }

    #[test]
    fn other_requests_go_on_while_one_is_masked() {
        let storage: Arc<dyn KeychainStorage> = Arc::new(MockKeychain::new());
        let vault = Vault::for_client(storage.clone(), "client");
        vault.register("original-one").unwrap();
        // Runs between reading the originals and masking the content.
        let meanwhile = storage.clone();
        vault.set_mask_exemptions(Arc::new(move |values: &[&str]| {
            let other = Vault::for_client(meanwhile.clone(), "other");
            other.register("original-two").unwrap();
            // Also a purge, which the request must not undo.
            Vault::purge_client(meanwhile.clone(), "client", None).unwrap();
            vec![false; values.len()]
        }));
        let mut body = serde_json::json!({"content":"original-one"});
        vault.protect(&mut body).unwrap();
        assert!(!body.to_string().contains("original-one"));
        assert!(Vault::list_client(storage.clone(), "client")
            .unwrap()
            .is_empty());
        assert_eq!(Vault::list_client(storage, "other").unwrap().len(), 1);
    }

    #[test]
    fn other_requests_go_on_while_decisions_are_looked_up_for_the_list() {
        let storage: Arc<dyn KeychainStorage> = Arc::new(MockKeychain::new());
        let vault = Vault::for_client(storage.clone(), "client");
        vault.register("original-one").unwrap();
        let (asked, was_asked) = std::sync::mpsc::channel();
        let (answer, answered) = std::sync::mpsc::channel::<()>();
        let answered = Mutex::new(answered);
        vault.set_mask_exemptions(Arc::new(move |values: &[&str]| {
            asked.send(()).unwrap();
            let _ = answered.lock().unwrap().recv();
            vec![true; values.len()]
        }));
        let list = std::thread::spawn(move || vault.mask_exempt_references().unwrap().len());
        was_asked.recv().unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let other = Vault::for_client(storage, "other");
            other.register("original-two").unwrap();
            let mut body = serde_json::json!({"content":"original-two"});
            other.protect(&mut body).unwrap();
            done.send(()).unwrap();
        });
        let went_on = finished.recv_timeout(std::time::Duration::from_secs(30));
        answer.send(()).unwrap();
        assert_eq!(list.join().unwrap(), 1);
        assert!(went_on.is_ok(), "the store was locked during the decision");
    }

    /// What `Finder` replaces: looking for one original after the other.
    fn one_by_one(text: &str, originals: &[&str]) -> Vec<(usize, usize, usize)> {
        let mut found = Vec::new();
        for (at, original) in originals.iter().enumerate() {
            for start in (0..text.len()).filter(|start| text.is_char_boundary(*start)) {
                if !original.is_empty() && text[start..].starts_with(original) {
                    found.push((start, start + original.len(), at));
                }
            }
        }
        found
    }

    #[test]
    fn all_originals_are_found_in_one_pass() {
        let random = SystemRandom::new();
        for _ in 0..500 {
            let mut bytes = [0u8; 80];
            random.fill(&mut bytes).unwrap();
            // Few different characters, so they overlap and contain each other.
            let text: String = bytes
                .iter()
                .map(|b| ['a', 'b', 'é', '<'][usize::from(b % 4)])
                .collect();
            let chars: Vec<char> = text.chars().collect();
            let originals: Vec<String> = (0..12)
                .map(|i| {
                    chars[i * 6..i * 6 + 1 + usize::from(bytes[i] % 5)]
                        .iter()
                        .collect()
                })
                .chain([String::new()])
                .collect();
            let originals: Vec<&str> = originals.iter().map(String::as_str).collect();
            let finder = Finder::new(originals.iter().copied()).unwrap();
            let mut found = finder.all(&text);
            let mut expected = one_by_one(&text, &originals);
            found.sort_unstable();
            expected.sort_unstable();
            assert_eq!(found, expected, "{text} {originals:?}");
            assert_eq!(
                finder.found_in("aé"),
                !one_by_one("aé", &originals).is_empty()
            );
        }
        let nothing = Finder::new(std::iter::empty()).unwrap();
        assert!(!nothing.found_in("text") && nothing.all("text").is_empty());
    }
}
