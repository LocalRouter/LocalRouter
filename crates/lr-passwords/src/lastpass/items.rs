//! What `lpass show --json` says about an item.

use serde_json::Value;

use crate::model::{clean_url, Item, ItemKind, ItemSummary};

/// The address LastPass gives secure notes and folders.
const NOTE: &str = "http://sn";
const FOLDER: &str = "http://group";

pub(super) fn is_folder(item: &Value) -> bool {
    item["url"] == FOLDER
}

/// The lines of a note that has fields, such as a bank card.
fn note_fields(note: &str) -> Option<(&str, Vec<(&str, String)>)> {
    let (first, rest) = note.split_once('\n')?;
    let kind = first.strip_prefix("NoteType:")?.trim();
    let mut fields: Vec<(&str, String)> = Vec::new();
    let mut lines = rest.lines();
    while let Some(line) = lines.next() {
        match line.split_once(':') {
            // The notes of the user are the last field, with all that follows.
            Some(("Notes", value)) => {
                let rest: Vec<_> = std::iter::once(value).chain(lines.by_ref()).collect();
                fields.push(("Notes", rest.join("\n")));
            }
            Some((name, value)) if !is_key_line(&fields) => {
                fields.push((name, value.to_string()));
            }
            // A private key has several lines.
            _ => {
                if let Some((_, value)) = fields.last_mut() {
                    value.push('\n');
                    value.push_str(line);
                }
            }
        }
    }
    Some((kind, fields))
}

/// Whether the field before this line is a key that has not ended. Its
/// headers look like fields, as in `Proc-Type: 4,ENCRYPTED`.
fn is_key_line(fields: &[(&str, String)]) -> bool {
    fields
        .last()
        .is_some_and(|(_, value)| value.contains("-----BEGIN") && !value.contains("-----END"))
}

fn kind(item: &Value) -> ItemKind {
    if item["url"] != NOTE {
        return ItemKind::Login;
    }
    match note_fields(item["note"].as_str().unwrap_or_default()).map(|(kind, _)| kind) {
        Some("Credit Card") => ItemKind::Card,
        Some("SSH Key") => ItemKind::SshKey,
        Some("Address" | "Passport" | "Driver's License" | "Social Security") => ItemKind::Identity,
        Some(_) => ItemKind::Other,
        None => ItemKind::Note,
    }
}

pub(super) fn summary(item: &Value) -> ItemSummary {
    let text = |key: &str| {
        let text = item[key].as_str().filter(|text| !text.trim().is_empty());
        text.map(str::to_string)
    };
    let folder: Vec<_> = [text("share"), text("group")]
        .into_iter()
        .flatten()
        .map(|part| part.replace('\\', "/"))
        .collect();
    ItemSummary {
        id: text("id").unwrap_or_default(),
        name: text("name").unwrap_or_default(),
        kind: kind(item),
        username: text("username"),
        urls: text("url")
            .filter(|url| url != NOTE)
            .and_then(|url| clean_url(&url))
            .into_iter()
            .collect(),
        folder: (!folder.is_empty()).then(|| folder.join("/")),
    }
}

/// Fields of cards, documents and accounts whose number is secret.
fn is_number(name: &str) -> bool {
    let name = name.to_lowercase();
    ["number", "iban", "ssn", "license", "routing"]
        .iter()
        .any(|word| name.contains(word))
        && !name.contains("phone")
}

pub(super) fn item(value: &Value) -> Item {
    let mut item = Item::new(summary(value));
    let text = |key: &str| value[key].as_str();
    item.text("username", text("username"));
    item.secret("password", text("password"));
    let note = text("note").unwrap_or_default();
    match note_fields(note).filter(|_| value["url"] == NOTE) {
        Some((kind, fields)) => {
            item.text("type", Some(kind));
            for (name, content) in &fields {
                match *name {
                    // How LastPass shows it.
                    "Language" => {}
                    "Public Key" => item.text(name, Some(content)),
                    "Notes" => item.secret("notes", Some(content)),
                    name => item.custom(name, Some(content), is_number(name)),
                }
            }
        }
        None => item.secret("notes", Some(note)),
    }
    item
}
