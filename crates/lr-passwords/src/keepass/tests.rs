//! Against files that KeePassXC 2.8 wrote, and some made here.

use ::keepass::config::KdfConfig;
use ::keepass::db::Value;

use super::*;
use crate::FieldValue;

const FILE: &[u8] = include_bytes!("../../tests/keepassxc.kdbx");
const WITH_KEY: &[u8] = include_bytes!("../../tests/keepassxc-key-file.kdbx");
const KEY: &[u8] = include_bytes!("../../tests/keepassxc-key-file.keyx");
const MAIL: &str = "00000000-0000-0000-0000-000000000011";

struct Setup {
    dir: tempfile::TempDir,
    keepass: KeePass,
}

fn setup(file: &[u8], key: Option<&[u8]>) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    std::fs::write(path("test.kdbx"), file).unwrap();
    let text = |name: &str| path(name).to_string_lossy().into_owned();
    let mut options = BTreeMap::from([("file".to_string(), text("test.kdbx"))]);
    if let Some(key) = key {
        std::fs::write(path("test.key"), key).unwrap();
        options.insert("key_file".into(), text("test.key"));
    }
    Setup {
        keepass: KeePass::new(&options),
        dir,
    }
}

fn password(text: &str) -> Unlock {
    Unlock::Password(Zeroizing::new(text.into()))
}

fn secrets(item: &Item) -> Vec<(&str, &str)> {
    let secrets = item.secrets();
    secrets
        .map(|(name, secret)| (name, secret.expose_to_redact()))
        .collect()
}

#[tokio::test]
async fn a_file_of_keepassxc() {
    let s = setup(FILE, None);
    let keepass = &s.keepass;
    let account = keepass.account().await.unwrap();
    assert!(account.name.unwrap().ends_with("test.kdbx"));
    assert_eq!(keepass.items().await.unwrap_err(), Error::Locked);
    assert_eq!(
        keepass.unlock(password("wrong")).await,
        Err(Error::WrongPassword)
    );
    assert!(!keepass.is_unlocked());
    keepass.unlock(password("right")).await.unwrap();

    let mut items = keepass.items().await.unwrap();
    items.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = items.iter().map(|item| item.name.as_str()).collect();
    // Not what is in the recycle bin.
    assert_eq!(names, ["Mail", "Only a note", "Same login"]);
    let mail = &items[0];
    assert_eq!(mail.id, MAIL);
    assert_eq!(mail.username.as_deref(), Some("me"));
    assert_eq!(mail.urls, ["https://mail.example.com/login"]);
    assert_eq!(mail.folder.as_deref(), Some("Work/Servers"));
    assert_eq!((items[1].kind, &items[1].folder), (ItemKind::Note, &None));
    assert_eq!(items[2].username.as_deref(), Some("me"));

    let mail = keepass.item(MAIL).await.unwrap();
    let seed = "otpauth://totp/Mail:me?secret=JBSWY3DPEHPK3PXP&period=30&digits=6";
    assert_eq!(
        secrets(&mail),
        [
            ("password", "mail password"),
            ("notes", "a note"),
            ("totp_seed", seed),
            ("API token", "plain token"),
            ("Door", "hidden value"),
            ("earlier password", "older password"),
        ]
    );
    assert!(mail.totp.is_some());
    assert_eq!(mail.attachments, ["codes.txt"]);
    let region = mail.fields.iter().find(|field| field.name == "Region");
    assert_eq!(region.unwrap().value, FieldValue::Text("eu".into()));

    let same = keepass.item(&items[2].id).await.unwrap();
    assert_eq!(secrets(&same), [("password", "mail password")]);
    let note = keepass.item(&items[1].id).await.unwrap();
    assert!(note.totp.is_some());
    for id in ["", "00000000-0000-0000-0000-000000000014"] {
        assert!(matches!(keepass.item(id).await, Err(Error::NotFound(_))));
    }
    let all = keepass.secrets().await.unwrap();
    let found = |text: &str| all.iter().any(|(_, _, s)| s.expose_to_redact() == text);
    assert!(found("older password") && !found("deleted password"));

    keepass.lock().await.unwrap();
    assert_eq!(keepass.item(MAIL).await.unwrap_err(), Error::Locked);
}

#[tokio::test]
async fn with_a_key_file() {
    let s = setup(WITH_KEY, None);
    let wrong = s.keepass.unlock(password("right")).await;
    assert_eq!(wrong, Err(Error::WrongPassword));
    let s = setup(WITH_KEY, Some(KEY));
    s.keepass.unlock(password("right")).await.unwrap();
    assert_eq!(s.keepass.items().await.unwrap().len(), 3);

    // The session has a hash instead of the password.
    let session = s.keepass.session().unwrap();
    assert!(!session.contains("right"));
    s.keepass.lock().await.unwrap();
    assert!(s.keepass.session().is_none());
    for bad in ["", "00", &"é".repeat(32), &"00".repeat(32)] {
        let resumed = s.keepass.resume(Zeroizing::new(bad.into())).await;
        assert!(resumed.is_err() && !s.keepass.is_unlocked(), "{bad}");
    }
    s.keepass.resume(session).await.unwrap();
    assert_eq!(s.keepass.items().await.unwrap().len(), 3);
}

/// A file with one entry, quick to open.
fn made(title: &str, password: &str) -> Vec<u8> {
    let mut database = Database::new();
    database.config.kdf_config = KdfConfig::Aes { rounds: 100 };
    let mut root = database.root_mut();
    let mut entry = root.add_entry();
    entry.set(fields::TITLE, Value::unprotected(title));
    entry.set(fields::PASSWORD, Value::protected("made up"));
    let mut bytes = Vec::new();
    let key = DatabaseKey::new().with_password(password);
    database.save(&mut bytes, key).unwrap();
    bytes
}

/// Programs fill in `{REF:…}`. What it stands for is as secret as where it is.
#[tokio::test]
async fn a_reference_does_not_show_a_secret() {
    let mut database = Database::new();
    database.config.kdf_config = KdfConfig::Aes { rounds: 100 };
    let mut root = database.root_mut();
    let mut entry = root.add_entry();
    entry.set(fields::TITLE, Value::unprotected("Real"));
    entry.set(fields::USERNAME, Value::unprotected("me"));
    entry.set(fields::PASSWORD, Value::protected("the password"));
    let id = entry.id().uuid().simple().to_string().to_uppercase();
    let to = |field: &str| Value::unprotected(format!("{{REF:{field}@I:{id}}}"));
    let mut entry = root.add_entry();
    entry.set(fields::TITLE, to("P"));
    entry.set(fields::USERNAME, to("P"));
    entry.set(fields::URL, to("P"));
    entry.set("Region", to("P"));
    entry.set("Owner", to("U"));
    let mut entry = root.add_entry();
    entry.set(fields::TITLE, Value::unprotected("Fine"));
    entry.set(fields::USERNAME, to("U"));
    entry.set(fields::PASSWORD, to("P"));
    let mut bytes = Vec::new();
    let key = DatabaseKey::new().with_password("right");
    database.save(&mut bytes, key).unwrap();

    let s = setup(&bytes, None);
    s.keepass.unlock(password("right")).await.unwrap();
    let items = s.keepass.items().await.unwrap();
    let shown = serde_json::to_string(&items).unwrap();
    assert!(!shown.contains("the password"), "{shown}");
    let named = |start: &str| items.iter().find(|item| item.name.starts_with(start));
    let item = s.keepass.item(&named("{REF").unwrap().id).await.unwrap();
    let same = "the password";
    assert_eq!(secrets(&item), [("username", same), ("Region", same)]);
    let owner = item.fields.iter().find(|field| field.name == "Owner");
    assert_eq!(owner.unwrap().value, FieldValue::Text("me".into()));
    let item = s.keepass.item(&named("Fine").unwrap().id).await.unwrap();
    assert_eq!(item.summary.username.as_deref(), Some("me"));
    assert_eq!(secrets(&item), [("password", same)]);
}

#[tokio::test]
async fn a_file_that_changes() {
    let s = setup(&made("first", "right"), None);
    let file = s.dir.path().join("test.kdbx");
    let names = || async {
        let items = s.keepass.items().await?;
        let names = items.into_iter().map(|item| item.name);
        Ok::<_, Error>(names.collect::<Vec<_>>())
    };
    s.keepass.unlock(password("right")).await.unwrap();
    assert_eq!(names().await.unwrap(), ["first"]);
    std::fs::write(&file, made("the second", "right")).unwrap();
    assert_eq!(names().await.unwrap(), ["the second"]);
    // Half written, or gone for a moment: what was read still counts.
    std::fs::write(&file, b"half").unwrap();
    assert_eq!(names().await.unwrap(), ["the second"]);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(names().await.unwrap(), ["the second"]);
    assert!(s.keepass.account().await.is_err());
    // With another password it is locked.
    std::fs::write(&file, made("the third one", "changed")).unwrap();
    assert_eq!(names().await.unwrap_err(), Error::Locked);
    assert!(!s.keepass.is_unlocked());
}

#[tokio::test]
async fn what_is_no_database() {
    let s = setup(b"not a database", None);
    let error = s.keepass.unlock(password("right")).await.unwrap_err();
    assert!(matches!(error, Error::Failed(_)), "{error}");
    let none = KeePass::new(&BTreeMap::new());
    assert!(none.account().await.is_err());
}
