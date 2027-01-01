//! Writing to a password manager: what a client asks for, and the question to
//! the user that comes before it, unless the client may do it without.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use lr_mcp::gateway::firewall::{PasswordSource, PasswordWriteDetails};
use lr_passwords::{
    generate_password, Connection, Draft, ItemKind, ItemSummary, Requester, SecretField,
    PASSWORD_LENGTH,
};
use lr_secret_scanner::placeholders::TAG;
use lr_server::state::AppState;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use zeroize::Zeroizing;

use super::server::PasswordServer;

/// Arguments that are secret. They can be references, the others cannot.
pub(super) const SECRETS: [&str; 2] = ["password", "notes"];
const LARGEST_FILE: u64 = 64 * 1024;
/// More than any name or address; the user has to be able to read them.
const LONGEST_TEXT: usize = 500;
const REFUSED: &str = "The user did not allow it. Ask them before trying again";

/// What a client asks for, and where its secrets come from.
#[derive(Debug, PartialEq, Eq)]
struct Wanted {
    draft: Draft,
    password: Option<PasswordSource>,
    file: Option<String>,
    /// The file is no text, and its content is kept as base64.
    encoded: bool,
}

/// Text that is there and not empty.
fn text<'a>(arguments: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::String(text) if text.trim().is_empty() => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(format!("\"{key}\" has to be text")),
    }
}

/// Characters that could make the user see something else than what is written:
/// line breaks, and those that change the direction of text or have no width.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

fn visible(text: &str) -> String {
    text.replace(is_hidden, "\u{fffd}")
}

/// Text that is no secret, and is shown to the user and to clients.
fn shown(arguments: &Value, key: &str) -> Result<Option<String>, String> {
    let Some(text) = text(arguments, key)?.map(str::trim) else {
        return Ok(None);
    };
    if text.chars().count() > LONGEST_TEXT {
        return Err(format!("\"{key}\" is too long"));
    }
    if text.chars().any(is_hidden) {
        return Err(format!("\"{key}\" has characters that cannot be seen"));
    }
    Ok(Some(text.into()))
}

/// What the client sent, before its references are replaced: a one-time code or
/// a short password could not be recognised after that.
pub(super) fn check_references(sent: &Value) -> Result<(), String> {
    for (key, value) in sent.as_object().into_iter().flatten() {
        if !SECRETS.contains(&key.as_str()) && value.to_string().contains(TAG) {
            return Err(format!("\"{key}\" is not secret, so it cannot be a reference. Secrets belong in \"password\" or \"notes\""));
        }
    }
    Ok(())
}

fn secret(arguments: &Value, key: &str) -> Result<Option<SecretField>, String> {
    let Some(text) = text(arguments, key)? else {
        return Ok(None);
    };
    // All that could be replaced is replaced by now.
    if text.contains(TAG) {
        return Err(format!("The reference in \"{key}\" is not one of this client, or it was changed. Copy it unchanged, with everything between < and >"));
    }
    Ok(Some(SecretField::new(text)))
}

fn yes(arguments: &Value, key: &str) -> Result<Option<bool>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Bool(yes) => Ok(Some(*yes)),
        _ => Err(format!("\"{key}\" has to be true or false")),
    }
}

fn generated(arguments: &Value) -> Result<SecretField, String> {
    let length = match &arguments["length"] {
        Value::Null => PASSWORD_LENGTH,
        length => length
            .as_u64()
            .and_then(|length| usize::try_from(length).ok())
            .ok_or("\"length\" has to be a number")?,
    };
    let symbols = yes(arguments, "symbols")?.unwrap_or(true);
    generate_password(length, symbols).map_err(|e| e.to_string())
}

/// A file on this machine: where it really is, and its content. All that can
/// be wrong with it gives one answer. The user was not asked yet, and a client
/// must not find out what there is on the machine.
async fn file(given: &str) -> Result<(PathBuf, Zeroizing<Vec<u8>>), String> {
    let given = given.trim();
    let path = match given.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .ok_or("There is no home directory")?
            .join(rest),
        None => PathBuf::from(given),
    };
    if !path.is_absolute() {
        return Err("\"file\" has to be a full path, or start with ~/".into());
    }
    // `//server/share` on Windows: looking for it signs in there.
    let start = path.to_string_lossy();
    if start.starts_with("//") || start.starts_with(r"\\") {
        return Err("\"file\" has to be on the user's machine".into());
    }
    let failed = || {
        let most = LARGEST_FILE / 1024;
        format!("The file could not be used. It has to be one that can be read, with content, and of at most {most} KB")
    };
    // The user is shown where links lead to.
    let path = tokio::fs::canonicalize(path).await.map_err(|_| failed())?;
    // Opening a pipe would wait for its other end.
    let found = tokio::fs::metadata(&path).await.map_err(|_| failed())?;
    if !found.is_file() {
        return Err(failed());
    }
    let opened = tokio::fs::File::open(&path).await.map_err(|_| failed())?;
    let mut content = Zeroizing::new(Vec::new());
    opened
        .take(LARGEST_FILE + 1)
        .read_to_end(&mut content)
        .await
        .map_err(|_| failed())?;
    if content.len() as u64 > LARGEST_FILE {
        return Err(failed());
    }
    if content.iter().all(u8::is_ascii_whitespace) {
        return Err(failed());
    }
    Ok((path, content))
}

/// `new`: the kind of a new item.
async fn wanted(arguments: &Value, new: Option<ItemKind>) -> Result<Wanted, String> {
    let given = secret(arguments, "password")?;
    let generate = yes(arguments, "generate_password")?.unwrap_or(false);
    let (password, source) = match given {
        Some(_) if generate => {
            return Err("Use either \"password\" or \"generate_password\"".into())
        }
        Some(given) => (Some(given), Some(PasswordSource::Given)),
        None if generate || new == Some(ItemKind::Login) => {
            (Some(generated(arguments)?), Some(PasswordSource::Generated))
        }
        None => (None, None),
    };
    let mut wanted = Wanted {
        draft: Draft {
            name: shown(arguments, "name")?,
            username: shown(arguments, "username")?,
            url: shown(arguments, "url")?,
            password,
            notes: secret(arguments, "notes")?,
        },
        password: source,
        file: None,
        encoded: false,
    };
    if let Some(path) = text(arguments, "file")? {
        if wanted.draft.notes.is_some() {
            return Err(
                "The content of a file becomes the notes, so use either \"notes\" or \"file\""
                    .into(),
            );
        }
        let (path, content) = file(path).await?;
        wanted.file = Some(show(&path));
        wanted.draft.notes = Some(match std::str::from_utf8(&content) {
            Ok(text) => SecretField::new(text),
            Err(_) => {
                wanted.encoded = true;
                SecretField::new(BASE64.encode(&*content))
            }
        });
    }
    Ok(wanted)
}

fn show(path: &Path) -> String {
    let path = path.to_string_lossy();
    // What Windows puts before a path without links.
    visible(path.strip_prefix(r"\\?\").unwrap_or(&path))
}

/// An item as the user knows it.
fn named(item: &ItemSummary) -> String {
    match &item.username {
        Some(username) => format!("{} ({username})", item.name),
        None => item.name.clone(),
    }
}

impl PasswordServer {
    /// A name, user name or address everybody may see. A password in it, put
    /// there by mistake or to get to see it, is not written.
    fn refuse_secrets(&self, draft: &Draft) -> Result<(), String> {
        let shown = [&draft.name, &draft.username, &draft.url];
        let known = &self.redactor.known;
        if shown.into_iter().flatten().any(|text| known.found_in(text)) {
            return Err("There is a password in the name, user name or address, which are not secret. It belongs in \"password\" or \"notes\"".into());
        }
        Ok(())
    }

    async fn ask_to_write(
        &self,
        requester: &Requester,
        wanted: &Wanted,
        kind: ItemKind,
        existing: Option<&str>,
    ) -> Result<(), String> {
        let state = self.state.upgrade().ok_or(REFUSED)?;
        let draft = &wanted.draft;
        let config = self.connection.config();
        let named = draft.name.clone();
        let details = PasswordWriteDetails {
            id: config.id,
            name: config.name,
            kind: config.kind,
            new: existing.is_none(),
            delete: false,
            note: kind == ItemKind::Note,
            item: existing
                .map(visible)
                .or_else(|| named.clone())
                .unwrap_or_default(),
            renamed: named.filter(|name| existing.is_some_and(|existing| existing != name)),
            username: draft.username.clone(),
            url: draft.url.clone(),
            password: wanted.password,
            notes: draft.notes.is_some() && wanted.file.is_none(),
            file: wanted.file.clone(),
        };
        self.ask(&state, requester, details).await
    }

    async fn ask(
        &self,
        state: &AppState,
        requester: &Requester,
        details: PasswordWriteDetails,
    ) -> Result<(), String> {
        let firewall = state.mcp_gateway.firewall_manager.clone();
        let allowed = firewall
            .request_password_write(
                requester.client_id.clone(),
                requester.client_name.clone(),
                requester.tool.clone(),
                details,
                Connection::ASK_FOR,
            )
            .await;
        allowed.then_some(()).ok_or_else(|| REFUSED.into())
    }

    pub(super) async fn delete(
        &self,
        id: &str,
        requester: Requester,
        ask: bool,
    ) -> Result<Value, String> {
        // What it is called in the vault, which also says that it is there.
        let open = self.connection.keep_open();
        let item = self.connection.item(&requester, id).await;
        let found = item.map_err(|e| self.explain(e))?.summary;
        if ask {
            let state = self.state.upgrade().ok_or(REFUSED)?;
            let config = self.connection.config();
            let details = PasswordWriteDetails {
                id: config.id,
                name: config.name,
                kind: config.kind,
                new: false,
                delete: true,
                note: found.kind == ItemKind::Note,
                item: visible(&named(&found)),
                renamed: None,
                username: None,
                url: None,
                password: None,
                notes: false,
                file: None,
            };
            self.ask(&state, &requester, details).await?;
        }
        drop(open);
        let deleted = self.connection.delete(&requester, id).await;
        deleted.map_err(|e| self.explain(e))?;
        Ok(json!({ "deleted": true, "id": id, "name": found.name }))
    }

    pub(super) async fn create(
        &self,
        arguments: &Value,
        requester: Requester,
        ask: bool,
    ) -> Result<Value, String> {
        let kind = match text(arguments, "kind")? {
            Some("login") => ItemKind::Login,
            Some("note") => ItemKind::Note,
            _ => return Err("\"kind\" has to be \"login\" or \"note\"".into()),
        };
        check_references(arguments)?;
        let wanted = wanted(arguments, Some(kind)).await?;
        let draft = &wanted.draft;
        let name = draft.name.clone().ok_or("\"name\" is missing")?;
        if kind == ItemKind::Note {
            if draft.is_for_login() {
                return Err(
                    "A note has no user name, address or password. Use the kind \"login\"".into(),
                );
            }
            if draft.notes.is_none() {
                return Err("A note needs \"notes\" or \"file\"".into());
            }
        }
        self.refuse_secrets(draft)?;
        if ask {
            self.ask_to_write(&requester, &wanted, kind, None).await?;
        }
        let created = self.connection.create(&requester, kind, draft).await;
        let id = match created {
            Ok(id) => id,
            Err(error) => {
                let hint = "Search for it before you try again";
                return Err(self
                    .not_written(error, hint, &requester, wanted, name)
                    .await);
            }
        };
        self.written("created", requester, wanted, id, kind, name)
            .await
    }

    pub(super) async fn update(
        &self,
        id: &str,
        arguments: &Value,
        requester: Requester,
        ask: bool,
    ) -> Result<Value, String> {
        check_references(arguments)?;
        let wanted = wanted(arguments, None).await?;
        let draft = &wanted.draft;
        if *draft == Draft::default() {
            return Err("There is nothing to change: give what should be different".into());
        }
        self.refuse_secrets(draft)?;
        // What it is called in the vault, not what the client says about it.
        let open = self.connection.keep_open();
        let item = self.connection.item(&requester, id).await;
        let found = item.map_err(|e| self.explain(e))?.summary;
        if found.kind != ItemKind::Login && draft.is_for_login() {
            return Err("Only a login has a user name, an address and a password".into());
        }
        if ask {
            let name = named(&found);
            self.ask_to_write(&requester, &wanted, found.kind, Some(&name))
                .await?;
        }
        drop(open);
        let updated = self.connection.update(&requester, id, draft).await;
        if let Err(error) = updated {
            let hint = "Read it before you try again";
            let id = id.to_string();
            return Err(self.not_written(error, hint, &requester, wanted, id).await);
        }
        self.written(
            "changed",
            requester,
            wanted,
            id.into(),
            found.kind,
            found.name,
        )
        .await
    }

    /// Say why it failed. If it may have been written all the same, its
    /// secrets are redacted like those of any other item, and a password that
    /// was made for it is not lost.
    async fn not_written(
        &self,
        error: lr_passwords::Error,
        hint: &str,
        requester: &Requester,
        wanted: Wanted,
        item: String,
    ) -> String {
        let uncertain = matches!(error, lr_passwords::Error::Failed(_));
        let said = self.explain(error);
        if !uncertain {
            return said;
        }
        let mut text = format!("{said}. It may have been saved all the same. {hint}.");
        let item = wanted.draft.into_item(item, ItemKind::Login, String::new());
        let client = &requester.client_id;
        match self.redactor.item(client, &self.id, &item).await {
            Ok(shown) => {
                let password = shown["fields"]["password"].as_str();
                if let Some(password) = password {
                    text.push_str(&format!(" The password it would have is {password}"));
                }
            }
            Err(error) => tracing::warn!("Secrets that may have been written: {error}"),
        }
        text
    }

    /// What was written, with references in place of its secrets. Those are
    /// redacted everywhere from now on.
    async fn written(
        &self,
        what: &str,
        requester: Requester,
        wanted: Wanted,
        id: String,
        kind: ItemKind,
        name: String,
    ) -> Result<Value, String> {
        let item = wanted.draft.into_item(id.clone(), kind, name);
        let client = &requester.client_id;
        let shown = self.redactor.item(client, &self.id, &item).await;
        let mut answer = shown.map_err(|error| {
            format!("The item was {what}, its id is {id}. Do not do it again. {error}")
        })?;
        answer[what] = json!(true);
        if wanted.encoded {
            answer["hint"] = json!("The file is no text, so the notes have its content as base64");
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn want(arguments: Value, new: Option<ItemKind>) -> Result<Wanted, String> {
        wanted(&arguments, new).await
    }

    #[tokio::test]
    async fn a_login_gets_a_password_nobody_knows() {
        let login = Some(ItemKind::Login);
        let made = want(json!({ "name": " Mail ", "username": "" }), login).await;
        let made = made.unwrap();
        assert_eq!(made.draft.name.as_deref(), Some("Mail"));
        assert_eq!(made.draft.username, None);
        assert_eq!(made.password, Some(PasswordSource::Generated));
        let length = |wanted: &Wanted| {
            let password = wanted.draft.password.as_ref().unwrap();
            password.expose_to_redact().len()
        };
        assert_eq!(length(&made), PASSWORD_LENGTH);
        let made = want(json!({ "length": 40, "symbols": false }), login).await;
        assert_eq!(length(&made.unwrap()), 40);

        // Spaces at its ends belong to a password.
        let given = want(json!({ "password": " own " }), login).await.unwrap();
        assert_eq!(given.password, Some(PasswordSource::Given));
        assert_eq!(given.draft.password, Some(SecretField::new(" own ")));
        let note = want(json!({ "notes": "x" }), Some(ItemKind::Note)).await;
        assert_eq!(note.unwrap().password, None);
        let change = want(json!({ "username": "me" }), None).await.unwrap();
        assert_eq!(change.password, None);
        let change = want(json!({ "generate_password": true }), None).await;
        assert_eq!(change.unwrap().password, Some(PasswordSource::Generated));
    }

    #[tokio::test]
    async fn what_makes_no_sense_is_refused() {
        let reference = format!("<{TAG} id='x'/>");
        let sent = json!({ "password": reference, "notes": reference, "name": "x" });
        assert_eq!(check_references(&sent), Ok(()));
        let sent = json!({ "password": "x", "username": format!("a {reference}") });
        assert!(check_references(&sent).unwrap_err().contains("username"));
        for (arguments, says) in [
            (
                json!({ "password": "a", "generate_password": true }),
                "either",
            ),
            (json!({ "password": 5 }), "has to be text"),
            (json!({ "password": reference }), "not one of this client"),
            (json!({ "notes": format!("a {reference}") }), "not one of"),
            (json!({ "name": "x".repeat(501) }), "too long"),
            (json!({ "generate_password": "yes" }), "true or false"),
            (json!({ "generate_password": true, "length": 3 }), "8 to"),
            (
                json!({ "generate_password": true, "length": "a" }),
                "number",
            ),
            (json!({ "file": "relative" }), "full path"),
            (json!({ "file": "/no/such/file" }), "could not be used"),
            (json!({ "file": "/" }), "could not be used"),
            (json!({ "file": "//server/share/x" }), "user's machine"),
            (json!({ "file": "~///server/share/x" }), "user's machine"),
            (json!({ "name": "a\nb" }), "cannot be seen"),
            (json!({ "username": "a\u{202e}b" }), "cannot be seen"),
            (json!({ "file": "/x", "notes": "x" }), "either"),
        ] {
            let error = want(arguments.clone(), None).await.unwrap_err();
            assert!(error.contains(says), "{arguments}: {error}");
        }
    }

    #[tokio::test]
    async fn files_become_notes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let want = || want(json!({ "file": path }), None);
        std::fs::write(&path, "line 1\nline 2\n").unwrap();
        let text = want().await.unwrap();
        assert_eq!(text.draft.notes, Some(SecretField::new("line 1\nline 2\n")));
        assert!(!text.encoded);
        let real = show(&path.canonicalize().unwrap());
        assert_eq!(text.file, Some(real.clone()));

        std::fs::write(&path, [0xff, 0x00, 0x10]).unwrap();
        let binary = want().await.unwrap();
        assert_eq!(binary.draft.notes, Some(SecretField::new("/wAQ")));
        assert!(binary.encoded);
        std::fs::write(&path, " \n").unwrap();
        assert!(want().await.unwrap_err().contains("could not be used"));
        std::fs::write(&path, vec![b'x'; 64 * 1024 + 1]).unwrap();
        assert!(want().await.unwrap_err().contains("could not be used"));
        #[cfg(unix)]
        {
            // The user sees where a link leads to.
            std::fs::write(&path, "text").unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            let linked = wanted(&json!({ "file": link }), None).await.unwrap();
            assert_eq!(linked.file, Some(real));
        }
    }
}
