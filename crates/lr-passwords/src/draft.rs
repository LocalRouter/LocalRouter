//! What is written to a vault, and passwords nobody has seen yet.

use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::model::clean_url;
use crate::{Error, Item, ItemKind, ItemSummary, Result, SecretField};

/// What a password manager lets LocalRouter write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Writes {
    Nothing,
    /// New items, and items can be deleted.
    NewItems,
    /// Changes of items too.
    Everything,
}

/// What a new item gets, or what changes about one. The rest stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub name: Option<String>,
    pub username: Option<String>,
    /// In place of the first address, if there is one.
    pub url: Option<String>,
    pub password: Option<SecretField>,
    pub notes: Option<SecretField>,
}

impl Draft {
    /// Whether there is anything only a login has.
    pub fn is_for_login(&self) -> bool {
        self.username.is_some() || self.url.is_some() || self.password.is_some()
    }

    /// What was written, as an item.
    pub fn into_item(self, id: String, kind: ItemKind, name: String) -> Item {
        let urls = self.url.as_deref().and_then(clean_url);
        let mut item = Item::new(ItemSummary {
            id,
            name: self.name.unwrap_or(name),
            kind,
            username: self.username,
            urls: urls.into_iter().collect(),
            folder: None,
        });
        for (name, value) in [("password", &self.password), ("notes", &self.notes)] {
            item.secret(name, value.as_ref().map(SecretField::expose_to_redact));
        }
        item
    }
}

pub const PASSWORD_LENGTH: usize = 24;
pub const PASSWORD_LENGTHS: std::ops::RangeInclusive<usize> = 8..=128;

const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
const CAPITALS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const DIGITS: &[u8] = b"0123456789";
/// None that means something inside quotes of a shell, in a URL's user name
/// and password, or in YAML and .env files at their usual places.
const SYMBOLS: &[u8] = b"-_.+=^~!";

/// A random password with at least one of each kind of character.
pub fn generate_password(length: usize, symbols: bool) -> Result<SecretField> {
    if !PASSWORD_LENGTHS.contains(&length) {
        return Err(Error::Failed(format!(
            "A password has {} to {} characters",
            PASSWORD_LENGTHS.start(),
            PASSWORD_LENGTHS.end()
        )));
    }
    let mut kinds = vec![LETTERS, CAPITALS, DIGITS];
    if symbols {
        kinds.push(SYMBOLS);
    }
    let all = kinds.concat();
    // The largest multiple of the number of characters: bytes from there on
    // would make the first ones more likely.
    let fair = 256 - 256 % all.len();
    let random = SystemRandom::new();
    loop {
        let mut password = Zeroizing::new(String::with_capacity(length));
        while password.len() < length {
            let mut bytes = Zeroizing::new([0u8; 64]);
            random
                .fill(bytes.as_mut())
                .map_err(|_| Error::Failed("The system gave no random numbers".into()))?;
            let left = length - password.len();
            let fitting = bytes.iter().map(|byte| usize::from(*byte));
            let fitting = fitting.filter(|byte| *byte < fair).take(left);
            password.extend(fitting.map(|byte| char::from(all[byte % all.len()])));
        }
        // All over again: putting one in would favour some passwords.
        let has = |kind: &&[u8]| password.bytes().any(|byte| kind.contains(&byte));
        if kinds.iter().all(has) {
            return Ok(SecretField::new(password.as_str()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn passwords_have_every_kind_of_character() {
        let mut seen = HashSet::new();
        for length in [8, PASSWORD_LENGTH, 128] {
            for symbols in [true, false] {
                for _ in 0..50 {
                    let password = generate_password(length, symbols).unwrap();
                    let text = password.expose_to_redact();
                    assert_eq!(text.len(), length);
                    let has = |kind: &[u8]| text.bytes().any(|byte| kind.contains(&byte));
                    assert!(has(LETTERS) && has(CAPITALS) && has(DIGITS));
                    assert_eq!(has(SYMBOLS), symbols);
                    assert!(seen.insert(text.to_string()), "twice the same");
                }
            }
        }
        for length in [0, 7, 129] {
            assert!(generate_password(length, true).is_err());
        }
    }

    #[test]
    fn no_character_is_favoured() {
        let mut counts = HashMap::new();
        const ROUNDS: usize = 2000;
        for _ in 0..ROUNDS {
            let password = generate_password(128, true).unwrap();
            for c in password.expose_to_redact().chars() {
                *counts.entry(c).or_insert(0usize) += 1;
            }
        }
        let expected = ROUNDS * 128 / 70;
        assert_eq!(counts.len(), 70);
        // The bias of a plain remainder would be a third.
        for (c, count) in counts {
            let off = count.abs_diff(expected) * 100 / expected;
            assert!(off < 12, "{c}: {count} instead of {expected}");
        }
    }

    #[test]
    fn what_was_written_as_an_item() {
        let draft = Draft {
            username: Some("me".into()),
            url: Some("https://example.com/?token=x".into()),
            password: Some(SecretField::new("new")),
            ..Default::default()
        };
        assert!(draft.is_for_login());
        let item = draft.into_item("1".into(), ItemKind::Login, "Mail".into());
        assert_eq!(item.summary.name, "Mail");
        assert_eq!(item.summary.urls, ["https://example.com"]);
        let secrets: Vec<_> = item.secrets().map(|(name, _)| name).collect();
        assert_eq!(secrets, ["password"]);
        assert!(!Draft::default().is_for_login());
    }
}
