//! What Commander says about records.

use serde_json::Value;

use crate::model::{clean_url, Item, ItemKind, ItemSummary};

/// Ids are base64url. They may start with a dash.
pub(super) fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

/// The command for one record. With "@", the next one runs if this fails.
pub(super) fn get(id: &str) -> String {
    format!("@get --format json --unmask -- {id}\n")
}

fn kind(name: &str) -> ItemKind {
    match name {
        "login" | "general" | "" => ItemKind::Login,
        "encryptedNotes" => ItemKind::Note,
        "bankCard" | "bankAccount" => ItemKind::Card,
        "sshKeys" => ItemKind::SshKey,
        "address" | "contact" | "driverLicense" | "birthCertificate" | "passport" | "ssnCard" => {
            ItemKind::Identity
        }
        _ => ItemKind::Other,
    }
}

fn text(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub(super) fn summary(record: &Value) -> Option<ItemSummary> {
    let id = text(&record["record_uid"]).filter(|id| is_id(id))?;
    let kind = kind(record["type"].as_str().unwrap_or_default());
    // "me @ https://example.com", or one of them. Of a card, the last digits.
    let (mut username, mut url) = (None, None);
    let description = text(&record["description"]);
    if let Some(about) = description.filter(|_| matches!(kind, ItemKind::Login | ItemKind::Other)) {
        match about.rsplit_once(" @ ") {
            Some((user, address)) => {
                username = Some(user.to_string());
                url = clean_url(address);
            }
            None if about.contains("://") => url = clean_url(&about),
            None if kind == ItemKind::Login => username = Some(about),
            None => {}
        }
    }
    Some(ItemSummary {
        id,
        name: text(&record["title"]).unwrap_or_default(),
        kind,
        username,
        urls: url.into_iter().collect(),
        folder: None,
    })
}

/// Types of fields that are not secret, unless their name sounds so.
const PUBLIC: &[&str] = &[
    "login",
    "email",
    "url",
    "host",
    "pamHostname",
    "name",
    "phone",
    "address",
    "date",
    "birthDate",
    "expirationDate",
    "text",
    "checkbox",
    "dropdown",
    "company",
    "licenseNumberState",
    "wifiEncryption",
    "isSSIDHidden",
];
/// What is not secret inside of the others.
const PUBLIC_PARTS: &[&str] = &[
    "cardExpirationDate",
    "accountType",
    "publicKey",
    "question",
    "type",
];

fn plain(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => None,
    }
}

/// One field of a typed record, which may have several values and parts.
fn field(item: &mut Item, field: &Value) {
    let type_name = field["type"].as_str().unwrap_or_default();
    // These only point to other records.
    if type_name.ends_with("Ref") {
        return;
    }
    let label = text(&field["label"]);
    let name = label.unwrap_or_else(|| type_name.to_string());
    let public = PUBLIC.contains(&type_name);
    let one = std::slice::from_ref(&field["value"]);
    for value in field["value"].as_array().map_or(one, Vec::as_slice) {
        match value {
            Value::Object(parts) => {
                for (part, value) in parts {
                    let name = format!("{name}: {part}");
                    let value = plain(value);
                    if PUBLIC_PARTS.contains(&part.as_str()) {
                        item.text(&name, value.as_deref());
                    } else {
                        item.custom(&name, value.as_deref(), !public);
                    }
                }
            }
            value if matches!(type_name, "oneTimeCode" | "otp") && item.totp.is_none() => {
                item.set_totp(value.as_str());
            }
            value if type_name == "url" => {
                item.text(&name, value.as_str().and_then(clean_url).as_deref());
            }
            value => item.custom(&name, plain(value).as_deref(), !public),
        }
    }
}

pub(super) fn item(record: &Value) -> Item {
    let list = |key: &str| record[key].as_array().into_iter().flatten();
    let first = |wanted: &str| {
        let field = list("fields").find(|field| field["type"] == wanted)?;
        text(&field["value"][0])
    };
    // Old records have other names for everything.
    let type_name = text(&record["type"]).or_else(|| text(&record["record_type"]));
    let url = first("url").or_else(|| text(&record["login_url"]));
    let mut item = Item::new(ItemSummary {
        id: record["record_uid"].as_str().unwrap_or_default().into(),
        name: text(&record["title"]).unwrap_or_default(),
        kind: kind(type_name.as_deref().unwrap_or_default()),
        username: first("login").or_else(|| text(&record["login"])),
        urls: url.as_deref().and_then(clean_url).into_iter().collect(),
        folder: text(&record["folder"]["path"]).filter(|path| path != "/"),
    });
    item.text("login", record["login"].as_str());
    item.secret("password", record["password"].as_str());
    item.text(
        "url",
        record["login_url"].as_str().and_then(clean_url).as_deref(),
    );
    item.set_totp(record["totp"].as_str());
    for one in list("fields").chain(list("custom")) {
        field(&mut item, one);
    }
    for one in list("custom_fields") {
        let name = one["name"].as_str().unwrap_or_default();
        let hidden = matches!(one["type"].as_str(), Some("password" | "secret"));
        item.custom(name, plain(&one["value"]).as_deref(), hidden);
    }
    item.secret("notes", record["notes"].as_str());
    item.attachments = list("attachments")
        .filter_map(|file| text(&file["name"]))
        .collect();
    item
}
