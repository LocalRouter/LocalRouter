//! The password managers there are, and what setting each of them up takes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;

use crate::{
    bitwarden::Bitwarden, keepass::KeePass, keeper::Keeper, lastpass::LastPass,
    onepassword::OnePassword, protonpass::ProtonPass, Error, PasswordManager, Result, Writes,
};

/// One thing to fill in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Field {
    pub key: &'static str,
    pub label: String,
    /// Typed without showing it, and never stored.
    pub secret: bool,
    pub optional: bool,
    pub placeholder: &'static str,
    pub help: String,
    /// Values to choose from, with what to call them.
    pub choices: Vec<(String, String)>,
}

impl Field {
    pub fn text(key: &'static str, label: &str) -> Self {
        Self {
            key,
            label: label.into(),
            ..Default::default()
        }
    }
    pub fn secret(key: &'static str, label: &str) -> Self {
        Self {
            secret: true,
            ..Self::text(key, label)
        }
    }
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }
    pub fn placeholder(mut self, text: &'static str) -> Self {
        self.placeholder = text;
        self
    }
    pub fn help(mut self, text: &str) -> Self {
        self.help = text.into();
        self
    }
    pub fn choices(mut self, choices: &[(&str, &str)]) -> Self {
        self.choices = choices
            .iter()
            .map(|(value, label)| (value.to_string(), label.to_string()))
            .collect();
        self
    }
}

/// A step of a sign-in the user fills in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Form {
    pub id: &'static str,
    pub title: String,
    pub description: String,
    pub fields: Vec<Field>,
    /// A page to open first, for signing in there.
    pub url: Option<String>,
}

/// A password manager LocalRouter can work with.
#[derive(Debug, Clone, Serialize)]
pub struct Kind {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// The official program it is used through. `lr-engines` knows how to
    /// install it.
    pub program: &'static str,
    /// Settings of the connection.
    pub options: Vec<Field>,
    /// The ways to sign in; the user picks one.
    pub sign_in: Vec<Form>,
    /// What unlocks it besides a password, such as "Touch ID".
    pub app_unlock: Option<&'static str>,
    /// What clients can change in it.
    pub writes: Writes,
    /// What becomes of an item that is deleted, if that is possible.
    pub deleted: Option<&'static str>,
    /// What is different about locking this one.
    pub lock_note: Option<&'static str>,
}

pub fn kinds() -> Vec<Kind> {
    vec![
        crate::bitwarden::kind(),
        crate::onepassword::kind(),
        crate::keepass::kind(),
        crate::lastpass::kind(),
        crate::protonpass::kind(),
        crate::keeper::kind(),
    ]
}

pub fn kind(id: &str) -> Option<Kind> {
    kinds().into_iter().find(|kind| kind.id == id)
}

/// A manager of this kind. `own_dir` is for what it stores itself.
pub fn create(
    kind: &str,
    options: &BTreeMap<String, String>,
    own_dir: PathBuf,
) -> Result<Arc<dyn PasswordManager>> {
    match kind {
        "bitwarden" => Ok(Arc::new(Bitwarden::new(options, own_dir))),
        "onepassword" => Ok(Arc::new(OnePassword::new(options))),
        "keepass" => Ok(Arc::new(KeePass::new(options, own_dir))),
        "lastpass" => Ok(Arc::new(LastPass::new(options, own_dir))),
        "protonpass" => Ok(Arc::new(ProtonPass::new(options, own_dir))),
        "keeper" => Ok(Arc::new(Keeper::new(options, own_dir))),
        _ => Err(Error::Failed(format!(
            "This version of LocalRouter does not know the password manager \"{kind}\""
        ))),
    }
}
