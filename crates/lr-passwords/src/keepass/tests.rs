//! Against what `keepassxc-cli` of KeePassXC 2.8 answers with.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};

use super::*;
use crate::program::tests::Fake;
use crate::{FieldValue, ItemKind};

const SCRIPT: &str = include_str!("../../tests/fake-keepassxc-cli.sh");
const FILE: &str = include_str!("../../tests/keepassxc.xml");
const MAIL: &str = "00000000-0000-0000-0000-000000000011";

fn setup(file: &str) -> (Fake, KeePass) {
    let fake = Fake::new(PROGRAM, SCRIPT);
    fake.set("test.kdbx", file);
    let options = fake.options(&[("file", &fake.path("test.kdbx"))]);
    let keepass = KeePass::new(&options, fake.own_dir());
    (fake, keepass)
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
async fn what_the_program_says() {
    let (_fake, keepass) = setup(FILE);
    reads_everything(&keepass).await;
}

/// With `KEEPASSXC_CLI` set to where the real one is:
/// `cargo test -p lr-passwords --lib keepass -- --ignored`
#[tokio::test]
#[ignore = "needs keepassxc-cli"]
async fn with_the_real_program() {
    let program = std::env::var("KEEPASSXC_CLI").unwrap_or_default();
    let dir = tempfile::tempdir().unwrap();
    let text = |file: PathBuf| file.to_string_lossy().into_owned();
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let open = |file: &str, key_file: &str| {
        let key_file = (!key_file.is_empty()).then(|| text(tests.join(key_file)));
        let options = [
            ("program", program.clone()),
            ("file", text(tests.join(file))),
            ("key_file", key_file.unwrap_or_default()),
        ];
        let options = options.map(|(key, value)| (key.to_string(), value));
        KeePass::new(&options.into(), dir.path().join("own"))
    };
    reads_everything(&open("keepassxc.kdbx", "")).await;
    let file = "keepassxc-key-file.kdbx";
    let wrong = open(file, "").unlock(password("right")).await;
    assert_eq!(wrong, Err(Error::WrongPassword));
    let keepass = open(file, "keepassxc-key-file.keyx");
    keepass.unlock(password("right")).await.unwrap();
    assert_eq!(keepass.items().await.unwrap().len(), 3);
    let no_database = open("keepassxc.xml", "").unlock(password("right")).await;
    assert!(
        matches!(no_database, Err(Error::Failed(_))),
        "{no_database:?}"
    );
}

async fn reads_everything(keepass: &KeePass) {
    let account = keepass.account().await.unwrap();
    assert!(account.name.unwrap().contains(".kdbx"));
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

/// A file with these entries: the names and values of their fields.
fn made(entries: &[&[(&str, &str)]]) -> String {
    let mut xml = String::from("<KeePassFile><Meta/><Root><Group><Name>Root</Name>");
    for (at, fields) in entries.iter().enumerate() {
        let id = BASE64.encode([at as u8; 16]);
        xml += &format!("<Entry><UUID>{id}</UUID>");
        for (name, value) in *fields {
            xml += &format!("<String><Key>{name}</Key><Value>{value}</Value></String>");
        }
        xml += "</Entry>";
    }
    xml + "</Group></Root></KeePassFile>"
}

#[tokio::test]
async fn with_a_key_file() {
    let (fake, keepass) = setup(FILE);
    fake.set("key", "the key");
    let wrong = keepass.unlock(password("right")).await;
    assert_eq!(wrong, Err(Error::WrongPassword));
    let options = fake.options(&[
        ("file", &fake.path("test.kdbx")),
        ("key_file", &fake.path("key")),
    ]);
    let keepass = KeePass::new(&options, fake.own_dir());
    keepass.unlock(password("right")).await.unwrap();
    assert_eq!(keepass.items().await.unwrap().len(), 3);
    assert!(!fake.read("calls").contains("right"));
}

#[tokio::test]
async fn it_opens_again_after_a_restart() {
    let (_fake, keepass) = setup(FILE);
    assert!(keepass.session().is_none());
    keepass.unlock(password("right")).await.unwrap();
    let session = keepass.session().unwrap();
    keepass.lock().await.unwrap();
    assert!(keepass.session().is_none());
    for bad in ["", "wrong", "right\nmore", "right\n"] {
        let resumed = keepass.resume(Zeroizing::new(bad.into())).await;
        assert_eq!(resumed, Err(Error::WrongPassword), "{bad}");
    }
    keepass.resume(session).await.unwrap();
    assert!(keepass.is_unlocked());
}

/// Programs fill in `{REF:…}`. What it stands for is as secret as where it is.
#[tokio::test]
async fn a_reference_does_not_show_a_secret() {
    let id = "00".repeat(16);
    let (to_password, to_username) = (format!("{{REF:P@I:{id}}}"), format!("{{REF:U@I:{id}}}"));
    let file = made(&[
        &[
            ("Title", "Real"),
            ("UserName", "me"),
            ("Password", "the password"),
        ],
        &[
            ("Title", &to_password),
            ("UserName", &to_password),
            ("URL", &to_password),
            ("Region", &to_password),
            ("Owner", &to_username),
        ],
        &[
            ("Title", "Fine"),
            ("UserName", &to_username),
            ("Password", &to_password),
        ],
    ]);
    let (_fake, keepass) = setup(&file);
    keepass.unlock(password("right")).await.unwrap();
    let items = keepass.items().await.unwrap();
    let shown = serde_json::to_string(&items).unwrap();
    assert!(!shown.contains("the password"), "{shown}");
    let item = keepass.item(&items[1].id).await.unwrap();
    let same = "the password";
    assert_eq!(secrets(&item), [("username", same), ("Region", same)]);
    let owner = item.fields.iter().find(|field| field.name == "Owner");
    assert_eq!(owner.unwrap().value, FieldValue::Text("me".into()));
    let item = keepass.item(&items[2].id).await.unwrap();
    assert_eq!(item.summary.username.as_deref(), Some("me"));
    assert_eq!(secrets(&item), [("password", same)]);
}

#[tokio::test]
async fn a_file_that_changes() {
    let (fake, keepass) = setup(&made(&[&[("Title", "first")]]));
    let names = || async {
        let items = keepass.items().await?;
        let names = items.into_iter().map(|item| item.name);
        Ok::<_, Error>(names.collect::<Vec<_>>())
    };
    keepass.unlock(password("right")).await.unwrap();
    assert_eq!(names().await.unwrap(), ["first"]);
    // The program is not asked again for what it has said.
    assert_eq!(fake.read("calls").lines().count(), 1);
    fake.set("test.kdbx", &made(&[&[("Title", "the second")]]));
    assert_eq!(names().await.unwrap(), ["the second"]);
    // Half written, or gone for a moment: what was read still counts.
    fake.set("test.kdbx", "half");
    assert_eq!(names().await.unwrap(), ["the second"]);
    std::fs::remove_file(fake.path("test.kdbx")).unwrap();
    assert_eq!(names().await.unwrap(), ["the second"]);
    assert!(keepass.account().await.is_err());
    // With another password it is locked.
    fake.set("test.kdbx", &made(&[&[("Title", "the third one")]]));
    fake.set("password", "changed");
    assert_eq!(names().await.unwrap_err(), Error::Locked);
    assert!(!keepass.is_unlocked());
}

#[tokio::test]
async fn what_cannot_be_opened() {
    let (fake, keepass) = setup("not a database");
    let error = keepass.unlock(password("right")).await.unwrap_err();
    let text = "\"keepassxc-cli\": Error while reading the database: Not a KeePass database.";
    assert_eq!(error.to_string(), text);
    fake.set("test.kdbx", "<KeePassFile> cut off");
    let error = keepass.unlock(password("right")).await.unwrap_err();
    assert!(matches!(error, Error::Failed(_)), "{error}");
    for file in ["", "missing.kdbx", "."] {
        let options = fake.options(&[("file", &fake.path(file))]);
        let keepass = KeePass::new(&options, fake.own_dir());
        assert!(matches!(keepass.account().await, Err(Error::Failed(_))));
    }
    let none = [("program".to_string(), "/nowhere/keepassxc-cli".to_string())];
    let keepass = KeePass::new(&none.into(), fake.own_dir());
    let error = keepass.account().await.unwrap_err();
    assert!(matches!(error, Error::NotInstalled(_)), "{error}");
}
