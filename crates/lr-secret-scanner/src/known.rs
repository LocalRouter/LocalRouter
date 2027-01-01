//! Permanent index of known secrets: values LocalRouter was told are secret,
//! such as every password fetched from a password manager.
//!
//! The database holds no value and no preview. For each secret it has an
//! HMAC-SHA256 of the value, its length, keyed tags of its first and last
//! bytes, and where it came from. The key is in the OS credential store, so
//! the database alone says nothing even about a weak password.
//!
//! Searching does not hash every part of a text. One pass keeps a rolling
//! hash of the last [`WIDE`] bytes and looks it up in a bitmap of the first
//! tags; only where that hits, and the last tag fits as well, is the HMAC
//! calculated, for the lengths stored under that tag.
use lr_api_keys::KeychainStorage;
use lr_types::AppResult;
use parking_lot::{Mutex, RwLock};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const SERVICE: &str = "LocalRouter-Known-Secrets-v1";
const ACCOUNT: &str = "index-key";
/// Values of at least this many bytes are found anywhere in a text.
const WIDE: usize = 8;
/// Shorter ones, down to this many, only as a whole word.
const NARROW: usize = 6;
const TAG_BITS: u32 = 24;
/// Values easier to guess than this (10^n attempts) occur in ordinary text.
const COMMON_GUESSES_LOG10: f64 = 4.0;
/// Random letters take 10 attempts for each. Words, and what is made of
/// them, take fewer.
const WORD_GUESSES_LOG10: f64 = 0.7;
/// zxcvbn's matching is superlinear in length; longer values are not common.
const COMMON_MAX_CHARS: usize = 40;
/// How exactly the last use of a secret is recorded.
const SEEN_SECS: u64 = 24 * 60 * 60;
const RETRY: Duration = Duration::from_secs(30);

type Digest = [u8; 32];

/// Where a known secret came from.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Origin {
    /// The password manager connection, or [`Origin::MARKED`].
    pub source: String,
    /// The id of the item in it.
    pub item: String,
    /// Which part of the item, such as `password`.
    pub field: String,
}

impl Origin {
    /// Values the user marked with "Always redact this secret".
    pub const MARKED: &'static str = "marked";
}

/// What [`KnownSecrets::add`] did with a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    /// Not in the index before.
    New,
    /// Already in the index; the origin was added.
    Known,
    /// Too short, or so common that ordinary text would be full of
    /// references. It is not in the index.
    Unsuitable,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct KnownSecret {
    /// Identifies the entry; says nothing about the value.
    pub id: String,
    pub origins: Vec<Origin>,
    pub added_at: u64,
    pub last_seen_at: Option<u64>,
}

/// Why the index cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Problem {
    /// The entries were made with a key that is gone. They find nothing any
    /// more and are replaced when the next secret is added.
    KeyLost { entries: usize },
    /// The database or the credential store cannot be read right now.
    Unavailable { reason: String },
}

impl Problem {
    pub fn message(&self) -> String {
        match self {
            Self::KeyLost { entries } => format!(
                "The key of the known passwords is gone, so {entries} of them are no longer recognised"
            ),
            Self::Unavailable { reason } => {
                format!("Known passwords could not be checked: {reason}")
            }
        }
    }
}

/// One length of window: [`WIDE`] or [`NARROW`] bytes.
#[derive(Clone)]
struct Window {
    width: usize,
    base: u64,
    /// `base` to the power of `width - 1`, to take the oldest byte out.
    pow: u64,
    /// One bit per tag.
    bitmap: Vec<u64>,
    /// The lengths and last tags of the secrets with a first tag.
    candidates: HashMap<u32, Vec<(usize, u32)>>,
}

impl Window {
    fn new(width: usize, base: u64) -> Self {
        Self {
            width,
            base,
            pow: (1..width).fold(1u64, |pow, _| pow.wrapping_mul(base)),
            bitmap: Vec::new(),
            candidates: HashMap::new(),
        }
    }
    fn push(&self, hash: u64, byte: u8) -> u64 {
        hash.wrapping_mul(self.base)
            .wrapping_add(u64::from(byte) + 1)
    }
    fn tag(hash: u64) -> u32 {
        (((hash ^ (hash >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9)) >> (64 - TAG_BITS)) as u32
    }
    fn tag_of(&self, bytes: &[u8]) -> u32 {
        Self::tag(bytes.iter().fold(0, |hash, byte| self.push(hash, *byte)))
    }
    fn insert(&mut self, first: u32, length: usize, last: u32) {
        if self.bitmap.is_empty() {
            self.bitmap = vec![0; 1 << (TAG_BITS - 6)];
        }
        self.bitmap[(first >> 6) as usize] |= 1 << (first & 63);
        let candidates = self.candidates.entry(first).or_default();
        if !candidates.contains(&(length, last)) {
            candidates.push((length, last));
        }
    }
    /// Call `f` with every place where a secret of this window may be.
    fn scan(&self, text: &[u8], f: &mut dyn FnMut(Range<usize>)) {
        if self.bitmap.is_empty() || text.len() < self.width {
            return;
        }
        let mut hash = text[..self.width - 1]
            .iter()
            .fold(0, |hash, byte| self.push(hash, *byte));
        for (start, window) in text.windows(self.width).enumerate() {
            hash = self.push(hash, window[self.width - 1]);
            let tag = Self::tag(hash);
            if self.bitmap[(tag >> 6) as usize] >> (tag & 63) & 1 == 1 {
                for &(length, last) in self.candidates.get(&tag).into_iter().flatten() {
                    let end = start + length;
                    if end <= text.len() && self.tag_of(&text[end - self.width..end]) == last {
                        f(start..end);
                    }
                }
            }
            hash = hash.wrapping_sub((u64::from(window[0]) + 1).wrapping_mul(self.pow));
        }
    }
}

/// What the search needs, in memory.
#[derive(Clone)]
struct Index {
    key: hmac::Key,
    wide: Window,
    narrow: Window,
    digests: HashSet<Digest>,
    longest: usize,
}

impl Index {
    fn new(key: &[u8]) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key);
        let base = |name: &str| {
            let tag = hmac::sign(&key, name.as_bytes());
            // Odd, so that no byte is lost in the multiplication.
            u64::from_le_bytes(tag.as_ref()[..8].try_into().expect("8 bytes")) | 1
        };
        Self {
            wide: Window::new(WIDE, base("rolling hash, 8 bytes")),
            narrow: Window::new(NARROW, base("rolling hash, 6 bytes")),
            key,
            digests: HashSet::new(),
            longest: 0,
        }
    }
    /// Tells whether entries were made with this key.
    fn check(&self) -> Vec<u8> {
        hmac::sign(&self.key, b"known secrets").as_ref().to_vec()
    }
    fn digest(&self, value: &[u8]) -> Digest {
        let mut context = hmac::Context::with_key(&self.key);
        context.update(b"value:");
        context.update(value);
        context.sign().as_ref().try_into().expect("32 bytes")
    }
    fn tags(&self, value: &[u8]) -> (u32, u32) {
        let window = if value.len() < WIDE {
            &self.narrow
        } else {
            &self.wide
        };
        (
            window.tag_of(&value[..window.width]),
            window.tag_of(&value[value.len() - window.width..]),
        )
    }
    fn insert(&mut self, digest: Digest, length: usize, tags: (u32, u32)) {
        let window = if length < WIDE {
            &mut self.narrow
        } else {
            &mut self.wide
        };
        window.insert(tags.0, length, tags.1);
        self.longest = self.longest.max(length);
        self.digests.insert(digest);
    }
    fn find(&self, text: &str) -> Vec<(Range<usize>, Digest)> {
        let bytes = text.as_bytes();
        let mut found = Vec::new();
        self.wide.scan(bytes, &mut |range| {
            let digest = self.digest(&bytes[range.clone()]);
            if self.digests.contains(&digest) {
                found.push((range, digest));
            }
        });
        self.narrow.scan(bytes, &mut |range| {
            let digest = self.digest(&bytes[range.clone()]);
            if self.digests.contains(&digest) && whole_word(text, &range) {
                found.push((range, digest));
            }
        });
        found.sort_unstable_by_key(|(range, _)| (range.start, range.end));
        found
    }
}

/// The value does not go on before or after `range`. A complete value starts
/// and ends at character boundaries.
fn whole_word(text: &str, range: &Range<usize>) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    !text[..range.start].chars().next_back().is_some_and(word)
        && !text[range.end..].chars().next().is_some_and(word)
}

/// Whether ordinary text would contain `value` by chance.
fn unsuitable(value: &str) -> bool {
    value.len() < NARROW
        || value.contains(crate::placeholders::TAG)
        || value == crate::redaction::REDACTION_MESSAGE
        || (value.chars().count() <= COMMON_MAX_CHARS
            && zxcvbn::zxcvbn(value, &[]).guesses_log10() < COMMON_GUESSES_LOG10)
}

/// An email address, a phone number, or a few plain words. People keep those
/// in notes and hidden fields too, where not everything is a secret.
pub fn is_ordinary(value: &str) -> bool {
    let value = value.trim();
    is_email(value) || is_phone(value) || are_plain_words(value)
}

fn is_email(value: &str) -> bool {
    let Some((name, host)) = value.split_once('@') else {
        return false;
    };
    let plain = |text: &str, more: &str| {
        let allowed = |c: char| c.is_alphanumeric() || more.contains(c);
        !text.is_empty() && text.chars().all(allowed)
    };
    let end = host.rsplit_once('.').map(|(_, end)| end);
    plain(name, "._+-")
        && plain(host, ".-")
        && end.is_some_and(|end| end.len() >= 2 && end.chars().all(char::is_alphabetic))
}

fn is_phone(value: &str) -> bool {
    let digits = value.chars().filter(char::is_ascii_digit).count();
    let written = |c: char| c.is_ascii_digit() || "+-(). /".contains(c);
    value.starts_with(['+', '(']) && value.chars().all(written) && (7..=15).contains(&digits)
}

fn are_plain_words(value: &str) -> bool {
    let words: Vec<_> = value.split_whitespace().take(4).collect();
    // A longer row of words may be a passphrase.
    (1..=3).contains(&words.len())
        && words.iter().all(|word| {
            let mut letters = word.chars();
            let length = word.chars().count();
            letters.next().is_some_and(char::is_alphabetic)
                && letters.all(char::is_lowercase)
                && length <= COMMON_MAX_CHARS
                && zxcvbn::zxcvbn(word, &[]).guesses_log10()
                    < (WORD_GUESSES_LOG10 * length as f64).max(COMMON_GUESSES_LOG10)
        })
}

enum State {
    Ready(Arc<Index>),
    /// No entries and no key yet.
    Empty,
    KeyLost(usize),
    Failed {
        reason: String,
        at: Instant,
    },
}

/// The index of this LocalRouter. Cheap to ask while it is empty.
/// Longer than any one-time code is valid.
const CODES_FOR: Duration = Duration::from_secs(5 * 60);

pub struct KnownSecrets {
    path: Option<PathBuf>,
    storage: Arc<dyn KeychainStorage>,
    state: RwLock<State>,
    /// Writers, and whoever reads the database.
    database: Mutex<()>,
    /// Secrets may be added at any time, so clients need references that can
    /// be restored even while there are none yet.
    expected: AtomicBool,
    /// When each secret was last found, as far as it is noted.
    seen: Mutex<HashMap<Digest, u64>>,
    /// One-time codes and where they came from, until they are of no use.
    codes: Mutex<Vec<(Instant, Zeroizing<String>, String)>>,
}

impl KnownSecrets {
    /// The index stored at `path`. The file and its key are only created with
    /// the first secret.
    pub fn open(path: PathBuf, storage: Arc<dyn KeychainStorage>) -> Self {
        let known = Self {
            path: Some(path),
            storage,
            state: RwLock::new(State::Empty),
            database: Mutex::new(()),
            expected: AtomicBool::new(false),
            seen: Mutex::default(),
            codes: Mutex::default(),
        };
        known.reload();
        known
    }

    fn connect(&self, create: bool) -> Result<Option<Connection>, String> {
        let path = self.path.as_ref().ok_or("There is no database")?;
        if !create && !path.exists() {
            return Ok(None);
        }
        let connection = Connection::open(path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        // Answers with the new value, which a batch does not allow.
        connection
            .query_row("PRAGMA secure_delete = ON", [], |_| Ok(()))
            .map_err(|e| e.to_string())?;
        connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value BLOB NOT NULL);
                 CREATE TABLE IF NOT EXISTS secrets (
                     digest BLOB PRIMARY KEY,
                     length INTEGER NOT NULL,
                     first_tag INTEGER NOT NULL,
                     last_tag INTEGER NOT NULL,
                     added_at INTEGER NOT NULL,
                     last_seen_at INTEGER
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS origins (
                     digest BLOB NOT NULL REFERENCES secrets(digest) ON DELETE CASCADE,
                     source TEXT NOT NULL,
                     item TEXT NOT NULL,
                     field TEXT NOT NULL,
                     PRIMARY KEY (digest, source, item, field)
                 ) WITHOUT ROWID;
                 CREATE INDEX IF NOT EXISTS origins_of ON origins (source, item);
                 CREATE TABLE IF NOT EXISTS unsuitable (
                     digest BLOB NOT NULL,
                     source TEXT NOT NULL,
                     item TEXT NOT NULL,
                     field TEXT NOT NULL,
                     PRIMARY KEY (digest, source, item, field)
                 ) WITHOUT ROWID;",
            )
            .map_err(|e| e.to_string())?;
        Ok(Some(connection))
    }

    fn key(&self) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        use base64::Engine;
        let stored = self
            .storage
            .get(SERVICE, ACCOUNT)
            .map_err(|e| e.to_string())?
            .map(Zeroizing::new);
        Ok(stored
            .and_then(|key| {
                base64::engine::general_purpose::STANDARD
                    .decode(key.trim())
                    .ok()
            })
            .filter(|key| key.len() == 32)
            .map(Zeroizing::new))
    }

    fn create_key(&self) -> Result<Zeroizing<Vec<u8>>, String> {
        use base64::Engine;
        let mut key = Zeroizing::new(vec![0u8; 32]);
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| "No random numbers available")?;
        let encoded = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(&*key));
        self.storage
            .store(SERVICE, ACCOUNT, &encoded)
            .map_err(|e| e.to_string())?;
        Ok(key)
    }

    fn read(&self) -> Result<State, String> {
        let Some(connection) = self.connect(false)? else {
            return Ok(State::Empty);
        };
        let entries: usize = connection
            .query_row("SELECT COUNT(*) FROM secrets", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        if entries == 0 {
            return Ok(State::Empty);
        }
        let Some(key) = self.key()? else {
            return Ok(State::KeyLost(entries));
        };
        let mut index = Index::new(&key);
        let check = check_of(&connection).map_err(|e| e.to_string())?;
        if check.as_deref() != Some(&index.check()) {
            return Ok(State::KeyLost(entries));
        }
        let mut statement = connection
            .prepare("SELECT digest, length, first_tag, last_tag, last_seen_at FROM secrets")
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Digest>(0)?,
                    row.get::<_, usize>(1)?,
                    (row.get::<_, u32>(2)?, row.get::<_, u32>(3)?),
                    row.get::<_, Option<u64>>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut last_seen = self.seen.lock();
        last_seen.clear();
        for row in rows {
            let (digest, length, tags, seen) = row.map_err(|e| e.to_string())?;
            if length >= NARROW && tags.0 >> TAG_BITS == 0 {
                index.insert(digest, length, tags);
                last_seen.extend(seen.map(|at| (digest, at)));
            }
        }
        Ok(State::Ready(Arc::new(index)))
    }

    /// Read the database and its key again.
    pub fn reload(&self) {
        let _database = self.database.lock();
        self.reload_locked();
    }
    fn reload_locked(&self) {
        let state = self.read().unwrap_or_else(|reason| {
            tracing::error!("Known secrets are unavailable: {reason}");
            State::Failed {
                reason,
                at: Instant::now(),
            }
        });
        if let State::KeyLost(entries) = &state {
            tracing::error!("The key of the known secrets is gone; {entries} entries are unusable");
        }
        *self.state.write() = state;
    }

    fn index(&self) -> Option<Arc<Index>> {
        match &*self.state.read() {
            State::Ready(index) => return Some(index.clone()),
            State::Failed { at, .. } if at.elapsed() >= RETRY => {}
            _ => return None,
        }
        // One of the waiting requests tries; the others go on.
        let _database = self.database.try_lock()?;
        self.reload_locked();
        match &*self.state.read() {
            State::Ready(index) => Some(index.clone()),
            _ => None,
        }
    }

    pub fn problem(&self) -> Option<Problem> {
        match &*self.state.read() {
            State::Ready(_) | State::Empty => None,
            State::KeyLost(entries) => Some(Problem::KeyLost { entries: *entries }),
            State::Failed { reason, .. } => Some(Problem::Unavailable {
                reason: reason.clone(),
            }),
        }
    }

    /// Clients can be given secrets, so their requests and responses have to
    /// go through a [`Vault`](crate::placeholders::Vault) whatever their
    /// scanning setting is.
    pub fn in_use(&self) -> bool {
        self.expected.load(Ordering::Acquire) || !matches!(*self.state.read(), State::Empty)
    }
    /// See [`in_use`](Self::in_use); set while a password manager is connected.
    pub fn set_expected(&self, expected: bool) {
        self.expected.store(expected, Ordering::Release);
    }

    /// Bytes of the longest known secret.
    pub fn longest(&self) -> usize {
        self.index().map_or(0, |index| index.longest)
    }

    /// Where known secrets are in `text`. They may overlap.
    pub fn find(&self, text: &str) -> Vec<Range<usize>> {
        let Some(index) = self.index() else {
            return Vec::new();
        };
        let found = index.find(text);
        if !found.is_empty() {
            self.mark_seen(found.iter().map(|(_, digest)| *digest));
        }
        found.into_iter().map(|(range, _)| range).collect()
    }

    /// Whether there is a known secret in `text`.
    pub fn found_in(&self, text: &str) -> bool {
        self.index()
            .is_some_and(|index| !index.find(text).is_empty())
    }

    /// Note for the user when a secret was last found, once a day.
    fn mark_seen(&self, digests: impl Iterator<Item = Digest>) {
        let now = now();
        let due: HashSet<_> = {
            let seen = self.seen.lock();
            let recent = |at: &u64| at + SEEN_SECS > now;
            digests
                .filter(|digest| !seen.get(digest).is_some_and(recent))
                .collect()
        };
        if due.is_empty() {
            return;
        }
        // A request does not wait for it.
        let Some(_database) = self.database.try_lock() else {
            return;
        };
        let written = self.connect(false).and_then(|connection| {
            for digest in &due {
                connection
                    .as_ref()
                    .map(|c| {
                        c.execute(
                            "UPDATE secrets SET last_seen_at = ?2 WHERE digest = ?1",
                            params![digest, now],
                        )
                    })
                    .transpose()
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        });
        if let Err(error) = written {
            tracing::warn!("Could not note the use of a known secret: {error}");
        }
        // Also after a failure, or every request would try again.
        let mut seen = self.seen.lock();
        seen.extend(due.into_iter().map(|digest| (digest, now)));
    }

    /// Add secrets. They are found as soon as this returns.
    ///
    /// Surrounding whitespace is left out: a key file ends with a line break
    /// that its copy elsewhere may not have.
    pub fn add(&self, secrets: &[(&str, Origin)]) -> Result<Vec<Added>, String> {
        let suitable: Vec<_> = secrets
            .iter()
            .map(|(value, _)| Some(value.trim()).filter(|value| !unsuitable(value)))
            .collect();
        if suitable.iter().all(Option::is_none) {
            return Ok(vec![Added::Unsuitable; secrets.len()]);
        }
        let _database = self.database.lock();
        if matches!(*self.state.read(), State::Failed { .. }) {
            self.reload_locked();
        }
        let mut connection = self
            .connect(true)?
            .ok_or("The database could not be created")?;
        let (mut index, first) = match &*self.state.read() {
            State::Ready(index) => (index.clone(), false),
            State::Failed { reason, .. } => return Err(reason.clone()),
            State::Empty | State::KeyLost(_) => {
                let key = match self.key()? {
                    Some(key) => key,
                    None => self.create_key()?,
                };
                (Arc::new(Index::new(&key)), true)
            }
        };
        let now = now();
        let changed = Arc::make_mut(&mut index);
        let transaction = connection.transaction().map_err(|e| e.to_string())?;
        let result = (|| -> rusqlite::Result<Vec<Added>> {
            if first {
                // The entries of a lost key are of no use to anyone.
                transaction.execute("DELETE FROM secrets", [])?;
                start_with(&transaction, changed)?;
            }
            let mut outcome = Vec::with_capacity(secrets.len());
            for ((_, origin), value) in secrets.iter().zip(&suitable) {
                let Some(value) = value else {
                    outcome.push(Added::Unsuitable);
                    continue;
                };
                let digest = changed.digest(value.as_bytes());
                let tags = changed.tags(value.as_bytes());
                let new = !changed.digests.contains(&digest);
                if new {
                    transaction.execute(
                        "INSERT OR IGNORE INTO secrets
                         (digest, length, first_tag, last_tag, added_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![digest, value.len(), tags.0, tags.1, now],
                    )?;
                    changed.insert(digest, value.len(), tags);
                }
                transaction.execute(
                    "INSERT OR IGNORE INTO origins (digest, source, item, field)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![digest, origin.source, origin.item, origin.field],
                )?;
                outcome.push(if new { Added::New } else { Added::Known });
            }
            Ok(outcome)
        })()
        .map_err(|e| e.to_string())?;
        transaction.commit().map_err(|e| e.to_string())?;
        *self.state.write() = State::Ready(index);
        Ok(result)
    }

    /// Note where values come from that are [`Added::Unsuitable`]. They are
    /// not looked for, but [`origins_of`](Self::origins_of) knows them.
    pub fn note_unsuitable(&self, secrets: &[(&str, Origin)]) -> Result<(), String> {
        let _database = self.database.lock();
        let mut connection = self
            .connect(true)?
            .ok_or("The database could not be created")?;
        let key = match self.key()? {
            Some(key) => key,
            None => self.create_key()?,
        };
        let index = Index::new(&key);
        let transaction = connection.transaction().map_err(|e| e.to_string())?;
        start_with(&transaction, &index).map_err(|e| e.to_string())?;
        for (value, origin) in secrets {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO unsuitable (digest, source, item, field)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        index.digest(value.trim().as_bytes()),
                        origin.source,
                        origin.item,
                        origin.field
                    ],
                )
                .map_err(|e| e.to_string())?;
        }
        transaction.commit().map_err(|e| e.to_string())?;
        if matches!(*self.state.read(), State::KeyLost(_)) {
            self.reload_locked();
        }
        Ok(())
    }

    /// Note where a one-time code came from, for as long as it can be of use.
    pub fn note_code(&self, code: &str, source: &str) {
        let mut codes = self.codes.lock();
        codes.retain(|(at, ..)| at.elapsed() < CODES_FOR);
        codes.push((Instant::now(), Zeroizing::new(code.into()), source.into()));
    }

    /// The password managers this value came from, or a known secret in it.
    pub fn sources_of(&self, value: &str) -> Result<Vec<String>, String> {
        let codes = self.codes.lock();
        let codes = codes
            .iter()
            .filter(|(at, code, _)| at.elapsed() < CODES_FOR && code.as_str() == value);
        let mut sources: Vec<_> = codes.map(|(.., source)| source.clone()).collect();
        sources.extend(self.origins_of(value)?.into_iter().map(|o| o.source));
        Ok(sources)
    }

    /// Where this value came from, and the known secrets in it. An error if
    /// there are entries, but they cannot be told apart without their key.
    pub fn origins_of(&self, value: &str) -> Result<Vec<Origin>, String> {
        let _database = self.database.lock();
        let Some(connection) = self.connect(false)? else {
            return Ok(Vec::new());
        };
        let text = |e: rusqlite::Error| e.to_string();
        let entries: bool = connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM origins) OR EXISTS (SELECT 1 FROM unsuitable)",
                [],
                |row| row.get(0),
            )
            .map_err(text)?;
        if !entries {
            return Ok(Vec::new());
        }
        let lost = "The key of the known secrets is gone";
        let own = Index::new(&self.key()?.ok_or(lost)?);
        if check_of(&connection).map_err(text)?.as_deref() != Some(&own.check()) {
            return Err(lost.into());
        }
        let index = match &*self.state.read() {
            State::Ready(index) => Some(index.clone()),
            State::Empty => None,
            State::KeyLost(_) => return Err(lost.into()),
            State::Failed { reason, .. } => return Err(reason.clone()),
        };
        let mut digests = vec![own.digest(value.trim().as_bytes())];
        digests.extend(index.iter().flat_map(|index| {
            let found = index.find(value).into_iter();
            found.map(|(_, digest)| digest)
        }));
        let mut seen = HashSet::new();
        digests.retain(|digest| seen.insert(*digest));
        let mut statement = connection
            .prepare(
                "SELECT source, item, field FROM origins WHERE digest = ?1
                 UNION SELECT source, item, field FROM unsuitable WHERE digest = ?1",
            )
            .map_err(text)?;
        let mut origins = Vec::new();
        for digest in digests {
            let found = statement
                .query_map([digest], |row| {
                    Ok(Origin {
                        source: row.get(0)?,
                        item: row.get(1)?,
                        field: row.get(2)?,
                    })
                })
                .map_err(text)?;
            for origin in found {
                let origin = origin.map_err(text)?;
                if !origins.contains(&origin) {
                    origins.push(origin);
                }
            }
        }
        Ok(origins)
    }

    /// Every entry, newest first.
    pub fn list(&self) -> Result<Vec<KnownSecret>, String> {
        let _database = self.database.lock();
        let Some(connection) = self.connect(false)? else {
            return Ok(Vec::new());
        };
        let mut entries: BTreeMap<Digest, KnownSecret> = BTreeMap::new();
        let mut read = || -> rusqlite::Result<()> {
            let mut statement = connection.prepare(
                "SELECT s.digest, s.added_at, s.last_seen_at, o.source, o.item, o.field
                 FROM secrets s LEFT JOIN origins o ON o.digest = s.digest",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let digest: Digest = row.get(0)?;
                let entry = entries.entry(digest).or_insert(KnownSecret {
                    id: hex(&digest),
                    origins: Vec::new(),
                    added_at: row.get(1)?,
                    last_seen_at: row.get(2)?,
                });
                if let Some(source) = row.get(3)? {
                    entry.origins.push(Origin {
                        source,
                        item: row.get(4)?,
                        field: row.get(5)?,
                    });
                }
            }
            Ok(())
        };
        read().map_err(|e| e.to_string())?;
        let mut entries: Vec<_> = entries.into_values().collect();
        entries.sort_by(|a, b| b.added_at.cmp(&a.added_at).then(a.id.cmp(&b.id)));
        Ok(entries)
    }

    fn change(
        &self,
        statement: impl FnOnce(&rusqlite::Transaction) -> rusqlite::Result<usize>,
    ) -> Result<usize, String> {
        let _database = self.database.lock();
        let Some(mut connection) = self.connect(false)? else {
            return Ok(0);
        };
        let transaction = connection.transaction().map_err(|e| e.to_string())?;
        let removed = statement(&transaction).map_err(|e| e.to_string())?;
        transaction.commit().map_err(|e| e.to_string())?;
        drop(connection);
        self.reload_locked();
        Ok(removed)
    }

    /// Stop recognising one entry, wherever it came from. That it came from
    /// one of `managers` is still known to [`origins_of`](Self::origins_of):
    /// a client may have a reference to it, and the user wants to be asked.
    pub fn remove(&self, id: &str, managers: &[String]) -> Result<bool, String> {
        let Some(digest) = unhex(id) else {
            return Ok(false);
        };
        self.change(|t| {
            keep_origins(t, managers)?;
            t.execute("DELETE FROM secrets WHERE digest = ?1", [digest])
        })
        .map(|removed| removed > 0)
    }

    /// Forget that secrets came from `source`, or from one item of it. What
    /// has no other origin is no longer recognised. For `managers` see
    /// [`remove`](Self::remove).
    pub fn remove_origin(
        &self,
        source: &str,
        item: Option<&str>,
        managers: &[String],
    ) -> Result<usize, String> {
        self.change(|t| {
            keep_origins(t, managers)?;
            if !managers.iter().any(|manager| manager == source) {
                t.execute(
                    "DELETE FROM unsuitable WHERE source = ?1 AND (?2 IS NULL OR item = ?2)",
                    params![source, item],
                )?;
            }
            t.execute(
                "DELETE FROM origins WHERE source = ?1 AND (?2 IS NULL OR item = ?2)",
                params![source, item],
            )?;
            t.execute(
                "DELETE FROM secrets WHERE digest NOT IN (SELECT digest FROM origins)",
                [],
            )
        })
    }

    /// Forget the items of `source` that are not in `items`.
    pub fn keep_items(&self, source: &str, items: &HashSet<String>) -> Result<usize, String> {
        if matches!(*self.state.read(), State::Empty) {
            return Ok(0);
        }
        let gone: HashSet<_> = self
            .list()?
            .into_iter()
            .flat_map(|entry| entry.origins)
            .filter(|origin| origin.source == source && !items.contains(&origin.item))
            .map(|origin| origin.item)
            .collect();
        let mut removed = 0;
        for item in gone {
            removed += self.remove_origin(source, Some(&item), &[])?;
        }
        Ok(removed)
    }

    /// Remove every entry, and the key they were made with if nothing is left.
    /// For `managers` see [`remove`](Self::remove).
    pub fn clear(&self, managers: &[String]) -> Result<usize, String> {
        let mut left = false;
        let removed = self.change(|t| {
            keep_origins(t, managers)?;
            let sources: Vec<String> = t
                .prepare("SELECT DISTINCT source FROM unsuitable")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for source in sources {
                if managers.contains(&source) {
                    left = true;
                } else {
                    t.execute("DELETE FROM unsuitable WHERE source = ?1", [source])?;
                }
            }
            t.execute("DELETE FROM secrets", [])
        })?;
        let _database = self.database.lock();
        if !left && matches!(*self.state.read(), State::Empty) {
            if let Err(error) = self.storage.delete(SERVICE, ACCOUNT) {
                // The next secret uses the key again; nothing was made with it.
                tracing::warn!("Could not remove the key of the known secrets: {error}");
            }
        }
        Ok(removed)
    }

    /// `text` without known secrets, except those that are `exempt`; `None`
    /// if there are none. Nothing can be put back where they were.
    pub(crate) fn mask(
        &self,
        text: &str,
        exempt: &dyn Fn(&str) -> bool,
    ) -> AppResult<Option<String>> {
        let longest = self.longest();
        if longest == 0 {
            return Ok(None);
        }
        let (masked, _) = crate::encoding::rewrite_mask(text, longest, &mut |source| {
            let mut edits: Vec<crate::encoding::Edit> = Vec::new();
            for range in self.find(source) {
                if exempt(&source[range.clone()]) {
                    continue;
                }
                match edits.last_mut().filter(|last| range.start < last.end) {
                    Some(last) => last.end = last.end.max(range.end),
                    None => edits.push(crate::encoding::Edit {
                        start: range.start,
                        end: range.end,
                        value: crate::redaction::REDACTION_MESSAGE.into(),
                    }),
                }
            }
            Ok(edits)
        })?;
        Ok((masked != text).then_some(masked))
    }

    /// Take known secrets out of every text in `value`.
    pub fn mask_all(
        &self,
        value: &mut serde_json::Value,
        exempt: &dyn Fn(&str) -> bool,
    ) -> AppResult<()> {
        if self.longest() == 0 {
            return Ok(());
        }
        crate::placeholders::mask_strings(value, &|text| self.mask(text, exempt), true)
    }
}

/// What tells whether a key is the one the entries were made with.
fn check_of(connection: &Connection) -> rusqlite::Result<Option<Vec<u8>>> {
    let value = "SELECT value FROM meta WHERE name = 'check'";
    connection.query_row(value, [], |row| row.get(0)).optional()
}

/// Go on with the key of `index`. What was made with another one is of no use.
fn start_with(transaction: &rusqlite::Transaction, index: &Index) -> rusqlite::Result<()> {
    let check = index.check();
    let before = check_of(transaction)?;
    if before.as_deref() == Some(&check) {
        return Ok(());
    }
    if before.is_some() {
        transaction.execute("DELETE FROM secrets", [])?;
        transaction.execute("DELETE FROM unsuitable", [])?;
    }
    let set = "INSERT OR REPLACE INTO meta (name, value) VALUES ('check', ?1)";
    transaction.execute(set, [check])?;
    Ok(())
}

fn keep_origins(t: &rusqlite::Transaction, managers: &[String]) -> rusqlite::Result<()> {
    for manager in managers {
        t.execute(
            "INSERT OR IGNORE INTO unsuitable (digest, source, item, field)
             SELECT digest, source, item, field FROM origins WHERE source = ?1",
            [manager],
        )?;
    }
    Ok(())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn unhex(text: &str) -> Option<Digest> {
    let mut digest = [0u8; 32];
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    for (at, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()?;
    }
    Some(digest)
}

#[cfg(test)]
#[path = "known_tests.rs"]
mod tests;
