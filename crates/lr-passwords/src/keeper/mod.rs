//! Keeper through Commander, its official program.
//!
//! Commander asks for codes and approvals only in a terminal, so the user
//! signs in there once. LocalRouter has the master password while the vault
//! is unlocked, and Commander signs in with it for every call.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::program::{take, Input, Output, Program};
use crate::{
    stored, Account, Error, Field, Form, FormValues, Item, ItemSummary, Kind, PasswordManager,
    Result, SignInStep, Unlock, VaultSecret, Writes,
};

mod items;

const LABEL: &str = "Keeper Commander (\"keeper\")";
/// It loads the whole vault each time, and may ask for a fingerprint.
const LIMIT: Duration = Duration::from_secs(120);
/// Every item, each of which is a request.
const ALL_LIMIT: Duration = Duration::from_secs(15 * 60);

pub fn kind() -> Kind {
    Kind {
        id: "keeper",
        name: "Keeper",
        description: "Through Keeper Commander, after you signed in with it once.",
        program: Some("keeper"),
        install: "brew install keeper-commander, pip install keepercommander, or download it from Keeper.",
        install_url: "https://docs.keeper.io/en/keeperpam/commander-cli/commander-installation-setup",
        options: vec![Field::text("program", "Path of \"keeper\"")
            .optional()
            .placeholder("Found automatically")],
        sign_in: vec![Form {
            id: "password",
            title: "Master password".into(),
            description: "First run \"keeper login\" in a terminal once: Keeper asks there for the approval of this device and for your code. Let it remember the code for as long as possible. Accounts that sign in through a company and have no master password do not work.".into(),
            fields: vec![
                Field::text("email", "Email"),
                Field::secret("password", "Master password"),
            ],
            url: None,
        }],
        app_unlock: None,
        // Values of several lines do not fit in its commands.
        writes: Writes::Nothing,
        lock_note: Some("With \"Never\", the master password is kept in the credential store of the system: Commander has nothing else that opens the vault again. Signing out here leaves Commander signed in, as it is in the terminal."),
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    email: String,
}

pub struct Keeper {
    program: Program,
    dir: PathBuf,
    password: Mutex<Option<Zeroizing<String>>>,
    /// Two at once would both renew what Commander stores of the sign-in.
    running: tokio::sync::Mutex<()>,
}

impl Keeper {
    pub fn new(options: &BTreeMap<String, String>, own_dir: PathBuf) -> Self {
        Self {
            program: Program::new(LABEL, "keeper", options.get("program").cloned()),
            dir: own_dir,
            password: Mutex::default(),
            running: Default::default(),
        }
    }

    fn email(&self) -> Result<String> {
        let stored: Stored = stored::read(&self.dir).ok_or(Error::SignedOut)?;
        Ok(stored.email)
    }

    async fn run(
        &self,
        args: &[&str],
        email: &str,
        password: &Zeroizing<String>,
        commands: &str,
        limit: Duration,
    ) -> Result<Output> {
        let _running = self.running.lock().await;
        let user = format!("--user={email}");
        let mut all = vec![user.as_str()];
        all.extend(args);
        let input = Input {
            args: &all,
            env: vec![("KEEPER_PASSWORD", password.clone())],
            unset: &[],
            stdin: Some(commands),
        };
        self.program.run(input, limit).await
    }

    /// Whether Keeper takes this password. Commander may be able to sign in
    /// without one, and every command would do so. Only its shell can be told
    /// not to, and it says whether that worked.
    async fn check(&self, email: &str, password: &Zeroizing<String>) -> Result<()> {
        let args = ["--new-login", "--skip-scan", "shell"];
        let output = self.run(&args, email, password, "", LIMIT).await?;
        if output.stderr.contains("Successfully authenticated") {
            Ok(())
        } else {
            Err(problem(&output))
        }
    }

    /// Ask Commander about an unlocked vault.
    async fn read(&self, commands: &str, limit: Duration) -> Result<(Vec<Value>, Output)> {
        let password = self.password.lock().clone().ok_or(Error::Locked)?;
        let email = self.email()?;
        // Each line is a command.
        let args = ["--batch-mode", "-"];
        let output = self.run(&args, &email, &password, commands, limit).await?;
        let values = json_values(&output.stdout);
        if values.is_empty() && !output.stderr.to_lowercase().contains("cannot find") {
            return Err(problem(&output));
        }
        Ok((values, output))
    }
}

/// The JSON among what Commander printed.
fn json_values(text: &str) -> Vec<Value> {
    let mut values = Vec::new();
    let mut at = 0;
    while let Some(line) = text[at..].split_inclusive('\n').next() {
        if line.starts_with(['{', '[']) {
            let mut stream = serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>();
            if let Some(Ok(value)) = stream.next() {
                values.push(value);
                at += stream.byte_offset();
                continue;
            }
        }
        at += line.len();
    }
    values
}

fn problem(output: &Output) -> Error {
    let text = output.stderr.to_lowercase();
    let has = |part: &str| text.contains(part);
    // It says the same for a wrong password and for a code it wants.
    if has("non-interactive environment") || has("invalid email or password") {
        Error::Failed("Keeper did not accept the password. If it is correct, run \"keeper login\" in a terminal: Keeper may want your code or the approval of this device again".into())
    } else if has("is locked") {
        Error::Failed("Keeper locked this account or this device".into())
    } else if has("license has expired") {
        Error::Failed("Your Keeper license has expired".into())
    } else {
        Error::Failed(format!("\"keeper\": {}", output.problem()))
    }
}

#[async_trait]
impl PasswordManager for Keeper {
    async fn account(&self) -> Result<Account> {
        self.program.find().await?;
        Ok(Account {
            name: Some(self.email()?),
            server: None,
        })
    }

    fn asks_for(&self) -> Option<&'static str> {
        Some("Master password")
    }

    async fn unlock(&self, how: Unlock) -> Result<()> {
        let Unlock::Password(password) = how else {
            return Err(Error::Failed("Keeper needs the master password".into()));
        };
        self.check(&self.email()?, &password).await?;
        *self.password.lock() = Some(password);
        Ok(())
    }

    async fn lock(&self) -> Result<()> {
        *self.password.lock() = None;
        Ok(())
    }

    fn session(&self) -> Option<Zeroizing<String>> {
        self.password.lock().clone()
    }

    async fn resume(&self, session: Zeroizing<String>) -> Result<()> {
        self.unlock(Unlock::Password(session)).await
    }

    async fn sign_in(&self, _form: &str, mut values: FormValues) -> Result<SignInStep> {
        let email = take(&mut values, "email").unwrap_or_default();
        let email = email.trim().to_lowercase();
        if !email.contains('@') || email.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(Error::Failed("The email address is not valid".into()));
        }
        let password = take(&mut values, "password")
            .ok_or_else(|| Error::Failed("The master password is missing".into()))?;
        self.check(&email, &password).await?;
        stored::write(&self.dir, &Stored { email })?;
        *self.password.lock() = Some(password);
        Ok(SignInStep::Done)
    }

    async fn sign_out(&self) -> Result<()> {
        *self.password.lock() = None;
        stored::remove(&self.dir)
    }

    async fn items(&self) -> Result<Vec<ItemSummary>> {
        let (values, _) = self.read("list --format json\n", LIMIT).await?;
        // An empty vault is an object with a message.
        let records = values.iter().filter_map(Value::as_array).flatten();
        Ok(records.filter_map(items::summary).collect())
    }

    async fn item(&self, id: &str) -> Result<Item> {
        let missing = || Error::NotFound("There is no such item".into());
        if !items::is_id(id) {
            return Err(missing());
        }
        let (values, _) = self.read(&items::get(id), LIMIT).await?;
        let record = values.iter().find(|value| value["record_uid"] == id);
        record.map(items::item).ok_or_else(missing)
    }

    async fn secrets(&self) -> Result<Vec<VaultSecret>> {
        let items = self.items().await?;
        let commands: String = items.iter().map(|item| items::get(&item.id)).collect();
        if commands.is_empty() {
            return Ok(Vec::new());
        }
        let (values, output) = self.read(&commands, ALL_LIMIT).await?;
        let records: Vec<_> = values
            .iter()
            .filter(|v| v["record_uid"].is_string())
            .collect();
        if records.len() < items.len() {
            return Err(Error::Failed(format!(
                "\"keeper\" gave {} of {} items: {}",
                records.len(),
                items.len(),
                output.problem()
            )));
        }
        Ok(crate::model::all_secrets(
            records.into_iter().map(items::item),
        ))
    }

    fn is_unlocked(&self) -> bool {
        self.password.lock().is_some()
    }
}

#[cfg(all(test, unix))]
mod tests;
