//! Items of a vault, the same for every password manager.

use serde::Serialize;
use url::Url;

use crate::SecretField;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Login,
    Note,
    Card,
    Identity,
    SshKey,
    Other,
}

/// What may be known about an item without asking: nothing of it is secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemSummary {
    pub id: String,
    pub name: String,
    pub kind: ItemKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Text(String),
    Secret(SecretField),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemField {
    pub name: String,
    pub value: FieldValue,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub summary: ItemSummary,
    pub fields: Vec<ItemField>,
    /// The seed of its one-time codes.
    pub totp: Option<SecretField>,
    /// Names only.
    pub attachments: Vec<String>,
}

impl Item {
    pub fn new(summary: ItemSummary) -> Self {
        Self {
            summary,
            fields: Vec::new(),
            totp: None,
            attachments: Vec::new(),
        }
    }

    /// Add a field that is not secret, unless it is empty.
    pub fn text(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
            self.push(name, FieldValue::Text(value.into()));
        }
    }

    /// Add a secret field, unless it is empty.
    pub fn secret(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
            self.push(name, FieldValue::Secret(SecretField::new(value)));
        }
    }

    /// Add a field the user made up. Keys are often kept in fields that are
    /// not marked as hidden, so their name counts as well.
    pub fn custom(&mut self, name: &str, value: Option<&str>, hidden: bool) {
        let name = if name.trim().is_empty() {
            "field"
        } else {
            name
        };
        if hidden || sounds_secret(name) {
            self.secret(name, value);
        } else {
            self.text(name, value);
        }
    }

    pub fn set_totp(&mut self, seed: Option<&str>) {
        self.secret("totp_seed", seed);
        self.totp = seed
            .filter(|seed| !seed.trim().is_empty())
            .map(SecretField::new);
    }

    /// Two fields of one name would hide each other in the answer.
    fn push(&mut self, name: &str, value: FieldValue) {
        let taken = |name: &str| self.fields.iter().any(|field| field.name == name);
        let mut unique = name.to_string();
        let mut n = 2;
        while taken(&unique) {
            unique = format!("{name} ({n})");
            n += 1;
        }
        self.fields.push(ItemField {
            name: unique,
            value,
        });
    }

    pub fn secrets(&self) -> impl Iterator<Item = (&str, &SecretField)> {
        self.fields.iter().filter_map(|field| match &field.value {
            FieldValue::Secret(secret) => Some((field.name.as_str(), secret)),
            FieldValue::Text(_) => None,
        })
    }
}

/// The secrets of these items, each with its item and field.
pub(crate) fn all_secrets(items: impl Iterator<Item = Item>) -> Vec<crate::VaultSecret> {
    let mut all = Vec::new();
    for item in items {
        let id = &item.summary.id;
        let secrets = item.secrets();
        all.extend(secrets.map(|(name, secret)| (id.clone(), name.into(), secret.clone())));
    }
    all
}

/// Whether a field of this name is likely to hold a secret.
pub fn sounds_secret(name: &str) -> bool {
    const WORDS: &[&str] = &[
        "key",
        "token",
        "secret",
        "password",
        "passwort",
        "passcode",
        "passphrase",
        "pass",
        "pwd",
        "pin",
        "puk",
        "seed",
        "mnemonic",
        "recovery",
        "backup",
        "private",
        "credential",
        "credentials",
        "cvv",
        "cvc",
        "otp",
        "2fa",
        "mfa",
        "apikey",
        "code",
        "codes",
        "auth",
    ];
    // "apiKey" and "API_KEY" both have the word "key".
    let mut words = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() || (lower && c.is_uppercase()) {
            words.push(String::new());
        }
        if c.is_alphanumeric() {
            words.last_mut().expect("one").extend(c.to_lowercase());
        }
        lower = c.is_lowercase();
    }
    words.iter().any(|word| {
        let singular = word.strip_suffix('s').unwrap_or(word);
        WORDS.contains(&word.as_str()) || WORDS.contains(&singular)
    })
}

/// A web address without what may be secret in it: a user name and password
/// before the host, and everything after the path.
pub fn clean_url(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // "example.com" has no scheme, and "me:password@example.com" only looks
    // as if it had one.
    let parsed = Url::parse(text).ok().filter(|_| text.contains("://"));
    let Some(mut url) = parsed else {
        let end = text.find(['?', '#']).unwrap_or(text.len());
        let text = &text[..end];
        let host = text.rsplit_once('@').map_or(text, |(_, host)| host);
        return (!host.is_empty()).then(|| host.to_string());
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    let text = url.to_string();
    Some(text.strip_suffix('/').unwrap_or(&text).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_lose_what_may_be_secret() {
        for (given, shown) in [
            (
                "https://me:pw@example.com/login?token=abc#x",
                "https://example.com/login",
            ),
            ("https://example.com/", "https://example.com"),
            ("example.com", "example.com"),
            ("me:pw@example.com?k=1", "example.com"),
            ("androidapp://com.example", "androidapp://com.example"),
        ] {
            assert_eq!(clean_url(given).as_deref(), Some(shown), "{given}");
        }
        assert_eq!(clean_url("  "), None);
    }

    #[test]
    fn names_that_sound_secret() {
        for name in [
            "API Key",
            "apiKey",
            "access_token",
            "PIN",
            "Recovery codes",
            "client-secret",
        ] {
            assert!(sounds_secret(name), "{name}");
        }
        for name in [
            "Region",
            "Monkey",
            "Compass",
            "Account number",
            "Keyboard",
            "",
        ] {
            assert!(!sounds_secret(name), "{name}");
        }
    }

    #[test]
    fn fields_keep_their_own_names() {
        let mut item = Item::new(ItemSummary {
            id: "1".into(),
            name: "x".into(),
            kind: ItemKind::Login,
            username: None,
            urls: vec![],
            folder: None,
        });
        item.custom("Region", Some("eu"), false);
        item.custom("Region", Some("us"), false);
        item.custom("Token", Some("abc"), false);
        item.custom("", Some("hidden"), true);
        item.secret("password", Some("  "));
        let names: Vec<_> = item.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Region", "Region (2)", "Token", "field"]);
        let secrets: Vec<_> = item.secrets().map(|(name, _)| name).collect();
        assert_eq!(secrets, ["Token", "field"]);
    }
}
