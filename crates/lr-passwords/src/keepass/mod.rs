//! KeePass files through `keepassxc-cli`, the official program of KeePassXC.
//!
//! It opens the file anew for every call, which is slow on purpose. So it is
//! asked for everything at once, and again when the file has changed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use parking_lot::Mutex;
use zeroize::Zeroizing;

use crate::program::{create_private, Input, Output, Program};
use crate::{
    Account, Error, Field, FormValues, Item, ItemSummary, Kind, PasswordManager, Result,
    SignInStep, Unlock, VaultSecret, Writes,
};

mod export;

use export::Vault;

const LABEL: &str = "KeePassXC CLI (\"keepassxc-cli\")";
pub(crate) const PROGRAM: &str = "keepassxc-cli";
/// A file can be set to take long to open.
const LIMIT: Duration = Duration::from_secs(120);

pub fn kind() -> Kind {
    Kind {
        id: "keepass",
        name: "KeePass",
        description: "A .kdbx file of KeePassXC, KeePass or another app. It is only read.",
        program: PROGRAM,
        options: vec![
            Field::text("file", "File")
                .placeholder("~/Passwords.kdbx")
                .help("Its path on the machine LocalRouter runs on."),
            Field::text("key_file", "Key file")
                .optional()
                .help("The path of the key file, if the database has one besides the master password."),
            Field::text("program", "Path of \"keepassxc-cli\"")
                .optional()
                .placeholder("Found automatically"),
        ],
        sign_in: Vec::new(),
        app_unlock: None,
        // KeePass and sync programs write to the file at the same time.
        writes: Writes::Nothing,
        deleted: None,
        lock_note: Some("With \"Never\", the master password is kept in the credential store of the system: \"keepassxc-cli\" has nothing else that opens the file again."),
    }
}

/// When the file was written, to see that it changed.
type Stamp = (SystemTime, u64);

#[derive(Clone)]
struct Open {
    password: Zeroizing<String>,
    vault: Arc<Vault>,
    stamp: Stamp,
}

pub struct KeePass {
    program: Program,
    file: PathBuf,
    key_file: Option<PathBuf>,
    /// For the settings `keepassxc-cli` runs with.
    dir: PathBuf,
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
    if !metadata.is_file() {
        let text = format!("{} is not a KeePass database", file.display());
        return Err(Error::Failed(text));
    }
    let written = metadata.modified().map_err(unreadable)?;
    Ok((written, metadata.len()))
}

fn problem(output: &Output) -> Error {
    if output.stderr.contains("Invalid credentials") {
        return Error::WrongPassword;
    }
    let mut lines = output.stderr.lines().map(str::trim);
    let line = lines.find(|line| !line.is_empty() && !line.starts_with("Enter password"));
    let line = line.unwrap_or("The program failed without saying why");
    let line: String = line.chars().take(300).collect();
    Error::Failed(format!("\"keepassxc-cli\": {line}"))
}

impl KeePass {
    pub fn new(options: &BTreeMap<String, String>, own_dir: PathBuf) -> Self {
        let option = |key: &str| {
            let text = options.get(key).map(|text| text.trim());
            text.filter(|text| !text.is_empty()).map(path)
        };
        Self {
            program: Program::new(LABEL, PROGRAM, options.get("program").cloned()),
            file: option("file").unwrap_or_default(),
            key_file: option("key_file"),
            dir: own_dir,
            open: Mutex::default(),
        }
    }

    /// Settings of its own. What it says is otherwise in the language chosen
    /// in the app, and only that tells a wrong password from other failures.
    fn settings(&self) -> Result<PathBuf> {
        let file = self.dir.join("keepassxc.ini");
        create_private(&self.dir)?;
        std::fs::write(&file, "[GUI]\nLanguage=en\n")
            .map_err(|e| Error::Failed(format!("{}: {e}", file.display())))?;
        Ok(file)
    }

    async fn open_with(&self, password: Zeroizing<String>) -> Result<Open> {
        // It is read as one line.
        if password.contains(['\n', '\r']) {
            return Err(Error::WrongPassword);
        }
        let stamp = stamp(&self.file)?;
        let settings = self.settings()?;
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let (file, key_file) = (text(&self.file), self.key_file.as_deref().map(text));
        let mut args = vec!["export", "--format", "xml"];
        if let Some(key_file) = &key_file {
            args.extend(["--key-file", key_file]);
        }
        args.extend(["--", &file]);
        let answer = Zeroizing::new(format!("{}\n", password.as_str()));
        let input = Input {
            args: &args,
            env: vec![
                ("KPXC_CONFIG", Zeroizing::new(text(&settings))),
                (
                    "KPXC_CONFIG_LOCAL",
                    Zeroizing::new(text(&self.dir.join("keepassxc-local.ini"))),
                ),
            ],
            unset: &[],
            stdin: Some(&answer),
        };
        let output = self.program.run(input, LIMIT).await?;
        if !output.success {
            return Err(problem(&output));
        }
        let read = move || Vault::read(&output.stdout);
        let vault = tokio::task::spawn_blocking(read)
            .await
            .unwrap_or_else(|e| Err(Error::Failed(e.to_string())))?;
        Ok(Open {
            password,
            vault: Arc::new(vault),
            stamp,
        })
    }

    /// What is in the file, asked for again if it was written.
    async fn vault(&self) -> Result<Arc<Vault>> {
        let open = self.open.lock().clone().ok_or(Error::Locked)?;
        if stamp(&self.file).is_ok_and(|stamp| stamp == open.stamp) {
            return Ok(open.vault);
        }
        match self.open_with(open.password).await {
            Ok(new) => {
                let vault = new.vault.clone();
                // Unless it was locked meanwhile.
                let mut current = self.open.lock();
                if current.is_none() {
                    return Err(Error::Locked);
                }
                *current = Some(new);
                Ok(vault)
            }
            Err(Error::WrongPassword) => {
                *self.open.lock() = None;
                Err(Error::Locked)
            }
            Err(error) => {
                // It may be written right now. What was read is still right.
                tracing::warn!("The KeePass file changed, but could not be read: {error}");
                Ok(open.vault)
            }
        }
    }
}

#[async_trait]
impl PasswordManager for KeePass {
    async fn account(&self) -> Result<Account> {
        self.program.find().await?;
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
        open.as_ref().map(|open| open.password.clone())
    }

    async fn resume(&self, session: Zeroizing<String>) -> Result<()> {
        self.unlock(Unlock::Password(session)).await
    }

    async fn sign_in(&self, _form: &str, _values: FormValues) -> Result<SignInStep> {
        Err(Error::Failed("A KeePass file has no account".into()))
    }

    async fn sign_out(&self) -> Result<()> {
        self.lock().await
    }

    async fn items(&self) -> Result<Vec<ItemSummary>> {
        Ok(self.vault().await?.summaries())
    }

    async fn item(&self, id: &str) -> Result<Item> {
        let item = self.vault().await?.item(id);
        item.ok_or_else(|| Error::NotFound("There is no such item".into()))
    }

    async fn secrets(&self) -> Result<Vec<VaultSecret>> {
        Ok(crate::model::all_secrets(self.vault().await?.items()))
    }

    fn is_unlocked(&self) -> bool {
        self.open.lock().is_some()
    }
}

#[cfg(all(test, unix))]
mod tests;
