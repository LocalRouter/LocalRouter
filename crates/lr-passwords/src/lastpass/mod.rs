//! LastPass through `lpass`, its official program.
//!
//! `lpass` would leave a process behind that has the key of the vault. It is
//! told not to: LocalRouter has the master password while the vault is
//! unlocked, and answers what `lpass` asks for. The sign-in is one of its
//! own, apart from the one `lpass` may have in the terminal.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::program::{create_private, take, Input, Output, Program};
use crate::{
    Account, Error, Field, Form, FormValues, Item, ItemSummary, Kind, PasswordManager, Result,
    SignInStep, Unlock, VaultSecret, Writes,
};

mod items;

const LABEL: &str = "LastPass CLI (\"lpass\")";
/// A sign-in may wait for the user to agree on a phone.
const LIMIT: Duration = Duration::from_secs(120);
const SIGN_IN: &str = "password";
const CODE: &str = "code";

fn code_form() -> Form {
    Form {
        id: CODE,
        title: "Two-step login".into(),
        description: String::new(),
        fields: vec![Field::secret("code", "Code of your authenticator")],
        url: None,
    }
}

pub fn kind() -> Kind {
    Kind {
        id: "lastpass",
        name: "LastPass",
        description: "On macOS and Linux, with a sign-in of its own.",
        program: Some("lpass"),
        install: "brew install lastpass-cli, or the package lastpass-cli of your Linux distribution. There is none for Windows.",
        install_url: "https://github.com/lastpass/lastpass-cli#installing-on-linux",
        options: vec![Field::text("program", "Path of \"lpass\"")
            .optional()
            .placeholder("Found automatically")],
        sign_in: vec![Form {
            id: SIGN_IN,
            title: "Master password".into(),
            description: "If your account asks for it, agree to the sign-in on your phone while this waits. LastPass may first send you an email to allow a new device. Accounts that sign in through a company are not supported by \"lpass\".".into(),
            fields: vec![
                Field::text("email", "Email"),
                Field::secret("password", "Master password"),
            ],
            url: None,
        }],
        app_unlock: None,
        // `lpass` uploads in the background, and does not say if that failed.
        writes: Writes::Nothing,
        lock_note: Some("With \"Never\", the master password is kept in the credential store of the system: \"lpass\" has nothing else that opens the vault again."),
    }
}

pub struct LastPass {
    program: Program,
    /// Where `lpass` keeps this sign-in.
    dir: PathBuf,
    password: Mutex<Option<Zeroizing<String>>>,
    /// A sign-in that needs a code.
    signing_in: Mutex<Option<(String, Zeroizing<String>)>>,
}

impl LastPass {
    pub fn new(options: &BTreeMap<String, String>, own_dir: PathBuf) -> Self {
        Self {
            program: Program::new(LABEL, "lpass", options.get("program").cloned()),
            dir: own_dir,
            password: Mutex::default(),
            signing_in: Mutex::default(),
        }
    }

    /// Run `lpass`, which reads the answers to its questions from `stdin`.
    async fn run(&self, args: &[&str], answers: &str) -> Result<Output> {
        create_private(&self.dir)?;
        let text = |text: &str| Zeroizing::new(text.to_string());
        let input = Input {
            args,
            env: vec![
                ("LPASS_HOME", text(&self.dir.to_string_lossy())),
                ("LPASS_AGENT_DISABLE", text("1")),
                ("LPASS_DISABLE_PINENTRY", text("1")),
            ],
            unset: &["LPASS_ASKPASS"],
            stdin: Some(answers),
        };
        self.program.run(input, LIMIT).await
    }

    fn email(&self) -> Option<String> {
        // Both are needed to check a master password.
        if !self.dir.join("verify").is_file() {
            return None;
        }
        let email = std::fs::read_to_string(self.dir.join("username")).ok()?;
        let email = email.trim();
        (!email.is_empty()).then(|| email.to_string())
    }

    async fn sign_in_as(
        &self,
        email: &str,
        password: &Zeroizing<String>,
        code: Option<&str>,
    ) -> Result<SignInStep> {
        let answers = Zeroizing::new(match code {
            Some(code) => format!("{}\n{}\n", password.as_str(), code.trim()),
            None => format!("{}\n", password.as_str()),
        });
        let args = ["login", "--trust", "--color=never", "--", email];
        let output = self.run(&args, &answers).await?;
        if output.success {
            return Ok(SignInStep::Done);
        }
        let said = output.stderr.to_lowercase();
        let has = |part: &str| said.contains(part);
        // It asks again with a reason, and there is no other answer.
        if has("invalid password") || has("invalid username or password") {
            Err(Error::WrongPassword)
        } else if has("invalid multifactor code") {
            Err(Error::Failed("The code is not correct".into()))
        } else if code.is_none() && has("please enter your ") {
            Ok(SignInStep::Form(code_form()))
        } else {
            Err(problem(&output))
        }
    }

    /// Every item, or the one with this id.
    async fn show(&self, id: Option<&str>) -> Result<Vec<Value>> {
        let all = [
            "show",
            "--json",
            "--expand-multi",
            "--color=never",
            "-G",
            ".",
        ];
        let one = [
            "show",
            "--json",
            "--expand-multi",
            "--color=never",
            "--",
            id.unwrap_or(""),
        ];
        let args: &[&str] = if id.is_some() { &one } else { &all };
        for attempt in 0.. {
            let password = self.password.lock().clone().ok_or(Error::Locked)?;
            // Items can be set to ask for it a second time.
            let answers = Zeroizing::new(format!("{0}\n{0}\n", password.as_str()));
            let output = self.run(args, &answers).await?;
            // It also fails if it could not read a part of some item.
            if let Ok(Value::Array(items)) = serde_json::from_str(output.stdout.trim()) {
                return Ok(items);
            }
            match problem(&output) {
                Error::SignedOut if attempt == 0 => self.sign_in_again(&password).await?,
                error => return Err(error),
            }
        }
        unreachable!("the second attempt returns")
    }

    /// LastPass ends a session now and then. This device is trusted, so there
    /// is usually no code to enter.
    async fn sign_in_again(&self, password: &Zeroizing<String>) -> Result<()> {
        let email = self.email().ok_or(Error::SignedOut)?;
        match self.sign_in_as(&email, password, None).await {
            Ok(SignInStep::Done) => Ok(()),
            Ok(SignInStep::Form(_)) | Err(Error::WrongPassword) => {
                self.sign_out().await?;
                Err(Error::SignedOut)
            }
            Err(error) => Err(error),
        }
    }
}

fn problem(output: &Output) -> Error {
    let said = output.stderr.to_lowercase();
    let has = |part: &str| said.contains(part);
    if has("incorrect master password") {
        Error::WrongPassword
    } else if has("could not find specified account") {
        Error::NotFound("There is no such item".into())
    } else if has("could not find session")
        || has("could not find decryption key")
        || has("your session is invalid")
    {
        Error::SignedOut
    } else {
        Error::Failed(format!("\"lpass\": {}", said_last(output)))
    }
}

/// What `lpass` gave as the reason: the last thing it said.
fn said_last(output: &Output) -> String {
    let mut lines = output.stderr.lines().map(str::trim);
    let line = lines.rfind(|line| !line.is_empty());
    let line = line.map(|line| line.rsplit("Error: ").next().unwrap_or(line));
    let line = line.unwrap_or("The program failed without saying why");
    line.chars().take(300).collect()
}

#[async_trait]
impl PasswordManager for LastPass {
    async fn account(&self) -> Result<Account> {
        self.program.find().await?;
        Ok(Account {
            name: Some(self.email().ok_or(Error::SignedOut)?),
            server: None,
        })
    }

    fn asks_for(&self) -> Option<&'static str> {
        Some("Master password")
    }

    async fn unlock(&self, how: Unlock) -> Result<()> {
        let Unlock::Password(password) = how else {
            return Err(Error::Failed("LastPass needs the master password".into()));
        };
        if self.email().is_none() {
            return Err(Error::SignedOut);
        }
        // `lpass` reads it as one line.
        if password.contains('\n') {
            return Err(Error::WrongPassword);
        }
        *self.password.lock() = Some(password);
        let result = self.show(None).await;
        if result.is_err() {
            *self.password.lock() = None;
        }
        result.map(|_| ())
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
        let (email, password, code) = if form == CODE {
            let waiting = self.signing_in.lock().take();
            let (email, password) =
                waiting.ok_or_else(|| Error::Failed("Start signing in again".into()))?;
            let code = take(&mut values, "code");
            let code = code.ok_or_else(|| Error::Failed("Enter the code".into()))?;
            (email, password, Some(code))
        } else {
            let email = take(&mut values, "email");
            let email = email.ok_or_else(|| Error::Failed("Enter the email".into()))?;
            let password = take(&mut values, "password");
            let password = password.ok_or_else(|| Error::Failed("Enter the password".into()))?;
            (email.trim().to_string(), password, None)
        };
        let code = code.as_ref().map(|code| code.as_str());
        let step = self.sign_in_as(&email, &password, code).await?;
        if matches!(step, SignInStep::Form(_)) {
            *self.signing_in.lock() = Some((email, password));
        } else {
            *self.password.lock() = Some(password);
        }
        Ok(step)
    }

    async fn cancel_sign_in(&self) {
        *self.signing_in.lock() = None;
    }

    async fn sign_out(&self) -> Result<()> {
        *self.password.lock() = None;
        let output = self
            .run(&["logout", "--force", "--color=never"], "")
            .await?;
        if self.email().is_some() {
            return Err(problem(&output));
        }
        Ok(())
    }

    async fn items(&self) -> Result<Vec<ItemSummary>> {
        let items = self.show(None).await?;
        let items = items.iter().filter(|item| !items::is_folder(item));
        Ok(items.map(items::summary).collect())
    }

    async fn item(&self, id: &str) -> Result<Item> {
        let missing = || Error::NotFound("There is no such item".into());
        // `lpass` also takes names.
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            return Err(missing());
        }
        let items = self.show(Some(id)).await?;
        let item = items.iter().find(|item| item["id"] == id);
        item.map(items::item).ok_or_else(missing)
    }

    async fn secrets(&self) -> Result<Vec<VaultSecret>> {
        let items = self.show(None).await?;
        Ok(crate::model::all_secrets(items.iter().map(items::item)))
    }

    fn is_unlocked(&self) -> bool {
        self.password.lock().is_some()
    }
}

#[cfg(all(test, unix))]
mod tests;
