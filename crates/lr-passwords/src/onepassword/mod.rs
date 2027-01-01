//! 1Password through `op`, its official program.
//!
//! Either the 1Password app lets `op` read the vaults, after a fingerprint or
//! a password, or a service account does, with a token.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::program::{Input, Output, Program};
use crate::{
    Account, Draft, Error, Field, Form, FormValues, Item, ItemKind, ItemSummary, Kind,
    PasswordManager, Result, SignInStep, Unlock, VaultSecret, Writes,
};

mod items;

const LABEL: &str = "1Password CLI (\"op\")";
/// Options of a connection.
const APP_LOGIN: &str = "app";
const TOKEN_LOGIN: &str = "service_account";
const TOKEN: &str = "OP_SERVICE_ACCOUNT_TOKEN";
/// The app may ask the user during any call.
const LIMIT: Duration = Duration::from_secs(120);
/// Reading every item, each of which is a request.
const ALL_LIMIT: Duration = Duration::from_secs(15 * 60);
/// What [`PasswordManager::session`] has if the app decides.
const APP_SESSION: &str = "app";

pub fn kind() -> Kind {
    Kind {
        id: "onepassword",
        name: "1Password",
        description: "Through the 1Password app on the same machine, or a service account.",
        program: "op",
        options: vec![
            Field::text("login", "Sign-in")
                .optional()
                .choices(&[
                    (APP_LOGIN, "The 1Password app"),
                    (TOKEN_LOGIN, "A service account"),
                ])
                .help("A service account reads only the vaults it was given, and needs no app. Its token is asked for when it is unlocked."),
            Field::text("account", "Account")
                .optional()
                .placeholder("my-team.1password.com")
                .help("Address or email, if the app has several accounts. Not for service accounts."),
            Field::text("program", "Path of \"op\"")
                .optional()
                .placeholder("Found automatically"),
        ],
        sign_in: vec![Form {
            id: "app",
            title: "Use the 1Password app".into(),
            description: "In the 1Password app, turn on \"Integrate with 1Password CLI\" under Settings, Developer. The app then asks you whether LocalRouter may read your items.".into(),
            fields: Vec::new(),
            url: None,
        }],
        app_unlock: Some("the 1Password app"),
        // An item changed with JSON loses its passkey, and what `op` is given as
        // arguments can be read by other programs.
        writes: Writes::NewItems,
        deleted: Some("It stays under \"Recently Deleted\" in 1Password for 30 days."),
        lock_note: Some("The 1Password app has a lock of its own. It asks you again after 10 minutes without use, and after the app was locked. A service account has no such lock, but its token has to be entered each time it is unlocked."),
    }
}

pub struct OnePassword {
    program: Program,
    by_token: bool,
    /// Which account of the app.
    account: Option<String>,
    account_id: Mutex<Option<String>>,
    token: Mutex<Option<Zeroizing<String>>>,
    unlocked: Mutex<bool>,
}

impl OnePassword {
    pub fn new(options: &BTreeMap<String, String>) -> Self {
        let text = |key: &str| {
            let value = options.get(key).map(|value| value.trim().to_string());
            value.filter(|value| !value.is_empty())
        };
        Self {
            program: Program::new(LABEL, "op", text("program")),
            by_token: text("login").as_deref() == Some(TOKEN_LOGIN),
            account: text("account"),
            account_id: Mutex::default(),
            token: Mutex::default(),
            unlocked: Mutex::default(),
        }
    }

    fn env(&self, token: Option<Zeroizing<String>>) -> Vec<(&'static str, Zeroizing<String>)> {
        let text = |text: &str| Zeroizing::new(text.to_string());
        let mut env = vec![
            // Empty is as good as unset. The shell may have others.
            (TOKEN, token.unwrap_or_default()),
            ("OP_CONNECT_HOST", text("")),
            ("OP_CONNECT_TOKEN", text("")),
            ("OP_FORMAT", text("json")),
        ];
        if !self.by_token {
            env.push(("OP_BIOMETRIC_UNLOCK_ENABLED", text("true")));
        }
        env
    }

    async fn run(
        &self,
        args: &[&str],
        token: Option<Zeroizing<String>>,
        stdin: Option<&str>,
        limit: Duration,
    ) -> Result<Output> {
        let chosen;
        let mut args = args.to_vec();
        args.push("--format=json");
        if !self.by_token {
            chosen = format!("--account={}", self.account_id().await?);
            args.push(&chosen);
        }
        self.start(&args, token, stdin, limit).await
    }

    async fn start(
        &self,
        args: &[&str],
        token: Option<Zeroizing<String>>,
        stdin: Option<&str>,
        limit: Duration,
    ) -> Result<Output> {
        let input = Input {
            args,
            env: self.env(token),
            unset: &[],
            stdin,
        };
        let output = self.program.run(input, limit).await?;
        if output.success {
            Ok(output)
        } else {
            Err(problem(&output))
        }
    }

    /// Ask `op` about an unlocked vault.
    async fn read(&self, args: &[&str]) -> Result<Value> {
        self.read_with(args, None).await
    }

    async fn read_with(&self, args: &[&str], stdin: Option<&str>) -> Result<Value> {
        parse(&self.ask(args, stdin).await?.stdout)
    }

    async fn ask(&self, args: &[&str], stdin: Option<&str>) -> Result<Output> {
        let token = self.token.lock().clone();
        if !self.is_unlocked() {
            return Err(Error::Locked);
        }
        self.run(args, token, stdin, LIMIT).await
    }

    /// The accounts `op` knows, without asking anyone.
    async fn accounts(&self) -> Result<Vec<Value>> {
        let args = ["account", "list", "--format=json"];
        let output = self.start(&args, None, None, LIMIT).await?;
        match parse(&output.stdout)? {
            Value::Array(accounts) => Ok(accounts),
            _ => Ok(Vec::new()),
        }
    }

    /// The account that was chosen by its address or email.
    async fn chosen(&self) -> Result<Value> {
        let accounts = self.accounts().await?;
        if accounts.is_empty() {
            return Err(Error::SignedOut);
        }
        let name = |account: &Value| {
            let text = |key: &str| account[key].as_str().unwrap_or_default().to_string();
            format!("{} at {}", text("email"), text("url"))
        };
        let fits = |account: &&Value| match &self.account {
            None => true,
            Some(wanted) => {
                let wanted = wanted
                    .trim_start_matches("https://")
                    .trim_end_matches('/')
                    .to_lowercase();
                let is = |key: &str| {
                    let value = account[key].as_str().unwrap_or_default().to_lowercase();
                    value == wanted
                };
                ["url", "email", "user_uuid", "account_uuid"]
                    .into_iter()
                    .any(is)
            }
        };
        let fitting: Vec<_> = accounts.iter().filter(fits).collect();
        match fitting.as_slice() {
            [account] => Ok((*account).clone()),
            _ => {
                let all: Vec<_> = accounts.iter().map(name).collect();
                Err(Error::Failed(format!(
                    "Choose one account under Setup. The app has: {}",
                    all.join(", ")
                )))
            }
        }
    }

    /// Its id, as `op` does not take an email.
    async fn account_id(&self) -> Result<String> {
        if let Some(id) = self.account_id.lock().clone() {
            return Ok(id);
        }
        let account = self.chosen().await?;
        let id = account["user_uuid"]
            .as_str()
            .or_else(|| account["account_uuid"].as_str());
        let id = id
            .filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric()))
            .ok_or_else(|| Error::Failed("\"op\" gave an answer of another form".into()))?;
        *self.account_id.lock() = Some(id.into());
        Ok(id.into())
    }

    async fn open_with_token(&self, token: Zeroizing<String>) -> Result<()> {
        let token = Zeroizing::new(token.trim().to_string());
        if !token.starts_with("ops_") {
            return Err(Error::WrongPassword);
        }
        let args = ["vault", "list"];
        self.run(&args, Some(token.clone()), None, LIMIT).await?;
        *self.token.lock() = Some(token);
        *self.unlocked.lock() = true;
        Ok(())
    }

    async fn open_with_app(&self) -> Result<()> {
        if self.by_token {
            return Err(Error::Failed("A service account needs its token".into()));
        }
        // Tells a missing app from one that refuses.
        self.chosen().await?;
        // Anything that needs the account makes the app ask.
        self.run(&["vault", "list"], None, None, LIMIT).await?;
        *self.unlocked.lock() = true;
        Ok(())
    }
}

fn parse(text: &str) -> Result<Value> {
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text)
        .map_err(|_| Error::Failed("\"op\" gave an answer of another form".into()))
}

fn problem(output: &Output) -> Error {
    let text = output.stderr.to_lowercase();
    let has = |part: &str| text.contains(part);
    if has("no accounts configured") {
        Error::SignedOut
    } else if has("prompt dismissed") || has("authorization timeout") {
        Error::Refused("The 1Password app was not allowed to give access".into())
    } else if has("not signed in") || has("not currently signed in") || has("session expired") {
        Error::Locked
    } else if has("isn't an item") || has("isn't a vault") || has("couldn't be found") {
        Error::NotFound("There is no such item".into())
    } else if has("decodesacredentials") || has("service_account_deleted") {
        Error::WrongPassword
    } else if has("couldn't connect to the 1password desktop app") {
        Error::Failed(
            "The 1Password app did not answer. It has to be open, with \"Integrate with 1Password CLI\" turned on under Settings, Developer"
                .into(),
        )
    } else {
        // "[ERROR] 2027/01/01 00:53:26 what happened"
        let text = output.problem();
        let text = text.strip_prefix("[ERROR] ").unwrap_or(&text);
        let text = text
            .get(20..)
            .filter(|_| text.as_bytes().get(4) == Some(&b'/'))
            .unwrap_or(text);
        Error::Failed(format!("\"op\": {text}"))
    }
}

/// The vault and the item of an id. `op` also takes names, links and options.
fn ids(id: &str) -> Result<(&str, &str)> {
    id.split_once('/')
        .filter(|(vault, item)| items::is_plain(vault) && items::is_plain(item))
        .ok_or_else(|| Error::NotFound("There is no such item".into()))
}

#[async_trait]
impl PasswordManager for OnePassword {
    async fn account(&self) -> Result<Account> {
        if self.by_token {
            self.program.find().await?;
            return Ok(Account {
                name: Some("Service account".into()),
                server: None,
            });
        }
        let account = self.chosen().await?;
        let text = |key: &str| account[key].as_str().map(Into::into);
        Ok(Account {
            name: text("email"),
            server: text("url"),
        })
    }

    fn unlocks_with_app(&self) -> bool {
        !self.by_token
    }
    fn asks_for(&self) -> Option<&'static str> {
        self.by_token.then_some("Service account token")
    }

    async fn unlock(&self, how: Unlock) -> Result<()> {
        match how {
            Unlock::App => self.open_with_app().await,
            Unlock::Password(token) if self.by_token => self.open_with_token(token).await,
            Unlock::Password(_) => Err(Error::Failed("The 1Password app unlocks it".into())),
        }
    }

    async fn lock(&self) -> Result<()> {
        *self.token.lock() = None;
        *self.unlocked.lock() = false;
        if self.by_token {
            return Ok(());
        }
        let result = self.run(&["signout"], None, None, LIMIT).await;
        // The app may have another account next time.
        *self.account_id.lock() = None;
        match result {
            Ok(_) | Err(Error::SignedOut | Error::Locked) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn session(&self) -> Option<Zeroizing<String>> {
        if self.by_token {
            return self.token.lock().clone();
        }
        let app = || Zeroizing::new(APP_SESSION.to_string());
        self.is_unlocked().then(app)
    }

    async fn resume(&self, session: Zeroizing<String>) -> Result<()> {
        if self.by_token {
            return self.open_with_token(session).await;
        }
        if session.as_str() != APP_SESSION {
            return Err(Error::Locked);
        }
        // The app asks by itself once an item is needed.
        self.chosen().await?;
        *self.unlocked.lock() = true;
        Ok(())
    }

    async fn sign_in(&self, _form: &str, _values: FormValues) -> Result<SignInStep> {
        match self.open_with_app().await {
            Ok(()) => Ok(SignInStep::Done),
            Err(Error::SignedOut) => Err(Error::Failed(
                "The 1Password app gave no account. Turn on \"Integrate with 1Password CLI\" in it under Settings, Developer, and try again"
                    .into(),
            )),
            Err(error) => Err(error),
        }
    }

    /// The accounts are those of the app; there is nothing to sign out of.
    async fn sign_out(&self) -> Result<()> {
        self.lock().await
    }

    async fn items(&self) -> Result<Vec<ItemSummary>> {
        let items = self.read(&["item", "list"]).await?;
        let items = items.as_array().into_iter().flatten();
        Ok(items.map(items::summary).collect())
    }

    async fn item(&self, id: &str) -> Result<Item> {
        let (vault, item) = ids(id)?;
        let vault = format!("--vault={vault}");
        let item = self
            .read(&["item", "get", item, &vault, "--reveal"])
            .await?;
        Ok(items::item(&item))
    }

    async fn create(&self, kind: ItemKind, draft: &Draft) -> Result<String> {
        let item = Zeroizing::new(items::new_item(kind, draft).to_string());
        let mut args = vec!["item", "create", "-"];
        // Without one, `op` takes the vault of its own that the account has.
        // A service account has none.
        let vault;
        if self.by_token {
            let vaults = self.read(&["vault", "list"]).await?;
            let id = vaults[0]["id"].as_str().unwrap_or_default();
            if !items::is_plain(id) {
                return Err(Error::Failed("The service account has no vault".into()));
            }
            vault = format!("--vault={id}");
            args.push(&vault);
        }
        let created = self.read_with(&args, Some(&item)).await?;
        let id = items::summary(&created).id;
        if id.len() < 2 {
            return Err(Error::Failed(
                "\"op\" did not give the id of the new item".into(),
            ));
        }
        Ok(id)
    }

    async fn delete(&self, id: &str) -> Result<()> {
        let (vault, item) = ids(id)?;
        // It answers with nothing.
        let args = ["item", "delete", item, &format!("--vault={vault}")];
        self.ask(&args, None).await?;
        Ok(())
    }

    async fn secrets(&self) -> Result<Vec<VaultSecret>> {
        let token = self.token.lock().clone();
        let all = self.read(&["item", "list"]).await?;
        if all.as_array().is_none_or(Vec::is_empty) {
            return Ok(Vec::new());
        }
        let args = ["item", "get", "-", "--reveal"];
        let output = self
            .run(&args, token, Some(&all.to_string()), ALL_LIMIT)
            .await?;
        // One document after the other, or one list of them.
        let mut secrets = Vec::new();
        for document in serde_json::Deserializer::from_str(&output.stdout).into_iter::<Value>() {
            let document = document
                .map_err(|_| Error::Failed("\"op\" gave an answer of another form".into()))?;
            let items = match document {
                Value::Array(items) => items,
                item => vec![item],
            };
            for item in items.iter().map(items::item) {
                let id = &item.summary.id;
                let of = |(name, secret): (&str, &crate::SecretField)| {
                    (id.clone(), name.to_string(), secret.clone())
                };
                secrets.extend(item.secrets().map(of));
            }
        }
        Ok(secrets)
    }

    fn is_unlocked(&self) -> bool {
        *self.unlocked.lock()
    }
}

#[cfg(all(test, unix))]
mod tests;
