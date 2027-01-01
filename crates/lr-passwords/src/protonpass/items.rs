//! What `pass-cli` says about items.

use serde_json::{json, Value};

use crate::model::{clean_url, Item, ItemKind, ItemSummary};
use crate::{Draft, SecretField};

/// Ids are base64url, and must not pass for an option or a path.
pub(super) fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_=".contains(c))
}

/// "credit_card" in lists, "CreditCard" in the content of an item.
fn kind(name: &str) -> ItemKind {
    match name.replace('_', "").to_lowercase().as_str() {
        "login" => ItemKind::Login,
        "note" => ItemKind::Note,
        "creditcard" => ItemKind::Card,
        "identity" => ItemKind::Identity,
        "sshkey" => ItemKind::SshKey,
        _ => ItemKind::Other,
    }
}

/// The items of one vault.
pub(super) fn summaries(vault: &str, share: &str, answer: &Value) -> Vec<ItemSummary> {
    let list = |key: &str| answer[key].as_array().into_iter().flatten();
    let folder = |id: &Value| list("folders").find(|folder| &folder["folder_id"] == id);
    let path = |item: &Value| {
        let mut names = Vec::new();
        let mut next = &item["folder_id"];
        // Folders in a circle would never end.
        while let Some(folder) = folder(next).filter(|_| names.len() < 20) {
            names.push(folder["folder_name"].as_str().unwrap_or_default());
            next = &folder["parent_id"];
        }
        names.push(vault);
        names.reverse();
        names.join("/")
    };
    list("items")
        .filter_map(|item| {
            Some(ItemSummary {
                id: format!("{share}/{}", item["id"].as_str()?),
                name: item["title"].as_str().unwrap_or_default().into(),
                kind: kind(item["item_type"].as_str().unwrap_or_default()),
                username: None,
                urls: Vec::new(),
                folder: Some(path(item)),
            })
        })
        .collect()
}

const SECRET: &[&str] = &[
    "password",
    "number",
    "verification_number",
    "pin",
    "private_key",
    "social_security_number",
    "passport_number",
    "license_number",
];
/// Their names sound secret.
const PUBLIC: &[&str] = &["public_key", "zip_or_postal_code"];

/// Fields the user added.
fn extra_fields(item: &mut Item, section: &str, fields: &Value) {
    for field in fields.as_array().into_iter().flatten() {
        let name = field["name"].as_str().unwrap_or_default();
        let name = match section {
            "" => name.to_string(),
            section => format!("{section}: {name}"),
        };
        let content = field["content"].as_object();
        let Some((kind, value)) = content.and_then(|content| content.iter().next()) else {
            continue;
        };
        item.custom(&name, value.as_str(), kind == "Hidden" || kind == "Totp");
    }
}

fn content(item: &mut Item, fields: &serde_json::Map<String, Value>) {
    for (key, value) in fields {
        match (key.as_str(), value) {
            ("totp_uri", _) => item.set_totp(value.as_str()),
            ("urls", Value::Array(urls)) => {
                for url in urls.iter().filter_map(Value::as_str) {
                    item.text("url", clean_url(url).as_deref());
                }
            }
            ("sections" | "extra_sections", Value::Array(sections)) => {
                for section in sections {
                    let name = section["section_name"].as_str().unwrap_or_default();
                    extra_fields(item, name, &section["section_fields"]);
                }
            }
            (key, Value::Array(_)) if key.starts_with("extra_") => extra_fields(item, "", value),
            (key, Value::String(text)) => {
                let name = key.replace('_', " ");
                if PUBLIC.contains(&key) {
                    item.text(&name, Some(text));
                } else {
                    item.custom(&name, Some(text), SECRET.contains(&key));
                }
            }
            // Passkeys are of no use as text.
            _ => {}
        }
    }
}

/// An item as `item view` shows it, or as it is in a list with the secrets.
pub(super) fn item(answer: &Value) -> Item {
    let value = answer.get("item").unwrap_or(answer);
    let text = |value: &Value| value.as_str().map(str::to_string);
    let filled = |value: &Value| text(value).filter(|text| !text.trim().is_empty());
    let all = &value["content"];
    // A note is only the word "Note".
    let (type_name, fields) = match &all["content"] {
        Value::Object(content) => match content.iter().next() {
            Some((name, fields)) => (name.as_str(), fields.as_object()),
            None => ("", None),
        },
        Value::String(name) => (name.as_str(), None),
        _ => ("", None),
    };
    let login = |key: &str| fields.and_then(|fields| filled(fields.get(key)?));
    let urls = fields.and_then(|fields| fields.get("urls")?.as_array());
    let id = |key: &str| value[key].as_str().unwrap_or_default();
    let mut item = Item::new(ItemSummary {
        id: format!("{}/{}", id("share_id"), id("id")),
        name: text(&all["title"]).unwrap_or_default(),
        kind: kind(type_name),
        username: login("username").or_else(|| login("email")),
        urls: urls
            .into_iter()
            .flatten()
            .filter_map(|url| clean_url(url.as_str()?))
            .collect(),
        folder: None,
    });
    item.text("alias", value["alias_email"].as_str());
    if let Some(fields) = fields {
        content(&mut item, fields);
    }
    extra_fields(&mut item, "", &all["extra_fields"]);
    item.secret("notes", all["note"].as_str());
    let attachments = answer["attachments"].as_array().into_iter().flatten();
    let name = |attachment: &Value| text(&attachment["content"]["name"]);
    item.attachments = attachments.filter_map(name).collect();
    item
}

/// What `pass-cli item create` is told to make, and its template.
pub(super) fn new_item(kind: ItemKind, draft: &Draft) -> (&'static str, Value) {
    let secret = |secret: &Option<SecretField>| {
        let secret = secret.as_ref();
        secret.map(|secret| secret.expose_to_redact().to_string())
    };
    let notes = secret(&draft.notes);
    if kind == ItemKind::Note {
        return ("note", json!({ "title": draft.name, "note": notes }));
    }
    // Apps of Proton show an address as the email, and the rest as a user name.
    let name = draft.username.as_deref();
    let (email, username) = match name {
        Some(name) if name.contains('@') => (Some(name), None),
        name => (None, name),
    };
    let mut item = json!({
        "title": draft.name,
        "username": username,
        "email": email,
        "password": secret(&draft.password),
        "totp_uri": null,
        "urls": draft.url.iter().collect::<Vec<_>>(),
    });
    // The template of a login has no note.
    if let Some(notes) = notes {
        item["extra_fields"] = json!([{ "kind": "hidden", "title": "Notes", "value": notes }]);
    }
    ("login", item)
}
