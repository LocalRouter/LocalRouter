//! Proton Pass through `pass-cli`, its official program.
//!
//! `pass-cli` encrypts its session with a key it usually leaves on the
//! machine. Here the key comes from a passcode the user chooses, and only
//! LocalRouter has it, while the vault is unlocked. The sign-in is one of its
//! own, apart from the one `pass-cli` may have in the terminal.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::program::{create_private, take, Input, Output, Program};
use crate::{
    stored, Account, Draft, Error, Field, Form, FormValues, Item, ItemKind, ItemSummary, Kind,
    PasswordManager, Result, SignInStep, Unlock, VaultSecret, Writes,
};

mod items;

const LABEL: &str = "Proton Pass CLI (\"pass-cli\")";
/// Options of a connection.
const ACCOUNT_LOGIN: &str = "account";
const TOKEN_LOGIN: &str = "token";
const LIMIT: Duration = Duration::from_secs(60);
/// Every item with its content.
const ALL_LIMIT: Duration = Duration::from_secs(5 * 60);
/// How long one "Continue" waits for the browser.
const BROWSER_LIMIT: Duration = Duration::from_secs(90);
const BROWSER: &str = "browser";
const WAIT: &str = "wait";
const SHORTEST: usize = 8;
const ROUNDS: u32 = 600_000;

pub fn kind() -> Kind {
    Kind {
        id: "protonpass",
        name: "Proton Pass",
        description: "With a sign-in of its own in the browser, or a personal access token.",
        program: "pass-cli",
        options: vec![
            Field::text("login", "Sign-in")
                .optional()
                .choices(&[
                    (ACCOUNT_LOGIN, "In the browser"),
                    (TOKEN_LOGIN, "A personal access token"),
                ])
                .help("A token reads only the vaults it was given. It is asked for when it is unlocked."),
            Field::text("program", "Path of \"pass-cli\"")
                .optional()
                .placeholder("Found automatically"),
        ],
        sign_in: vec![Form {
            id: BROWSER,
            title: "Sign in with the browser".into(),
            description: "Choose a passcode. It unlocks Proton Pass in LocalRouter from then on, and encrypts the sign-in on this machine. Proton does not know it: if you forget it, sign out and in again.".into(),
            fields: vec![
                Field::secret("passcode", "New passcode").help("At least 8 characters."),
                Field::secret("extra_password", "Extra password of Proton Pass")
                    .optional()
                    .help("Only if you set one in Proton Pass."),
            ],
            url: None,
        }],
        app_unlock: None,
        // For changes, `pass-cli` takes values only as arguments, which other
        // programs can read.
        writes: Writes::NewItems,
        deleted: Some("It is gone for good."),
        lock_note: Some("It is unlocked with the passcode you chose when you signed in, or with the access token. With \"Never\", the key made of the passcode, or the token, is kept in the credential store of the system."),
    }
}

/// What is stored about a sign-in with the browser.
#[derive(Serialize, Deserialize)]
struct Stored {
    email: String,
    salt: String,
    /// Tells a wrong passcode before `pass-cli` gets it, which would sign out.
    check: String,
}

struct SigningIn {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
    readers: Vec<JoinHandle<()>>,
    url: String,
    key: Zeroizing<String>,
    salt: String,
}

pub struct ProtonPass {
    program: Program,
    dir: PathBuf,
    by_token: bool,
    /// The key of the session.
    key: Mutex<Option<Zeroizing<String>>>,
    token: Mutex<Option<Zeroizing<String>>>,
    /// How often it was locked.
    locked: AtomicU64,
    signing_in: tokio::sync::Mutex<Option<SigningIn>>,
    /// Two at once could both renew the session, and one of them lose it.
    running: tokio::sync::Mutex<()>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random() -> Result<String> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .map_err(|_| Error::Failed("The system gave no random numbers".into()))?;
    Ok(hex(bytes.as_ref()))
}

async fn key_of(passcode: &Zeroizing<String>, salt: &str) -> Result<Zeroizing<String>> {
    let (passcode, salt) = (passcode.clone(), salt.to_string());
    let derive = move || {
        let mut key = Zeroizing::new([0u8; 32]);
        ring::pbkdf2::derive(
            ring::pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(ROUNDS).expect("not zero"),
            salt.as_bytes(),
            passcode.as_bytes(),
            key.as_mut(),
        );
        Zeroizing::new(hex(key.as_ref()))
    };
    let key = tokio::task::spawn_blocking(derive).await;
    key.map_err(|e| Error::Failed(e.to_string()))
}

fn check_of(key: &str) -> String {
    hex(&Sha256::digest(format!("LocalRouter {key}")))
}

fn collect(
    mut from: impl AsyncRead + Unpin + Send + 'static,
) -> (Arc<Mutex<String>>, JoinHandle<()>) {
    let shown = Arc::new(Mutex::new(String::new()));
    let all = shown.clone();
    let reader = tokio::spawn(async move {
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read @ 1..) = from.read(&mut buffer).await {
            bytes.extend_from_slice(&buffer[..read]);
            *all.lock() = String::from_utf8_lossy(&bytes).into_owned();
        }
    });
    (shown, reader)
}

impl SigningIn {
    /// Its end, if that comes in time.
    async fn end(&mut self, limit: Duration) -> Result<Option<Output>> {
        let Ok(ended) = tokio::time::timeout(limit, self.child.wait()).await else {
            return Ok(None);
        };
        let ended = ended.map_err(|e| Error::Failed(e.to_string()))?;
        for reader in self.readers.drain(..) {
            let _ = reader.await;
        }
        Ok(Some(Output {
            success: ended.success(),
            stdout: Zeroizing::new(self.stdout.lock().clone()),
            stderr: Zeroizing::new(self.stderr.lock().clone()),
        }))
    }

    fn shown_url(&self) -> Option<String> {
        let shown = self.stdout.lock();
        let mut lines = shown
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'));
        let url = lines.find(|line| line.starts_with("https://"))?;
        Some(url.trim().to_string())
    }

    fn form(&self, description: &str) -> SignInStep {
        SignInStep::Form(Form {
            id: WAIT,
            title: "Sign in to Proton".into(),
            description: description.into(),
            fields: Vec::new(),
            url: Some(self.url.clone()),
        })
    }
}

impl ProtonPass {
    pub fn new(options: &BTreeMap<String, String>, own_dir: PathBuf) -> Self {
        Self {
            program: Program::new(LABEL, "pass-cli", options.get("program").cloned()),
            by_token: options.get("login").map(String::as_str) == Some(TOKEN_LOGIN),
            dir: own_dir,
            key: Mutex::default(),
            token: Mutex::default(),
            locked: AtomicU64::new(0),
            signing_in: Default::default(),
            running: Default::default(),
        }
    }

    fn input<'a>(
        &self,
        args: &'a [&'a str],
        key: &str,
        more: Option<(&'static str, Zeroizing<String>)>,
    ) -> Result<Input<'a>> {
        create_private(&self.dir)?;
        let text = |text: &str| Zeroizing::new(text.to_string());
        let mut env = vec![
            ("PROTON_PASS_SESSION_DIR", text(&self.dir.to_string_lossy())),
            ("PROTON_PASS_KEY_PROVIDER", text("env")),
            ("PROTON_PASS_ENCRYPTION_KEY", text(key)),
            ("PROTON_PASS_DISABLE_TELEMETRY", text("1")),
            ("PROTON_PASS_NO_UPDATE_CHECK", text("1")),
            // Shown in the log of the account if the token is one for agents.
            (
                "PROTON_PASS_AGENT_REASON",
                text("Requested through LocalRouter"),
            ),
        ];
        env.extend(more);
        Ok(Input {
            args,
            env,
            // Each of them counts when it is empty, too.
            unset: &[
                "PROTON_PASS_PERSONAL_ACCESS_TOKEN",
                "PROTON_PASS_EXTRA_PASSWORD",
                "PROTON_PASS_EXTRA_PASSWORD_FILE",
            ],
            stdin: None,
        })
    }

    async fn run(
        &self,
        args: &[&str],
        key: &str,
        more: Option<(&'static str, Zeroizing<String>)>,
        limit: Duration,
    ) -> Result<Output> {
        self.start(self.input(args, key, more)?, limit).await
    }

    async fn start(&self, input: Input<'_>, limit: Duration) -> Result<Output> {
        let _running = self.running.lock().await;
        let output = self.program.run(input, limit).await?;
        if output.success {
            Ok(output)
        } else {
            Err(problem(&output))
        }
    }

    /// Remove the session there is, on this machine.
    async fn forget(&self) -> Result<()> {
        *self.key.lock() = None;
        *self.token.lock() = None;
        stored::remove(&self.dir)?;
        let output = self.run(&["logout", "--force"], "none", None, LIMIT).await;
        output.map(|_| ())
    }

    /// Ask `pass-cli` about an unlocked vault.
    async fn read(&self, args: &[&str], limit: Duration) -> Result<Value> {
        let output = self.ask(args, None, limit).await?;
        serde_json::from_str(&output.stdout)
            .map_err(|_| Error::Failed("\"pass-cli\" gave an answer of another form".into()))
    }

    async fn ask(&self, args: &[&str], stdin: Option<&str>, limit: Duration) -> Result<Output> {
        for attempt in 0.. {
            let key = self.key.lock().clone().ok_or(Error::Locked)?;
            let input = self.input(args, &key, None)?;
            match self.start(Input { stdin, ..input }, limit).await {
                Ok(output) => return Ok(output),
                Err(Error::SignedOut) if self.by_token && attempt == 0 => {
                    // The session of a token lasts for two hours.
                    let token = self.token.lock().clone().ok_or(Error::Locked)?;
                    self.open_with_token(token).await?;
                }
                Err(Error::SignedOut) => {
                    *self.key.lock() = None;
                    stored::remove(&self.dir)?;
                    return Err(Error::SignedOut);
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("the second attempt returns")
    }

    async fn open_with_token(&self, token: Zeroizing<String>) -> Result<()> {
        let token = Zeroizing::new(token.trim().to_string());
        if !token.starts_with("pst_") || !token.contains("::") {
            return Err(Error::WrongPassword);
        }
        let locked = self.locked.load(Ordering::Acquire);
        self.forget().await?;
        let key = Zeroizing::new(random()?);
        let env = ("PROTON_PASS_PERSONAL_ACCESS_TOKEN", token.clone());
        self.run(&["login"], &key, Some(env), LIMIT).await?;
        let mut current = self.key.lock();
        if self.locked.load(Ordering::Acquire) != locked {
            return Err(Error::Locked);
        }
        *current = Some(key);
        *self.token.lock() = Some(token);
        Ok(())
    }

    async fn open_with_key(&self, key: Zeroizing<String>) -> Result<()> {
        let stored: Stored = stored::read(&self.dir).ok_or(Error::SignedOut)?;
        if check_of(&key) != stored.check {
            return Err(Error::WrongPassword);
        }
        *self.key.lock() = Some(key);
        Ok(())
    }

    async fn start_sign_in(&self, mut values: FormValues) -> Result<SigningIn> {
        let passcode = take(&mut values, "passcode").unwrap_or_default();
        if passcode.chars().count() < SHORTEST {
            return Err(Error::Failed(format!(
                "The passcode needs at least {SHORTEST} characters"
            )));
        }
        self.forget().await?;
        let salt = random()?;
        let key = key_of(&passcode, &salt).await?;
        // It would ask for it in a terminal.
        let extra = take(&mut values, "extra_password").unwrap_or_default();
        let env = ("PROTON_PASS_EXTRA_PASSWORD", extra);
        let input = self.input(&["login"], &key, Some(env))?;
        let mut child = self.program.spawn(&input).await?;
        drop(child.stdin.take());
        let (stdout, out) = collect(child.stdout.take().expect("piped"));
        let (stderr, err) = collect(child.stderr.take().expect("piped"));
        let mut signing_in = SigningIn {
            child,
            stdout,
            stderr,
            readers: vec![out, err],
            url: String::new(),
            key,
            salt,
        };
        let started = tokio::time::Instant::now();
        loop {
            if let Some(url) = signing_in.shown_url() {
                signing_in.url = url;
                return Ok(signing_in);
            }
            let ended = signing_in.end(Duration::from_millis(100)).await?;
            if let Some(output) = ended.filter(|_| signing_in.shown_url().is_none()) {
                return Err(problem(&output));
            }
            if started.elapsed() > LIMIT {
                return Err(Error::Failed("\"pass-cli\" did not answer in time".into()));
            }
        }
    }

    fn finish_sign_in(&self, signing_in: SigningIn, output: &Output) -> Result<SignInStep> {
        if !output.success {
            return Err(problem(output));
        }
        let email = output
            .stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("Successfully logged in as "));
        let stored = Stored {
            email: email.unwrap_or("Proton account").to_string(),
            salt: signing_in.salt,
            check: check_of(&signing_in.key),
        };
        stored::write(&self.dir, &stored)?;
        *self.key.lock() = Some(signing_in.key);
        Ok(SignInStep::Done)
    }

    /// The vaults: their name and the id of their share.
    async fn vaults(&self) -> Result<Vec<(String, String)>> {
        let answer = self
            .read(&["vault", "list", "--output", "json"], LIMIT)
            .await?;
        let vaults = answer["vaults"].as_array().into_iter().flatten();
        let text = |vault: &Value, key: &str| vault[key].as_str().unwrap_or_default().to_string();
        Ok(vaults
            .map(|vault| (text(vault, "name"), text(vault, "share_id")))
            .filter(|(_, share)| items::is_id(share))
            .collect())
    }

    async fn list(&self, share: &str, whole: bool) -> Result<Value> {
        let share = format!("--share-id={share}");
        let mut args = vec![
            "item",
            "list",
            &share,
            "--filter-state=active",
            "--output=json",
        ];
        if whole {
            args.push("--show-secrets");
        }
        self.read(&args, if whole { ALL_LIMIT } else { LIMIT })
            .await
    }

    async fn view(&self, id: &str) -> Result<Value> {
        let (share, item) = ids(id)?;
        let args = ["item", "view", &share, &item, "--output=json"];
        self.read(&args, LIMIT).await
    }
}

/// The options that say which item it is.
fn ids(id: &str) -> Result<(String, String)> {
    let ids = id.split_once('/');
    let ids = ids.filter(|(share, item)| items::is_id(share) && items::is_id(item));
    let (share, item) = ids.ok_or_else(|| Error::NotFound("There is no such item".into()))?;
    Ok((format!("--share-id={share}"), format!("--item-id={item}")))
}

fn problem(output: &Output) -> Error {
    let text = output.stderr.to_lowercase();
    let has = |part: &str| text.contains(part);
    if has("requires an authenticated client") || has("session has been invalidated") {
        Error::SignedOut
    } else if has("personal access token") && has("invalid") {
        Error::WrongPassword
    } else if has("extra password") {
        Error::Failed("The extra password of Proton Pass is missing or not correct".into())
    } else if has("not included in your current plan") {
        Error::Failed("Your Proton plan does not include the Proton Pass CLI".into())
    } else if has("not found") || has("notfound") {
        Error::NotFound("There is no such item".into())
    } else {
        let text = output.problem();
        let text = text.strip_prefix("Error: ").unwrap_or(&text);
        Error::Failed(format!("\"pass-cli\": {text}"))
    }
}

#[async_trait]
impl PasswordManager for ProtonPass {
    async fn account(&self) -> Result<Account> {
        self.program.find().await?;
        let name = if self.by_token {
            "Personal access token".to_string()
        } else {
            let stored: Stored = stored::read(&self.dir).ok_or(Error::SignedOut)?;
            stored.email
        };
        Ok(Account {
            name: Some(name),
            server: None,
        })
    }

    fn asks_for(&self) -> Option<&'static str> {
        Some(if self.by_token {
            "Personal access token"
        } else {
            "Passcode you chose for LocalRouter"
        })
    }

    async fn unlock(&self, how: Unlock) -> Result<()> {
        let Unlock::Password(given) = how else {
            return Err(Error::Failed("Proton Pass needs the passcode".into()));
        };
        if self.by_token {
            return self.open_with_token(given).await;
        }
        let stored: Stored = stored::read(&self.dir).ok_or(Error::SignedOut)?;
        let key = key_of(&given, &stored.salt).await?;
        self.open_with_key(key).await
    }

    async fn lock(&self) -> Result<()> {
        self.locked.fetch_add(1, Ordering::AcqRel);
        *self.key.lock() = None;
        *self.token.lock() = None;
        Ok(())
    }

    fn session(&self) -> Option<Zeroizing<String>> {
        if self.by_token {
            self.token.lock().clone()
        } else {
            self.key.lock().clone()
        }
    }

    async fn resume(&self, session: Zeroizing<String>) -> Result<()> {
        if self.by_token {
            self.open_with_token(session).await
        } else {
            self.open_with_key(session).await
        }
    }

    async fn sign_in(&self, form: &str, values: FormValues) -> Result<SignInStep> {
        let mut waiting = self.signing_in.lock().await;
        if form == BROWSER {
            *waiting = None;
            let signing_in = self.start_sign_in(values).await?;
            let step = signing_in.form("Open the page, sign in there, and come back.");
            *waiting = Some(signing_in);
            return Ok(step);
        }
        let mut signing_in = waiting
            .take()
            .filter(|_| form == WAIT)
            .ok_or_else(|| Error::Failed("The sign-in has ended. Start again".into()))?;
        match signing_in.end(BROWSER_LIMIT).await? {
            Some(output) => self.finish_sign_in(signing_in, &output),
            None => {
                let step = signing_in.form(
                    "Proton has not confirmed the sign-in yet. Finish it on the page, then continue.",
                );
                *waiting = Some(signing_in);
                Ok(step)
            }
        }
    }

    async fn cancel_sign_in(&self) {
        *self.signing_in.lock().await = None;
    }

    async fn sign_out(&self) -> Result<()> {
        let key = self.key.lock().clone();
        if let Some(key) = key {
            // Ends the session at Proton, too. Without a connection, or while
            // it is locked, only the one on this machine ends.
            let _ = self.run(&["logout"], &key, None, LIMIT).await;
        }
        self.forget().await
    }

    async fn items(&self) -> Result<Vec<ItemSummary>> {
        let mut all = Vec::new();
        for (vault, share) in self.vaults().await? {
            let answer = self.list(&share, false).await?;
            all.extend(items::summaries(&vault, &share, &answer));
        }
        Ok(all)
    }

    async fn item(&self, id: &str) -> Result<Item> {
        Ok(items::item(&self.view(id).await?))
    }

    async fn create(&self, kind: ItemKind, draft: &Draft) -> Result<String> {
        let vaults = self.vaults().await?;
        let (_, share) = vaults
            .first()
            .ok_or_else(|| Error::Failed("There is no vault in Proton Pass".into()))?;
        let (kind, item) = items::new_item(kind, draft);
        let item = Zeroizing::new(item.to_string());
        let in_share = format!("--share-id={share}");
        let args = ["item", "create", kind, "--from-template=-", &in_share];
        let output = self.ask(&args, Some(&item), LIMIT).await?;
        let id = output
            .stdout
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty());
        let id = id.filter(|id| items::is_id(id)).ok_or_else(|| {
            Error::Failed("\"pass-cli\" did not give the id of the new item".into())
        })?;
        Ok(format!("{share}/{id}"))
    }

    async fn delete(&self, id: &str) -> Result<()> {
        let (share, item) = ids(id)?;
        self.ask(&["item", "delete", &share, &item], None, LIMIT)
            .await?;
        Ok(())
    }

    async fn secrets(&self) -> Result<Vec<VaultSecret>> {
        let mut all = Vec::new();
        for (_, share) in self.vaults().await? {
            let whole = match self.list(&share, true).await {
                Ok(answer) => answer["items"].as_array().cloned().unwrap_or_default(),
                // A token for agents gets them one by one.
                Err(Error::Failed(text)) if text.contains("agent session") => {
                    let answer = self.list(&share, false).await?;
                    let mut whole = Vec::new();
                    for item in items::summaries("", &share, &answer) {
                        whole.push(self.view(&item.id).await?);
                    }
                    whole
                }
                Err(error) => return Err(error),
            };
            all.extend(crate::model::all_secrets(whole.iter().map(items::item)));
        }
        Ok(all)
    }

    fn is_unlocked(&self) -> bool {
        self.key.lock().is_some()
    }
}

#[cfg(all(test, unix))]
mod tests;
