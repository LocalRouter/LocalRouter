//! Against a program that answers as `bw` does.

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::SecretField;

const FAKE: &str = include_str!("../../tests/fake-bw.sh");

struct Setup {
    dir: tempfile::TempDir,
    bitwarden: Bitwarden,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("bw");
    std::fs::write(&program, FAKE).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let options = BTreeMap::from([
        (
            "program".to_string(),
            program.to_string_lossy().into_owned(),
        ),
        ("login".to_string(), OWN_LOGIN.to_string()),
    ]);
    let bitwarden = Bitwarden::new(&options, dir.path().join("data"));
    Setup { dir, bitwarden }
}

fn values(values: &[(&str, &str)]) -> FormValues {
    values
        .iter()
        .map(|(key, value)| (key.to_string(), Zeroizing::new(value.to_string())))
        .collect()
}

fn login(email: &str) -> FormValues {
    values(&[
        ("server", "vault.example.com"),
        ("email", email),
        ("password", "right"),
    ])
}

fn password(text: &str) -> Unlock {
    Unlock::Password(Zeroizing::new(text.into()))
}

impl Setup {
    /// What the program was called with.
    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("data/calls")).unwrap_or_default()
    }
}

#[test]
fn the_sign_in_is_separate_unless_told_otherwise() {
    let separate = |login: Option<&str>| {
        let login = login.map(|login| ("login".to_string(), login.to_string()));
        let options = login.into_iter().collect();
        Bitwarden::new(&options, "/data".into()).data_dir.is_some()
    };
    assert!(separate(None) && separate(Some(OWN_LOGIN)));
    assert!(!separate(Some(SHARED_LOGIN)));
    let kind = kind();
    assert_eq!(kind.options[0].choices[0].0, OWN_LOGIN);
}

#[tokio::test]
async fn signing_in_reading_and_locking() {
    let s = setup();
    let bw = &s.bitwarden;
    assert_eq!(bw.account().await, Err(Error::SignedOut));
    assert_eq!(bw.unlock(password("right")).await, Err(Error::SignedOut));

    let wrong = values(&[("email", "me@example.com"), ("password", "wrong")]);
    assert_eq!(
        bw.sign_in("password", wrong).await,
        Err(Error::WrongPassword)
    );
    assert_eq!(
        bw.sign_in("password", login("me@example.com")).await,
        Ok(SignInStep::Done)
    );
    assert!(bw.is_unlocked());
    let account = bw.account().await.unwrap();
    assert_eq!(account.name.as_deref(), Some("me@example.com"));
    assert_eq!(account.server.as_deref(), Some("https://vault.example.com"));
    let again = bw.sign_in("password", login("other@example.com")).await;
    assert!(matches!(again, Err(Error::Failed(_))));

    let items = bw.items().await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].folder.as_deref(), Some("Work"));
    bw.items().await.unwrap();
    assert_eq!(s.calls().matches("sync").count(), 1, "not each time");
    let item = bw.item("11111111-aaaa").await.unwrap();
    let secrets: Vec<_> = item.secrets().collect();
    assert_eq!(
        secrets,
        [
            ("password", &SecretField::new("first password")),
            ("notes", &SecretField::new("a note"))
        ]
    );
    for bad in ["missing-0", "", "--help", "22222222"] {
        let result = bw.item(bad).await;
        assert!(matches!(result, Err(Error::NotFound(_))), "{bad}");
    }

    // Another LocalRouter with the same session.
    let session = bw.session().unwrap();
    bw.resume(session.clone()).await.unwrap();
    bw.lock().await.unwrap();
    assert!(!bw.is_unlocked());
    assert_eq!(bw.items().await, Err(Error::Locked));
    assert_eq!(bw.resume(session).await, Err(Error::Locked));

    // "old" is answered as versions before 2026 do.
    for wrong in ["wrong", "old"] {
        let result = bw.unlock(password(wrong)).await;
        assert_eq!(result, Err(Error::WrongPassword), "{wrong}");
    }
    bw.unlock(password("right")).await.unwrap();
    bw.sign_out().await.unwrap();
    assert_eq!(bw.account().await, Err(Error::SignedOut));

    let calls = s.calls();
    for secret in ["right", "wrong", "session-"] {
        assert!(!calls.contains(secret), "{secret} was an argument");
    }
}

#[tokio::test]
async fn codes_on_the_way() {
    let s = setup();
    let bw = &s.bitwarden;
    let form = |step: SignInStep| match step {
        SignInStep::Form(form) => form,
        SignInStep::Done => panic!("done"),
    };
    let first = form(
        bw.sign_in("password", login("steps@example.com"))
            .await
            .unwrap(),
    );
    assert_eq!(first.id, "method");
    assert_eq!(first.fields[0].choices[1].1, "Email");
    let second = form(
        bw.sign_in("method", values(&[("method", "2")]))
            .await
            .unwrap(),
    );
    assert_eq!(
        (second.id, second.title.as_str()),
        ("code", "Two-step login")
    );
    let third = form(
        bw.sign_in("code", values(&[("code", " 123456 ")]))
            .await
            .unwrap(),
    );
    assert_eq!((third.id, third.title.as_str()), ("code", "New device"));
    assert_eq!(
        bw.sign_in("code", values(&[("code", "777777")])).await,
        Ok(SignInStep::Done)
    );
    assert!(bw.is_unlocked());
}

#[tokio::test]
async fn a_wrong_code_or_a_cancelled_sign_in_ends_it() {
    let s = setup();
    let bw = &s.bitwarden;
    bw.sign_in("password", login("steps@example.com"))
        .await
        .unwrap();
    bw.sign_in("method", values(&[("method", "1")]))
        .await
        .unwrap();
    let wrong = bw.sign_in("code", values(&[("code", "000000")])).await;
    assert!(matches!(wrong, Err(Error::Failed(_))), "{wrong:?}");
    let ended = bw.sign_in("code", values(&[("code", "123456")])).await;
    assert!(matches!(ended, Err(Error::Failed(_))));

    bw.sign_in("password", login("steps@example.com"))
        .await
        .unwrap();
    bw.cancel_sign_in().await;
    let ended = bw.sign_in("method", values(&[("method", "1")])).await;
    assert!(matches!(ended, Err(Error::Failed(_))));
    assert!(!bw.is_unlocked());
}

#[tokio::test]
async fn an_api_key_needs_the_master_password_too() {
    let s = setup();
    let key = |secret: &str, password: &str| {
        values(&[
            ("client_id", "user.1"),
            ("client_secret", secret),
            ("password", password),
        ])
    };
    let bw = &s.bitwarden;
    let wrong = bw.sign_in("api_key", key("wrong", "right")).await;
    assert!(matches!(wrong, Err(Error::Failed(_))));
    assert_eq!(
        bw.sign_in("api_key", key("api secret", "right")).await,
        Ok(SignInStep::Done)
    );
    assert!(bw.is_unlocked());
    assert!(!s.calls().contains("api secret"));
}

#[tokio::test]
async fn the_app_unlocks_it_or_not() {
    let s = setup();
    let bw = &s.bitwarden;
    bw.sign_in("password", login("me@example.com"))
        .await
        .unwrap();
    bw.lock().await.unwrap();
    let no = bw.unlock(Unlock::App).await;
    assert!(matches!(&no, Err(Error::Failed(text)) if text.contains("app")));
    std::fs::write(s.dir.path().join("data/app"), "").unwrap();
    bw.unlock(Unlock::App).await.unwrap();
    assert_eq!(bw.items().await.unwrap().len(), 2);
}

#[tokio::test]
async fn its_own_data_is_only_for_this_user() {
    let s = setup();
    let _ = s.bitwarden.account().await;
    let mode = std::fs::metadata(s.dir.path().join("data"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[tokio::test]
async fn new_and_changed_items() {
    let s = setup();
    let bw = &s.bitwarden;
    bw.sign_in("password", login("me@example.com"))
        .await
        .unwrap();
    let written = || -> Value {
        let text = std::fs::read_to_string(s.dir.path().join("data/written")).unwrap();
        serde_json::from_str(&text).unwrap()
    };
    let draft = Draft {
        name: Some("New".into()),
        username: Some("me".into()),
        url: Some("https://example.com".into()),
        password: Some(SecretField::new("new \u{1f511} password")),
        notes: None,
    };
    let id = bw.create(ItemKind::Login, &draft).await.unwrap();
    assert_eq!(id, "33333333-cccc");
    let item = written();
    assert_eq!((&item["type"], &item["name"]), (&1.into(), &"New".into()));
    assert_eq!(item["login"]["password"], "new \u{1f511} password");
    assert_eq!(item["login"]["uris"][0]["uri"], "https://example.com");

    let note = Draft {
        name: Some("Key".into()),
        notes: Some(SecretField::new("new note")),
        ..Default::default()
    };
    bw.create(ItemKind::Note, &note).await.unwrap();
    let item = written();
    assert_eq!(
        (&item["type"], &item["notes"]),
        (&2.into(), &"new note".into())
    );
    assert_eq!(item["secureNote"]["type"], 0);

    // The rest of an item stays as it is, and it is fetched again before.
    let change = Draft {
        password: Some(SecretField::new("newer password")),
        ..Default::default()
    };
    let syncs = s.calls().matches("sync").count();
    bw.update("11111111-aaaa", &change).await.unwrap();
    assert_eq!(s.calls().matches("sync").count(), syncs + 1);
    let item = written();
    assert_eq!(item["login"]["password"], "newer password");
    assert_eq!(item["login"]["username"], "me");
    assert_eq!(item["notes"], "a note");
    assert_eq!(item["folderId"], "f");
    for bad in ["22222222", "--help"] {
        let result = bw.update(bad, &change).await;
        assert!(matches!(result, Err(Error::NotFound(_))), "{bad}");
    }
    bw.delete("11111111-aaaa").await.unwrap();
    assert!(s.calls().contains("delete item 11111111-aaaa"));
    assert!(!s.calls().contains("--permanent"));
    for bad in ["33333333", "--permanent"] {
        let result = bw.delete(bad).await;
        assert!(matches!(result, Err(Error::NotFound(_))), "{bad}");
    }
    assert!(!s.calls().contains("password\"") && !s.calls().contains("new"));
    bw.lock().await.unwrap();
    assert_eq!(bw.create(ItemKind::Login, &draft).await, Err(Error::Locked));
}

#[test]
fn an_address_takes_the_place_of_the_first() {
    let draft = Draft {
        url: Some("https://new.example".into()),
        ..Default::default()
    };
    let uris = |item: Value| items::with_draft(item, &draft)["login"]["uris"].clone();
    let two = serde_json::json!({ "login": { "uris": [
        { "uri": "https://old.example", "match": 3 }, { "uri": "https://other.example" },
    ] } });
    assert_eq!(
        uris(two),
        serde_json::json!([
            { "uri": "https://new.example", "match": 3 }, { "uri": "https://other.example" },
        ])
    );
    let none = serde_json::json!({ "login": { "uris": null } });
    assert_eq!(uris(none)[0]["uri"], "https://new.example");
}
