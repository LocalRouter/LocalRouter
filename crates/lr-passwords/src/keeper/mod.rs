//! Keeper through Commander, its official program.
//!
//! LocalRouter has the master password while the vault is unlocked, and
//! Commander signs in with it for every call. That works once this computer is
//! approved and the code is remembered, which signing in takes care of.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::program::{take, Input, Output, Program};
use crate::{
    stored, Account, Error, Field, Form, FormValues, Item, ItemSummary, Kind, PasswordManager,
    Result, SignInStep, Unlock, Writes,
};

mod items;
mod sign_in;

const LABEL: &str = "Keeper Commander (\"keeper\")";
/// It loads the whole vault each time, and may ask for a fingerprint.
const LIMIT: Duration = Duration::from_secs(120);

pub fn kind() -> Kind {
    Kind {
        id: "keeper",
        name: "Keeper",
        description: "Through Keeper Commander, the official command-line program.",
        program: "keeper",
        options: vec![Field::text("program", "Path of \"keeper\"")
            .optional()
            .placeholder("Found automatically")],
        sign_in: vec![Form {
            id: sign_in::PASSWORD_FORM,
            title: "Master password".into(),
            description: "Keeper may then ask you to approve this computer, and for your two-step code. It is asked to remember the code for as long as your account allows. Accounts that sign in through a company do not work.".into(),
            fields: vec![
                Field::text("email", "Email"),
                Field::secret("password", "Master password"),
            ],
            url: None,
        }],
        app_unlock: None,
        // Values of several lines do not fit in its commands.
        writes: Writes::Nothing,
        deleted: None,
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
    signing_in: Arc<tokio::sync::Mutex<Option<sign_in::Running>>>,
}

impl Keeper {
    pub fn new(options: &BTreeMap<String, String>, own_dir: PathBuf) -> Self {
        Self {
            program: Program::new(LABEL, "keeper", options.get("program").cloned()),
            dir: own_dir,
            password: Mutex::default(),
            running: Default::default(),
            signing_in: Arc::default(),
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

    /// Ask Commander about an unlocked vault.
    async fn read(&self, commands: &str, limit: Duration) -> Result<(Vec<Value>, Output)> {
        let password = self.password.lock().clone().ok_or(Error::Locked)?;
        let email = self.email()?;
        // Each line is a command.
        let args = ["--batch-mode", "-"];
        let output = self.run(&args, &email, &password, commands, limit).await?;
        let values = json_values(&output.stdout);
        if values.is_empty() && !output.stderr.to_lowercase().contains("cannot find") {
            let problem = problem(&output);
            if problem == Error::Locked {
                *self.password.lock() = None;
            }
            return Err(problem);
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
    // It wants to ask something, such as for a code. Unlocking does that.
    if has("non-interactive environment") || has("invalid email or password") {
        Error::Locked
    } else if has("is locked") {
        Error::Failed("Keeper locked this account or this device".into())
    } else if output.stdout.contains(sign_in::SHARE_REQUEST) {
        Error::Failed(sign_in::ANSWER_SHARE_REQUEST.into())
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
        match self.start_unlock(how).await? {
            SignInStep::Done => Ok(()),
            SignInStep::Form(_) => {
                self.cancel_sign_in().await;
                Err(Error::Failed("Keeper asks for a code or the approval of this computer. Unlock it in LocalRouter, under Password managers".into()))
            }
        }
    }

    async fn start_unlock(&self, how: Unlock) -> Result<SignInStep> {
        let Unlock::Password(password) = how else {
            return Err(Error::Failed("Keeper needs the master password".into()));
        };
        self.start(&self.email()?, password, false).await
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

    async fn sign_in(&self, form: &str, mut values: FormValues) -> Result<SignInStep> {
        if form != sign_in::PASSWORD_FORM {
            return self.answer(form, values).await;
        }
        let email = take(&mut values, "email").unwrap_or_default();
        let email = email.trim().to_lowercase();
        if !email.contains('@')
            || email.starts_with('-')
            || email.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::Failed("The email address is not valid".into()));
        }
        let password = take(&mut values, "password")
            .ok_or_else(|| Error::Failed("The master password is missing".into()))?;
        self.start(&email, password, true).await
    }

    async fn cancel_sign_in(&self) {
        *self.signing_in.lock().await = None;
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

    fn is_unlocked(&self) -> bool {
        self.password.lock().is_some()
    }
}

#[cfg(all(test, unix))]
mod tests;
