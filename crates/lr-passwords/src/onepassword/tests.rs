//! Against a program that answers as `op` does.

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::{FieldValue, ItemKind};

struct Setup {
    dir: tempfile::TempDir,
    op: OnePassword,
}

fn setup(options: &[(&str, &str)]) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("op");
    std::fs::write(&program, include_str!("../../tests/fake-op.sh")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut all = BTreeMap::from([("program".into(), program.to_string_lossy().into_owned())]);
    for (key, value) in options {
        all.insert((*key).into(), (*value).into());
    }
    Setup {
        op: OnePassword::new(&all),
        dir,
    }
}

impl Setup {
    fn set(&self, file: &str, text: &str) {
        std::fs::write(self.dir.path().join(file), text).unwrap();
    }
    fn unset(&self, file: &str) {
        std::fs::remove_file(self.dir.path().join(file)).unwrap();
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default()
    }
}

fn token(text: &str) -> Unlock {
    Unlock::Password(Zeroizing::new(text.into()))
}

#[tokio::test]
async fn through_the_app() {
    let s = setup(&[]);
    let op = &s.op;
    let account = op.account().await.unwrap();
    assert_eq!(account.name.as_deref(), Some("me@example.com"));
    assert_eq!(account.server.as_deref(), Some("my.1password.com"));
    assert!(op.unlocks_with_app() && op.asks_for().is_none());
    assert_eq!(op.items().await.unwrap_err(), Error::Locked);

    s.set("refuses", "");
    assert!(matches!(
        op.unlock(Unlock::App).await,
        Err(Error::Refused(_))
    ));
    assert!(!op.is_unlocked());
    s.unset("refuses");
    op.unlock(Unlock::App).await.unwrap();

    let items = op.items().await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id, "vault1/item1");
    assert_eq!(items[0].username.as_deref(), Some("me"));
    assert_eq!(items[0].urls, ["https://mail.example.com/login"]);
    assert_eq!(items[0].folder.as_deref(), Some("Private"));
    // Part of the card number is no user name.
    assert_eq!((items[1].kind, &items[1].username), (ItemKind::Card, &None));

    op.lock().await.unwrap();
    assert!(!op.is_unlocked());
    assert!(s.calls().contains("signout --format=json --account=USER1"));
    // Somebody ended the session of the program.
    op.unlock(Unlock::App).await.unwrap();
    assert_eq!(op.items().await.unwrap_err(), Error::Locked);
    assert!(s
        .calls()
        .lines()
        .all(|call| call.ends_with("token= app=true")));
}

#[tokio::test]
async fn items_and_their_secrets() {
    let s = setup(&[]);
    s.op.unlock(Unlock::App).await.unwrap();
    let item = s.op.item("vault1/item1").await.unwrap();
    let secrets: Vec<_> = item
        .secrets()
        .map(|(name, secret)| (name, secret.expose_to_redact()))
        .collect();
    assert_eq!(
        secrets,
        [
            ("password", "mail password"),
            ("earlier password", "older password"),
            ("notes", "a note"),
            ("Extra: API token", "plain token"),
            ("hidden", "hidden value"),
            ("totp_seed", "otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP"),
        ]
    );
    assert!(item.totp.is_some());
    assert_eq!(item.attachments, ["codes.txt"]);
    let region = item.fields.iter().find(|f| f.name == "Extra: Region");
    assert_eq!(region.unwrap().value, FieldValue::Text("eu".into()));

    let card = s.op.item("vault2/item2").await.unwrap();
    let names: Vec<_> = card.secrets().map(|(name, _)| name).collect();
    assert_eq!(names, ["number", "verification number"]);

    for id in ["", "item1", "vault1/--help", "vault1/a b", "vault1/other"] {
        let error = s.op.item(id).await.unwrap_err();
        assert!(matches!(error, Error::NotFound(_)), "{id}: {error}");
    }
    assert!(!s.calls().contains("--help"));

    let all = s.op.secrets().await.unwrap();
    assert_eq!(all.len(), 8);
    assert!(all.iter().any(|(id, name, secret)| id == "vault2/item2"
        && name == "number"
        && secret.expose_to_redact() == "4111111111111111"));
}

#[tokio::test]
async fn one_of_several_accounts() {
    let s = setup(&[]);
    s.set("accounts", "2");
    let Error::Failed(text) = s.op.account().await.unwrap_err() else {
        panic!("one was chosen");
    };
    assert!(text.contains("me@work.example at team.1password.com"));
    for chosen in ["me@work.example", "https://Team.1password.com/", "ACCOUNT2"] {
        let s = setup(&[("account", chosen)]);
        s.set("accounts", "2");
        let account = s.op.account().await.unwrap();
        assert_eq!(account.server.as_deref(), Some("team.1password.com"));
        s.op.unlock(Unlock::App).await.unwrap();
        s.op.items().await.unwrap();
        assert!(s
            .calls()
            .contains("item list --format=json --account=USER2"));
    }
}

#[tokio::test]
async fn without_the_integration_of_the_app() {
    let s = setup(&[]);
    s.set("accounts", "0");
    assert_eq!(s.op.account().await, Err(Error::SignedOut));
    let error = s.op.sign_in("app", FormValues::new()).await.unwrap_err();
    assert!(error.to_string().contains("Integrate with 1Password CLI"));
    s.set("accounts", "1");
    let step = s.op.sign_in("app", FormValues::new()).await;
    assert_eq!(step, Ok(SignInStep::Done));
    assert!(s.op.is_unlocked());
}

#[tokio::test]
async fn through_a_service_account() {
    let s = setup(&[("login", "service_account"), ("account", "ignored")]);
    let op = &s.op;
    assert!(!op.unlocks_with_app() && op.asks_for().is_some());
    assert!(op.account().await.is_ok());
    assert_eq!(
        op.unlock(token("password")).await,
        Err(Error::WrongPassword)
    );
    assert_eq!(
        op.unlock(token("ops_wrong")).await,
        Err(Error::WrongPassword)
    );
    assert!(!op.is_unlocked() && op.session().is_none());
    op.unlock(token(" ops_right\n")).await.unwrap();
    assert_eq!(op.items().await.unwrap().len(), 2);
    assert!(!s.calls().contains("--account") && !s.calls().contains("ops_"));
    let session = op.session().unwrap();
    op.lock().await.unwrap();
    assert_eq!(op.items().await.unwrap_err(), Error::Locked);
    op.resume(session).await.unwrap();
    assert!(!op.secrets().await.unwrap().is_empty());
}

#[tokio::test]
async fn never_locking_leaves_it_to_the_app() {
    let s = setup(&[]);
    s.op.unlock(Unlock::App).await.unwrap();
    let session = s.op.session().unwrap();
    let after_a_restart = setup(&[]);
    after_a_restart.op.resume(session).await.unwrap();
    assert_eq!(after_a_restart.op.items().await.unwrap().len(), 2);
}

#[tokio::test]
async fn new_items() {
    for (options, unlock) in [
        (&[][..], Unlock::App),
        (&[("login", "service_account")][..], token("ops_right")),
    ] {
        let s = setup(options);
        let draft = Draft {
            name: Some("New".into()),
            username: Some("me".into()),
            url: Some("https://example.com".into()),
            password: Some(crate::SecretField::new("new password")),
            notes: Some(crate::SecretField::new("new note")),
        };
        let locked = s.op.create(ItemKind::Login, &draft).await;
        assert_eq!(locked, Err(Error::Locked));
        s.op.unlock(unlock).await.unwrap();
        let id = s.op.create(ItemKind::Login, &draft).await.unwrap();
        assert_eq!(id, "vault1/item3");
        let created = || -> Value {
            let text = std::fs::read_to_string(s.dir.path().join("created")).unwrap();
            serde_json::from_str(&text).unwrap()
        };
        let login = created();
        assert_eq!(login["category"], "LOGIN");
        assert_eq!(login["urls"][0]["href"], "https://example.com");
        // It is read as it was written.
        let read = items::item(&login);
        assert_eq!(read.summary.username.as_deref(), Some("me"));
        let secrets: Vec<_> = read.secrets().map(|(name, _)| name).collect();
        assert_eq!(secrets, ["password", "notes"]);

        let note = Draft {
            name: Some("Key".into()),
            notes: Some(crate::SecretField::new("new note")),
            ..Default::default()
        };
        s.op.create(ItemKind::Note, &note).await.unwrap();
        assert_eq!(created()["category"], "SECURE_NOTE");
        assert_eq!(created()["fields"][0]["value"], "new note");
        assert!(s.op.update(&id, &draft).await.is_err());
        for bad in ["item1", "vault1/--archive"] {
            let result = s.op.delete(bad).await;
            assert!(matches!(result, Err(Error::NotFound(_))), "{bad}");
        }
        s.op.delete("vault1/item1").await.unwrap();
        let deleted = std::fs::read_to_string(s.dir.path().join("deleted")).unwrap();
        assert!(deleted.starts_with("item delete item1 --vault=vault1 "));
        let calls = s.calls();
        assert!(!calls.contains("new password") && !calls.contains("new note"));
        let created = calls.lines().find(|call| call.starts_with("item create"));
        let in_vault = created.unwrap().contains("--vault=vault1");
        assert_eq!(in_vault, !options.is_empty());
    }
}
