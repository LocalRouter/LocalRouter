//! What `op` says about an item.

use serde_json::{json, Value};

use crate::model::{clean_url, Item, ItemKind, ItemSummary};
use crate::{Draft, SecretField};

/// Whether it can only be an id.
pub(super) fn is_plain(part: &str) -> bool {
    !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric())
}

fn kind(category: &str) -> ItemKind {
    match category {
        "LOGIN" | "PASSWORD" => ItemKind::Login,
        "SECURE_NOTE" => ItemKind::Note,
        "CREDIT_CARD" => ItemKind::Card,
        "IDENTITY" | "PASSPORT" | "DRIVER_LICENSE" | "SOCIAL_SECURITY_NUMBER" => ItemKind::Identity,
        "SSH_KEY" => ItemKind::SshKey,
        _ => ItemKind::Other,
    }
}

pub(super) fn summary(item: &Value) -> ItemSummary {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let category = text(&item["category"]);
    let field = |field: &&Value| field["purpose"] == "USERNAME";
    let username = match item["fields"].as_array() {
        Some(fields) => fields.iter().find(field).map(|field| &field["value"]),
        // For other kinds it has parts of numbers or notes.
        None => (category == "LOGIN").then(|| &item["additional_information"]),
    };
    let username = username.and_then(Value::as_str);
    let urls = item["urls"].as_array().into_iter().flatten();
    ItemSummary {
        id: format!("{}/{}", text(&item["vault"]["id"]), text(&item["id"])),
        name: text(&item["title"]),
        kind: kind(&category),
        // A dash is "none".
        username: username
            .filter(|name| !matches!(name.trim(), "" | "—" | "-"))
            .map(Into::into),
        urls: urls
            .filter_map(|url| clean_url(url["href"].as_str()?))
            .collect(),
        folder: item["vault"]["name"].as_str().map(Into::into),
    }
}

/// Numbers that are secret, though 1Password shows them.
fn is_number(category: &str, label: &str) -> bool {
    if matches!(category, "LOGIN" | "PASSWORD" | "SECURE_NOTE") {
        return false;
    }
    let label = label.to_lowercase();
    ["number", "iban", "account no", "license", "ssn"]
        .iter()
        .any(|word| label.contains(word))
        && !["phone", "pager", "fax"]
            .iter()
            .any(|word| label.contains(word))
}

pub(super) fn item(value: &Value) -> Item {
    let mut item = Item::new(summary(value));
    let category = value["category"].as_str().unwrap_or_default();
    for field in value["fields"].as_array().into_iter().flatten() {
        let content = field["value"].as_str();
        let label = field["label"].as_str().unwrap_or_default();
        let label = match field["section"]["label"].as_str() {
            Some(section) if !section.trim().is_empty() => format!("{section}: {label}"),
            _ => label.to_string(),
        };
        let hidden = is_number(category, &label);
        match (
            field["purpose"].as_str().unwrap_or_default(),
            field["type"].as_str().unwrap_or_default(),
        ) {
            ("USERNAME", _) => item.text("username", content),
            ("PASSWORD", _) => item.secret("password", content),
            ("NOTES", _) => item.secret("notes", content),
            (_, "OTP") if item.totp.is_none() => item.set_totp(content),
            (_, "CONCEALED" | "OTP" | "SSHKEY" | "CREDIT_CARD_NUMBER") => {
                item.custom(&label, content, true)
            }
            _ => item.custom(&label, content, hidden),
        }
        let formats = field["ssh_formats"].as_object().into_iter().flatten();
        for (format, key) in formats {
            let same = key["value"].as_str() == content;
            let content = key["value"].as_str().filter(|_| !same);
            item.secret(&format!("{label} ({format})"), content);
        }
        let old = field["password_details"]["history"].as_array();
        for password in old.into_iter().flatten() {
            item.secret("earlier password", password.as_str());
        }
    }
    let files = value["files"].as_array().into_iter().flatten();
    item.attachments = files
        .filter_map(|file| Some(file["name"].as_str()?.to_string()))
        .collect();
    item
}

/// What `op item create -` takes, as `op item template get` shows it.
pub(super) fn new_item(kind: ItemKind, draft: &Draft) -> Value {
    let secret = |secret: &Option<SecretField>| {
        let secret = secret.as_ref().map(SecretField::expose_to_redact);
        json!(secret.unwrap_or_default())
    };
    let notes = json!({
        "id": "notesPlain", "type": "STRING", "purpose": "NOTES", "label": "notesPlain",
        "value": secret(&draft.notes),
    });
    let title = json!(draft.name);
    if kind == ItemKind::Note {
        return json!({ "title": title, "category": "SECURE_NOTE", "fields": [notes] });
    }
    let mut item = json!({
        "title": title,
        "category": "LOGIN",
        "fields": [
            {
                "id": "username", "type": "STRING", "purpose": "USERNAME", "label": "username",
                "value": draft.username.as_deref().unwrap_or_default(),
            },
            {
                "id": "password", "type": "CONCEALED", "purpose": "PASSWORD", "label": "password",
                "value": secret(&draft.password),
            },
            notes,
        ],
    });
    if let Some(url) = &draft.url {
        item["urls"] = json!([{ "label": "website", "primary": true, "href": url }]);
    }
    item
}
