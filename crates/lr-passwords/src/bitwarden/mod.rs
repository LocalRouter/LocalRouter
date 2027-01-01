//! Bitwarden, also self-hosted and Vaultwarden, through its official program
//! `bw`. Newer versions of it also unlock through the Bitwarden app.

mod items;
mod sign_in;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use parking_lot::Mutex;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::program::{create_private, Input, Output, Program};
use crate::{
    Account, Draft, Error, Field, FormValues, Item, ItemKind, ItemSummary, Kind, PasswordManager,
    Result, SignInStep, Unlock, VaultSecret, Writes,
};

const LABEL: &str = "The Bitwarden program \"bw\"";
/// `bw` is a Node program, and some commands ask the server.
const LIMIT: Duration = Duration::from_secs(60);
/// For the fingerprint prompt of the app.
const APP_LIMIT: Duration = Duration::from_secs(90);
/// `bw` only knows what it has fetched from the server.
const SYNC_AFTER: Duration = Duration::from_secs(5 * 60);

const SHARED_LOGIN: &str = "shared";
const OWN_LOGIN: &str = "own";

pub fn kind() -> Kind {
    Kind {
        id: "bitwarden",
        name: "Bitwarden",
        description: "Bitwarden, self-hosted Bitwarden and Vaultwarden.",
        program: "bw",
        options: vec![
            Field::text("login", "Sign-in")
                .optional()
                .choices(&[
                    (SHARED_LOGIN, "The one \"bw\" has in the terminal"),
                    (OWN_LOGIN, "One of its own"),
                ])
                .help("With a sign-in of its own, a second account can be connected, and locking here does not lock \"bw\" in the terminal."),
            Field::text("program", "Path of \"bw\"")
                .optional()
                .placeholder("Found automatically"),
        ],
        sign_in: sign_in::forms(),
        app_unlock: Some(if cfg!(target_os = "macos") {
            "Touch ID"
        } else if cfg!(windows) {
            "Windows Hello"
        } else {
            "the Bitwarden app"
        }),
        writes: Writes::Everything,
        deleted: Some("It stays in the trash of Bitwarden for 30 days."),
        lock_note: None,
    }
}

pub struct Bitwarden {
    program: Program,
    /// Where `bw` keeps the sign-in, if it is not the usual place.
    data_dir: Option<PathBuf>,
    session: Mutex<Option<Zeroizing<String>>>,
    signing_in: Arc<tokio::sync::Mutex<Option<sign_in::Running>>>,
    synced: Mutex<Option<Instant>>,
}

impl Bitwarden {
    pub fn new(options: &BTreeMap<String, String>, own_dir: PathBuf) -> Self {
        let own = options.get("login").is_some_and(|login| login == OWN_LOGIN);
        Self {
            program: Program::new(LABEL, "bw", options.get("program").cloned()),
            data_dir: own.then_some(own_dir),
            session: Mutex::new(None),
            signing_in: Arc::default(),
            synced: Mutex::new(None),
        }
    }

    fn env(&self) -> Result<Vec<(&'static str, Zeroizing<String>)>> {
        let mut env = Vec::new();
        if let Some(dir) = &self.data_dir {
            create_private(dir)?;
            let dir = dir.to_string_lossy().into_owned();
            env.push(("BITWARDENCLI_APPDATA_DIR", Zeroizing::new(dir)));
        }
        if let Some(session) = self.session.lock().clone() {
            env.push(("BW_SESSION", session));
        }
        Ok(env)
    }

    /// Run `bw`, which answers in JSON.
    async fn bw(&self, args: &[&str]) -> Result<Value> {
        self.bw_with(args, None).await
    }

    /// Run `bw` with an item for its input.
    async fn bw_with(&self, args: &[&str], item: Option<Value>) -> Result<Value> {
        let text = item.map(|item| Zeroizing::new(item.to_string()));
        let encoded = text.map(|text| Zeroizing::new(BASE64.encode(text.as_bytes())));
        let mut args = args.to_vec();
        args.extend(["--response", "--nointeraction"]);
        let input = Input {
            args: &args,
            env: self.env()?,
            unset: &[],
            stdin: encoded.as_ref().map(|encoded| encoded.as_str()),
        };
        answer(&self.program.run(input, LIMIT).await?)
    }

    async fn status(&self) -> Result<Value> {
        let mut answer = self.bw(&["status"]).await?;
        Ok(answer["template"].take())
    }

    /// A session key, as `bw login` and `bw unlock` give it.
    fn open(&self, answer: &Value) -> Result<()> {
        let session = answer["raw"]
            .as_str()
            .filter(|raw| !raw.trim().is_empty())
            .ok_or_else(|| Error::Failed("\"bw\" did not give a session key".into()))?;
        *self.session.lock() = Some(Zeroizing::new(session.trim().to_string()));
        Ok(())
    }

    async fn unlock_with_app(&self) -> Result<()> {
        // Without a password, `bw` asks the app, and then for the password.
        // It only asks the app if it may ask the user.
        let input = Input {
            args: &["unlock", "--response"],
            env: self.env()?,
            unset: &[],
            stdin: None,
        };
        let output = self.program.run(input, APP_LIMIT).await?;
        match answer(&output) {
            Ok(answer) => self.open(&answer),
            Err(error @ Error::SignedOut) => Err(error),
            Err(_) => Err(Error::Failed(
                "The Bitwarden app did not unlock it. The app must be open, signed in to this account, and have \"Unlock with Touch ID\" (or Windows Hello) and \"Allow browser integration\" turned on".into(),
            )),
        }
    }

    async fn sync(&self) {
        let due = {
            let mut synced = self.synced.lock();
            let due = synced.is_none_or(|at| at.elapsed() >= SYNC_AFTER);
            if due {
                *synced = Some(Instant::now());
            }
            due
        };
        if due {
            // What it has is better than nothing.
            if let Err(error) = self.bw(&["sync"]).await {
                tracing::warn!("Bitwarden could not sync: {error}");
            }
        }
    }

    async fn all_items(&self) -> Result<Vec<Value>> {
        match self.bw(&["list", "items"]).await?["data"].take() {
            Value::Array(items) => Ok(items),
            _ => Err(Error::Failed(
                "\"bw\" gave an answer of another form".into(),
            )),
        }
    }

    async fn folders(&self) -> BTreeMap<String, String> {
        let answer = self.bw(&["list", "folders"]).await.unwrap_or_default();
        answer["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|folder| {
                let text = |key: &str| Some(folder[key].as_str()?.to_string());
                Some((text("id")?, text("name")?))
            })
            .collect()
    }
}

/// `bw get` also takes search words, and options.
fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err(Error::NotFound("There is no such item".into()));
    }
    Ok(())
}

/// The `data` of an answer, or the error it reports.
fn answer(output: &Output) -> Result<Value> {
    let mut answer: Value = serde_json::from_str(output.stdout.trim())
        .map_err(|_| Error::Failed(format!("\"bw\": {}", output.problem())))?;
    if answer["success"] == true {
        return Ok(answer["data"].take());
    }
    let message = answer["message"].as_str().unwrap_or_default();
    let lower = message.to_lowercase();
    Err(
        if lower.contains("not logged in") || lower.contains("no active account") {
            Error::SignedOut
        } else if lower.contains("vault is locked") {
            Error::Locked
        } else if lower.contains("invalid master password")
            || lower.contains("username or password is incorrect")
        {
            Error::WrongPassword
        } else if lower.starts_with("not found") {
            Error::NotFound("There is no such item".into())
        } else {
            let message: String = message
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(300)
                .collect();
            Error::Failed(format!("\"bw\": {message}"))
        },
    )
}

#[async_trait]
impl PasswordManager for Bitwarden {
    async fn account(&self) -> Result<Account> {
        let status = self.status().await?;
        if status["status"] == "unauthenticated" {
            return Err(Error::SignedOut);
        }
        Ok(Account {
            name: status["userEmail"].as_str().map(Into::into),
            server: Some(
                status["serverUrl"]
                    .as_str()
                    .unwrap_or("https://bitwarden.com")
                    .into(),
            ),
        })
    }

    fn unlocks_with_app(&self) -> bool {
        true
    }

    async fn unlock(&self, how: Unlock) -> Result<()> {
        let password = match how {
            Unlock::App => return self.unlock_with_app().await,
            Unlock::Password(password) => password,
        };
        const PASSWORD: &str = "LOCALROUTER_BW_PASSWORD";
        let mut env = self.env()?;
        env.push((PASSWORD, password));
        let input = Input {
            args: &[
                "unlock",
                "--passwordenv",
                PASSWORD,
                "--response",
                "--nointeraction",
            ],
            env,
            unset: &[],
            stdin: None,
        };
        let output = self.program.run(input, LIMIT).await?;
        let opened = answer(&output).map_err(|error| match error {
            // What recent versions say about a wrong password.
            Error::Failed(text) if text.contains("decryption operation failed") => {
                Error::WrongPassword
            }
            error => error,
        });
        self.open(&opened?)
    }

    async fn lock(&self) -> Result<()> {
        *self.session.lock() = None;
        // Ends the session for whoever has its key.
        match self.bw(&["lock"]).await {
            Ok(_) | Err(Error::SignedOut) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn session(&self) -> Option<Zeroizing<String>> {
        self.session.lock().clone()
    }

    async fn resume(&self, session: Zeroizing<String>) -> Result<()> {
        *self.session.lock() = Some(session);
        let status = self.status().await;
        if matches!(&status, Ok(status) if status["status"] == "unlocked") {
            return Ok(());
        }
        *self.session.lock() = None;
        Err(status.err().unwrap_or(Error::Locked))
    }

    async fn sign_in(&self, form: &str, values: FormValues) -> Result<SignInStep> {
        self.sign_in_step(form, values).await
    }

    async fn cancel_sign_in(&self) {
        *self.signing_in.lock().await = None;
    }

    async fn sign_out(&self) -> Result<()> {
        *self.session.lock() = None;
        *self.synced.lock() = None;
        match self.bw(&["logout"]).await {
            Ok(_) | Err(Error::SignedOut) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn items(&self) -> Result<Vec<ItemSummary>> {
        self.sync().await;
        let (items, folders) = tokio::join!(self.all_items(), self.folders());
        Ok(items?
            .iter()
            .map(|item| items::summary(item, &folders))
            .collect())
    }

    async fn item(&self, id: &str) -> Result<Item> {
        check_id(id)?;
        let (item, folders) = tokio::join!(
            async { self.bw(&["get", "item", id]).await },
            self.folders()
        );
        Ok(items::item(&item?, &folders))
    }

    async fn create(&self, kind: ItemKind, draft: &Draft) -> Result<String> {
        let item = items::with_draft(items::empty(kind), draft);
        let created = self.bw_with(&["create", "item"], Some(item)).await?;
        created["id"]
            .as_str()
            .map(Into::into)
            .ok_or_else(|| Error::Failed("\"bw\" did not give the id of the new item".into()))
    }

    async fn update(&self, id: &str, draft: &Draft) -> Result<()> {
        check_id(id)?;
        // What another device changed meanwhile must not be undone.
        self.bw(&["sync"]).await?;
        *self.synced.lock() = Some(Instant::now());
        let item = self.bw(&["get", "item", id]).await?;
        let item = items::with_draft(item, draft);
        self.bw_with(&["edit", "item", id], Some(item)).await?;
        Ok(())
    }

    async fn delete(&self, id: &str) -> Result<()> {
        check_id(id)?;
        // Without `--permanent`, it goes to the trash.
        self.bw(&["delete", "item", id]).await?;
        Ok(())
    }

    async fn secrets(&self) -> Result<Vec<VaultSecret>> {
        let none = BTreeMap::new();
        let items = self.all_items().await?;
        let items = items.iter().map(|item| items::item(item, &none));
        Ok(crate::model::all_secrets(items))
    }

    fn is_unlocked(&self) -> bool {
        self.session.lock().is_some()
    }
}

#[cfg(all(test, unix))]
mod tests;
