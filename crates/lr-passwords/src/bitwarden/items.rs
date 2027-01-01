//! Items as `bw` gives them.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::model::clean_url;
use crate::{Draft, Item, ItemKind, ItemSummary, SecretField};

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str()
}

fn each(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub fn summary(item: &Value, folders: &BTreeMap<String, String>) -> ItemSummary {
    let login = &item["login"];
    ItemSummary {
        id: text(item, "id").unwrap_or_default().into(),
        name: text(item, "name").unwrap_or_default().into(),
        kind: match item["type"].as_u64() {
            Some(1) => ItemKind::Login,
            Some(2) => ItemKind::Note,
            Some(3) => ItemKind::Card,
            Some(4) => ItemKind::Identity,
            Some(5) => ItemKind::SshKey,
            _ => ItemKind::Other,
        },
        username: text(login, "username")
            .filter(|name| !name.trim().is_empty())
            .map(Into::into),
        urls: each(&login["uris"])
            .filter_map(|uri| clean_url(text(uri, "uri")?))
            .collect(),
        folder: text(item, "folderId").and_then(|id| folders.get(id).cloned()),
    }
}

pub fn item(value: &Value, folders: &BTreeMap<String, String>) -> Item {
    let mut item = Item::new(summary(value, folders));

    let login = &value["login"];
    item.secret("password", text(login, "password"));
    item.set_totp(text(login, "totp"));
    for key in each(&login["fido2Credentials"]) {
        item.text("passkey_for", text(key, "rpId"));
        item.secret("passkey", text(key, "keyValue"));
    }

    let card = &value["card"];
    item.text("cardholder", text(card, "cardholderName"));
    item.text("brand", text(card, "brand"));
    item.secret("number", text(card, "number"));
    item.text("expires_month", text(card, "expMonth"));
    item.text("expires_year", text(card, "expYear"));
    item.secret("security_code", text(card, "code"));

    let identity = &value["identity"];
    for key in [
        "title",
        "firstName",
        "middleName",
        "lastName",
        "username",
        "company",
        "email",
        "phone",
        "address1",
        "address2",
        "address3",
        "city",
        "state",
        "postalCode",
        "country",
    ] {
        item.text(key, text(identity, key));
    }
    for key in ["ssn", "passportNumber", "licenseNumber"] {
        item.secret(key, text(identity, key));
    }

    let ssh = &value["sshKey"];
    item.secret("private_key", text(ssh, "privateKey"));
    item.text("public_key", text(ssh, "publicKey"));
    item.text("fingerprint", text(ssh, "keyFingerprint"));

    for field in each(&value["fields"]) {
        // 0: text, 1: hidden, 2: yes or no, 3: linked to another field.
        let kind = field["type"].as_u64().unwrap_or(1);
        if kind != 3 {
            let name = text(field, "name").unwrap_or_default();
            item.custom(name, text(field, "value"), !matches!(kind, 0 | 2));
        }
    }
    item.secret("notes", text(value, "notes"));
    for old in each(&value["passwordHistory"]) {
        item.secret("old_password", text(old, "password"));
    }
    item.attachments = each(&value["attachments"])
        .filter_map(|file| text(file, "fileName").map(Into::into))
        .collect();
    item
}

/// A new item, as `bw get template item` gives it.
pub fn empty(kind: ItemKind) -> Value {
    let mut item = json!({
        "organizationId": null, "collectionIds": null, "folderId": null,
        "name": "", "notes": null, "favorite": false, "fields": [], "reprompt": 0,
    });
    if kind == ItemKind::Note {
        item["type"] = json!(2);
        item["secureNote"] = json!({ "type": 0 });
    } else {
        item["type"] = json!(1);
        item["login"] = json!({ "uris": [], "username": null, "password": null, "totp": null });
    }
    item
}

/// The item with what the draft changes about it.
pub fn with_draft(mut item: Value, draft: &Draft) -> Value {
    let secret = |secret: &SecretField| json!(secret.expose_to_redact());
    if let Some(name) = &draft.name {
        item["name"] = json!(name);
    }
    if let Some(notes) = &draft.notes {
        item["notes"] = secret(notes);
    }
    let login = &mut item["login"];
    if let Some(username) = &draft.username {
        login["username"] = json!(username);
    }
    if let Some(password) = &draft.password {
        login["password"] = secret(password);
    }
    if let Some(url) = &draft.url {
        match login["uris"].as_array_mut() {
            Some(uris) if !uris.is_empty() => uris[0]["uri"] = json!(url),
            _ => login["uris"] = json!([{ "match": null, "uri": url }]),
        }
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FieldValue;
    use serde_json::json;

    fn shown(item: &Item) -> Vec<String> {
        item.fields
            .iter()
            .map(|field| match &field.value {
                FieldValue::Text(text) => format!("{}={text}", field.name),
                FieldValue::Secret(_) => format!("{} is secret", field.name),
            })
            .collect()
    }

    #[test]
    fn a_login_with_everything() {
        let value = json!({
            "id": "1", "name": "GitHub", "type": 1, "folderId": "f",
            "notes": "the recovery codes",
            "login": {
                "username": "me", "password": "p1", "totp": "GEZDGNBV",
                "uris": [{"uri": "https://me:pw@github.com/login?x=1"}, {"uri": null}],
                "fido2Credentials": [{"rpId": "github.com", "keyValue": "k"}],
            },
            "fields": [
                {"name": "Region", "value": "eu", "type": 0},
                {"name": "API token", "value": "t", "type": 0},
                {"name": "Hidden", "value": "h", "type": 1},
                {"name": "Yes", "value": "true", "type": 2},
                {"name": "Linked", "value": null, "type": 3},
                {"name": "Future", "value": "x", "type": 9},
            ],
            "passwordHistory": [{"password": "p0"}, {"password": "p00"}],
            "attachments": [{"fileName": "key.pem"}],
        });
        let folders = BTreeMap::from([("f".to_string(), "Work".to_string())]);
        let item = item(&value, &folders);
        assert_eq!(item.summary.username.as_deref(), Some("me"));
        assert_eq!(item.summary.urls, ["https://github.com/login"]);
        assert_eq!(item.summary.folder.as_deref(), Some("Work"));
        assert_eq!(
            shown(&item),
            [
                "password is secret",
                "totp_seed is secret",
                "passkey_for=github.com",
                "passkey is secret",
                "Region=eu",
                "API token is secret",
                "Hidden is secret",
                "Yes=true",
                "Future is secret",
                "notes is secret",
                "old_password is secret",
                "old_password (2) is secret",
            ]
        );
        assert!(item.totp.is_some());
        assert_eq!(item.attachments, ["key.pem"]);
        let debug = format!("{item:?}");
        assert!(!debug.contains("p1") && !debug.contains("recovery"));
    }

    #[test]
    fn other_kinds() {
        let none = BTreeMap::new();
        let card = json!({"id": "1", "name": "Visa", "type": 3, "card": {
            "cardholderName": "Me", "brand": "Visa", "number": "4111", "expMonth": "1",
            "expYear": "2030", "code": "123"}});
        assert_eq!(
            shown(&item(&card, &none)),
            [
                "cardholder=Me",
                "brand=Visa",
                "number is secret",
                "expires_month=1",
                "expires_year=2030",
                "security_code is secret"
            ]
        );
        let identity = json!({"id": "1", "name": "Me", "type": 4, "identity": {
            "firstName": "A", "ssn": "1", "passportNumber": "2", "licenseNumber": "3"}});
        assert_eq!(
            shown(&item(&identity, &none)),
            [
                "firstName=A",
                "ssn is secret",
                "passportNumber is secret",
                "licenseNumber is secret"
            ]
        );
        let ssh = json!({"id": "1", "name": "Key", "type": 5, "sshKey": {
            "privateKey": "x", "publicKey": "y", "keyFingerprint": "z"}});
        assert_eq!(
            shown(&item(&ssh, &none)),
            ["private_key is secret", "public_key=y", "fingerprint=z"]
        );
        assert_eq!(item(&ssh, &none).summary.kind, ItemKind::SshKey);
    }
}
