//! What a password manager has to be able to do.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::{Draft, Form, Item, ItemKind, ItemSummary};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("{0} is not installed")]
    NotInstalled(String),
    #[error("Not signed in")]
    SignedOut,
    #[error("The vault is locked")]
    Locked,
    #[error("The password is not correct")]
    WrongPassword,
    /// The user did not want it, or did not answer.
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Failed(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Who is signed in, and where.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Account {
    /// The name or address of the account, or the path of a file.
    pub name: Option<String>,
    pub server: Option<String>,
}

pub enum Unlock {
    /// Through the maker's own app, with a fingerprint for example.
    App,
    Password(Zeroizing<String>),
}

/// What the user typed into a [`Form`].
pub type FormValues = BTreeMap<String, Zeroizing<String>>;

/// Where a sign-in stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum SignInStep {
    Done,
    /// More is needed, such as a code.
    Form(Form),
}

/// One account of a password manager. It does not decide when it locks.
#[async_trait]
pub trait PasswordManager: Send + Sync {
    /// The account, whether the vault is locked or not. An error if the
    /// program is missing or nobody is signed in.
    async fn account(&self) -> Result<Account>;

    /// Whether the maker's app can unlock it.
    fn unlocks_with_app(&self) -> bool {
        false
    }
    /// What can be typed in to unlock it, such as a password.
    fn asks_for(&self) -> Option<&'static str> {
        Some("Password of the vault")
    }
    async fn unlock(&self, how: Unlock) -> Result<()>;
    /// Unlock it for a user who can answer more than that, such as with a
    /// code. The answers go to [`sign_in`](Self::sign_in).
    async fn start_unlock(&self, how: Unlock) -> Result<SignInStep> {
        self.unlock(how).await.map(|()| SignInStep::Done)
    }
    /// Forget everything that was needed to read the vault.
    async fn lock(&self) -> Result<()>;

    /// What [`resume`](Self::resume) needs to go on after a restart.
    fn session(&self) -> Option<Zeroizing<String>> {
        None
    }
    async fn resume(&self, _session: Zeroizing<String>) -> Result<()> {
        Err(Error::Locked)
    }

    /// Start signing in with one of the forms of its [`Kind`](crate::Kind),
    /// or go on with the form of the last step. It is unlocked afterwards if
    /// the forms had what that takes.
    async fn sign_in(&self, form: &str, values: FormValues) -> Result<SignInStep>;
    /// Stop a sign-in that waits for the next step.
    async fn cancel_sign_in(&self) {}
    async fn sign_out(&self) -> Result<()>;

    async fn items(&self) -> Result<Vec<ItemSummary>>;
    async fn item(&self, id: &str) -> Result<Item>;

    /// Add a login or a note, and give its id. Its [`Kind`](crate::Kind) says
    /// whether that is possible. Secrets of it must not be arguments of a
    /// program: other programs can read those.
    async fn create(&self, _kind: ItemKind, _draft: &Draft) -> Result<String> {
        Err(Error::Failed("New items cannot be added here".into()))
    }
    /// Change what the draft has, and nothing else.
    async fn update(&self, _id: &str, _draft: &Draft) -> Result<()> {
        Err(Error::Failed("Items cannot be changed here".into()))
    }

    /// Delete an item; the `deleted` of its [`Kind`](crate::Kind) says what
    /// becomes of it.
    async fn delete(&self, _id: &str) -> Result<()> {
        Err(Error::Failed("Items cannot be deleted here".into()))
    }

    /// Whether the vault is open. Only it knows if another program ended the
    /// session, so this is what was last seen.
    fn is_unlocked(&self) -> bool;
}
