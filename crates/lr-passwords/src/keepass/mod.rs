//! KeePass and KeePassXC: LocalRouter reads the `.kdbx` file itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use ::keepass::db::{fields, Database, EntryRef, GroupRef};
use ::keepass::error::{DatabaseKeyError, DatabaseOpenError};
use ::keepass::{DatabaseKey, PasswordComponent};
use async_trait::async_trait;
use parking_lot::Mutex;
use zeroize::Zeroizing;

use crate::model::clean_url;
use crate::{
    Account, Error, Field, FormValues, Item, ItemKind, ItemSummary, Kind, PasswordManager, Result,
    SignInStep, Unlock, VaultSecret, Writes,
};

/// No database of passwords is that large.
const MAX_FILE: u64 = 512 * 1024 * 1024;

pub fn kind() -> Kind {
    Kind {
        id: "keepass",
        name: "KeePass",
        description: "A .kdbx file of KeePass, KeePassXC or another app. It is only read.",
        program: None,
        install: "",
        install_url: "",
        options: vec![
            Field::text("file", "File")
                .placeholder("~/Passwords.kdbx")
                .help("Its path on the machine LocalRouter runs on."),
            Field::text("key_file", "Key file")
                .optional()
                .help("The path of the key file, if the database has one besides the master password."),
        ],
        sign_in: Vec::new(),
        app_unlock: None,
        // KeePass and sync programs write to the file at the same time.
        writes: Writes::Nothing,
        lock_note: Some("With \"Never\", a hash of the master password is kept in the credential store of the system. It is enough to open the file."),
    }
}

/// When the file was written, to see that it changed.
type Stamp = (SystemTime, u64);

#[derive(Clone)]
struct Open {
    /// The hash KeePass makes of the master password.
    password: Arc<Zeroizing<[u8; 32]>>,
    database: Arc<Database>,
    stamp: Stamp,
}

pub struct KeePass {
    file: PathBuf,
    key_file: Option<PathBuf>,
    open: Mutex<Option<Open>>,
}

fn path(text: &str) -> PathBuf {
    let home = text.strip_prefix("~/").and_then(|rest| {
        let home = dirs::home_dir()?;
        Some(home.join(rest))
    });
    home.unwrap_or_else(|| text.into())
}

fn stamp(file: &Path) -> Result<Stamp> {
    let unreadable = |e: std::io::Error| Error::Failed(format!("{}: {e}", file.display()));
    let metadata = std::fs::metadata(file).map_err(unreadable)?;
    if !metadata.is_file() || metadata.len() > MAX_FILE {
        let text = format!("{} is not a KeePass database", file.display());
        return Err(Error::Failed(text));
    }
    let written = metadata.modified().map_err(unreadable)?;
    Ok((written, metadata.len()))
}

fn read(file: &Path, key_file: Option<&Path>, password: &[u8; 32]) -> Result<(Database, Stamp)> {
    let stamp = stamp(file)?;
    let unreadable =
        |path: &Path, e: std::io::Error| Error::Failed(format!("{}: {e}", path.display()));
    let bytes = std::fs::read(file).map_err(|e| unreadable(file, e))?;
    let password = PasswordComponent::from_bytes(*password);
    let mut key = DatabaseKey::new().with_password_component(password);
    if let Some(path) = key_file {
        let mut file = std::fs::File::open(path).map_err(|e| unreadable(path, e))?;
        key = key
            .with_keyfile(&mut file)
            .map_err(|e| unreadable(path, e))?;
    }
    match Database::parse(&bytes, key) {
        Ok(database) => Ok((database, stamp)),
        Err(DatabaseOpenError::Key(DatabaseKeyError::IncorrectKey)) => Err(Error::WrongPassword),
        Err(error) => Err(Error::Failed(format!("{}: {error}", file.display()))),
    }
}

impl KeePass {
    pub fn new(options: &BTreeMap<String, String>) -> Self {
        let option = |key: &str| {
            let text = options.get(key).map(|text| text.trim());
            text.filter(|text| !text.is_empty()).map(path)
        };
        Self {
            file: option("file").unwrap_or_default(),
            key_file: option("key_file"),
            open: Mutex::default(),
        }
    }

    async fn open_with(&self, password: Arc<Zeroizing<[u8; 32]>>) -> Result<Open> {
        let (file, key_file) = (self.file.clone(), self.key_file.clone());
        let work = move || {
            let (database, stamp) = read(&file, key_file.as_deref(), &password)?;
            Ok(Open {
                password,
                database: Arc::new(database),
                stamp,
            })
        };
        // Deriving the key takes a second on purpose.
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|e| Err(Error::Failed(e.to_string())))
    }

    /// The open database, read again if the file was written.
    async fn database(&self) -> Result<Arc<Database>> {
        let open = self.open.lock().clone().ok_or(Error::Locked)?;
        if stamp(&self.file).is_ok_and(|stamp| stamp == open.stamp) {
            return Ok(open.database);
        }
        match self.open_with(open.password).await {
            Ok(new) => {
                let database = new.database.clone();
                // Unless it was locked meanwhile.
                let mut current = self.open.lock();
                if current.is_none() {
                    return Err(Error::Locked);
                }
                *current = Some(new);
                Ok(database)
            }
            Err(Error::WrongPassword) => {
                *self.open.lock() = None;
                Err(Error::Locked)
            }
            Err(error) => {
                // It may be written right now. What was read is still right.
                tracing::warn!("The KeePass file changed, but could not be read: {error}");
                Ok(open.database)
            }
        }
    }
}

/// Names of the groups it is in, without the one all are in.
fn folder(entry: &EntryRef<'_>) -> Option<String> {
    let mut names = Vec::new();
    let mut group = Some(entry.parent().id());
    while let Some(current) = group.and_then(|id| entry.database().group(id)) {
        let parent = current.parent().map(|parent| parent.id());
        if parent.is_some() {
            names.push(current.name.clone());
        }
        group = parent;
    }
    names.reverse();
    (!names.is_empty()).then(|| names.join("/"))
}

fn is_deleted(entry: &EntryRef<'_>) -> bool {
    let Some(bin) = entry.database().recycle_bin().map(|bin| bin.id()) else {
        return false;
    };
    let mut group = Some(entry.parent().id());
    while let Some(id) = group {
        if id == bin {
            return true;
        }
        let parent = |group: GroupRef<'_>| group.parent().map(|parent| parent.id());
        group = entry.database().group(id).and_then(parent);
    }
    false
}

fn entries(database: &Database) -> impl Iterator<Item = EntryRef<'_>> {
    database
        .iter_all_entries()
        .filter(|entry| !is_deleted(entry))
}

/// The value of a field, and whether it is a secret of another entry. A whole
/// value may refer to one, as in `{REF:P@I:46C9B1FFBD4ABC4BBB260C6190BAD20C}`.
fn value(entry: &EntryRef<'_>, name: &str) -> Option<(String, bool)> {
    let mut text = entry.get(name)?.to_string();
    let mut secret = false;
    // One may refer to the next, and the last to the first.
    for _ in 0..5 {
        let Some((next, hidden)) = referred(entry.database(), &text) else {
            break;
        };
        text = next;
        secret |= hidden;
    }
    Some((text, secret))
}

/// What everybody may see. A reference to a secret stays one.
fn public(entry: &EntryRef<'_>, name: &str) -> Option<String> {
    let text = match value(entry, name)? {
        (_, true) => entry.get(name)?.to_string(),
        (text, false) => text,
    };
    (!text.trim().is_empty()).then_some(text)
}

fn referred(database: &Database, text: &str) -> Option<(String, bool)> {
    let inner = text.trim().strip_prefix("{REF:")?.strip_suffix('}')?;
    let (field, id) = inner.split_once("@I:")?;
    let field = match field {
        "T" => fields::TITLE,
        "U" => fields::USERNAME,
        "P" => fields::PASSWORD,
        "A" => fields::URL,
        "N" => fields::NOTES,
        _ => return None,
    };
    let entry = entries(database).find(|entry| {
        let own = entry.id().uuid().simple().to_string();
        own.eq_ignore_ascii_case(id)
    })?;
    let content = entry.fields.get(field)?;
    let hidden = content.is_protected() || field == fields::PASSWORD || field == fields::NOTES;
    Some((entry.get(field)?.to_string(), hidden))
}

fn summary(entry: &EntryRef<'_>) -> ItemSummary {
    let text = |name: &str| public(entry, name);
    let has_login = [fields::USERNAME, fields::PASSWORD, fields::URL]
        .into_iter()
        .any(|name| text(name).is_some());
    ItemSummary {
        id: entry.id().to_string(),
        name: text(fields::TITLE).unwrap_or_default(),
        kind: if has_login || text(fields::NOTES).is_none() {
            ItemKind::Login
        } else {
            ItemKind::Note
        },
        username: text(fields::USERNAME),
        urls: text(fields::URL)
            .and_then(|url| clean_url(&url))
            .into_iter()
            .collect(),
        folder: folder(entry),
    }
}

/// Where the seed of one-time codes is, in the order of preference: of
/// KeePassXC, KeePass itself, and its plugins.
const SEEDS: [&str; 4] = [
    fields::OTP,
    "TimeOtp-Secret-Base32",
    "TOTP Seed",
    "TimeOtp-Secret",
];

fn item(entry: &EntryRef<'_>) -> Item {
    let mut item = Item::new(summary(entry));
    let content = |name: &str| value(entry, name).map(|(text, _)| text);
    match value(entry, fields::USERNAME) {
        Some((secret, true)) => item.secret("username", Some(&secret)),
        _ => item.text("username", item.summary.username.clone().as_deref()),
    }
    item.secret("password", content(fields::PASSWORD).as_deref());
    item.secret("notes", content(fields::NOTES).as_deref());
    for name in SEEDS {
        let seed = entry.get(name);
        // The plain one is text, not base32.
        if item.totp.is_none() && name != "TimeOtp-Secret" {
            item.set_totp(seed);
        } else {
            item.secret(name, seed);
        }
    }
    let mut others: Vec<_> = entry
        .fields
        .iter()
        .filter(|(name, _)| {
            let known = fields::KNOWN_FIELDS.contains(&name.as_str());
            !known && !SEEDS.contains(&name.as_str())
        })
        .collect();
    others.sort_by_key(|(name, _)| name.as_str());
    for (name, field) in others {
        let Some((content, secret)) = value(entry, name) else {
            continue;
        };
        let hidden = secret || field.is_protected() || name.starts_with("KPEX_PASSKEY");
        item.custom(name, Some(&content), hidden);
    }
    let password = entry.get(fields::PASSWORD);
    let history = entry.history.as_ref().map(|history| history.get_entries());
    let mut earlier: Vec<_> = history
        .into_iter()
        .flatten()
        .filter_map(|old| old.get(fields::PASSWORD))
        .filter(|old| Some(*old) != password)
        .collect();
    earlier.sort_unstable();
    earlier.dedup();
    for old in earlier {
        item.secret("earlier password", Some(old));
    }
    item.attachments = entry
        .attachments_named()
        .map(|(name, _)| name.to_string())
        .collect();
    item
}

#[async_trait]
impl PasswordManager for KeePass {
    async fn account(&self) -> Result<Account> {
        stamp(&self.file)?;
        Ok(Account {
            name: Some(self.file.display().to_string()),
            server: None,
        })
    }

    fn asks_for(&self) -> Option<&'static str> {
        Some("Master password")
    }

    async fn unlock(&self, how: Unlock) -> Result<()> {
        let Unlock::Password(password) = how else {
            return Err(Error::Failed(
                "A KeePass file needs its master password".into(),
            ));
        };
        let component = PasswordComponent::from_password(&password);
        let password = Arc::new(Zeroizing::new(*component.as_bytes()));
        let open = self.open_with(password).await?;
        *self.open.lock() = Some(open);
        Ok(())
    }

    async fn lock(&self) -> Result<()> {
        *self.open.lock() = None;
        Ok(())
    }

    fn session(&self) -> Option<Zeroizing<String>> {
        let open = self.open.lock();
        let password = &open.as_ref()?.password;
        let hex = password.iter().map(|byte| format!("{byte:02x}"));
        Some(Zeroizing::new(hex.collect()))
    }

    async fn resume(&self, session: Zeroizing<String>) -> Result<()> {
        let mut password = Zeroizing::new([0u8; 32]);
        if session.len() != 64 || !session.is_ascii() {
            return Err(Error::Locked);
        }
        for (at, byte) in password.iter_mut().enumerate() {
            let hex = &session[at * 2..at * 2 + 2];
            *byte = u8::from_str_radix(hex, 16).map_err(|_| Error::Locked)?;
        }
        let open = self.open_with(Arc::new(password)).await?;
        *self.open.lock() = Some(open);
        Ok(())
    }

    async fn sign_in(&self, _form: &str, _values: FormValues) -> Result<SignInStep> {
        Err(Error::Failed("A KeePass file has no account".into()))
    }

    async fn sign_out(&self) -> Result<()> {
        self.lock().await
    }

    async fn items(&self) -> Result<Vec<ItemSummary>> {
        let database = self.database().await?;
        Ok(entries(&database).map(|entry| summary(&entry)).collect())
    }

    async fn item(&self, id: &str) -> Result<Item> {
        let database = self.database().await?;
        let entry = entries(&database).find(|entry| entry.id().to_string() == id);
        entry
            .map(|entry| item(&entry))
            .ok_or_else(|| Error::NotFound("There is no such item".into()))
    }

    async fn secrets(&self) -> Result<Vec<VaultSecret>> {
        let database = self.database().await?;
        let mut secrets = Vec::new();
        for item in entries(&database).map(|entry| item(&entry)) {
            let id = &item.summary.id;
            let of = |(name, secret): (&str, &crate::SecretField)| {
                (id.clone(), name.to_string(), secret.clone())
            };
            secrets.extend(item.secrets().map(of));
        }
        Ok(secrets)
    }

    fn is_unlocked(&self) -> bool {
        self.open.lock().is_some()
    }
}

#[cfg(test)]
mod tests;
