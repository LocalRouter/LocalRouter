//! Against a program that answers as `pass-cli` does.

use super::*;
use crate::program::tests::Fake;
use crate::{FieldValue, ItemKind};
use ItemKind::{Login, Note};

const PASSCODE: &str = "my own passcode";

fn setup(options: &[(&str, &str)]) -> (Fake, ProtonPass) {
    let fake = Fake::new("pass-cli", include_str!("../../tests/fake-pass-cli.sh"));
    let proton = ProtonPass::new(&fake.options(options), fake.own_dir());
    (fake, proton)
}

fn values(all: &[(&str, &str)]) -> FormValues {
    let all = all.iter();
    all.map(|(key, value)| (key.to_string(), Zeroizing::new(value.to_string())))
        .collect()
}

fn given(text: &str) -> Unlock {
    Unlock::Password(Zeroizing::new(text.into()))
}

async fn signed_in() -> (Fake, ProtonPass) {
    let (fake, proton) = setup(&[]);
    fake.set("browser", "");
    let start = values(&[("passcode", PASSCODE)]);
    proton.sign_in(BROWSER, start).await.unwrap();
    let step = proton.sign_in(WAIT, values(&[])).await.unwrap();
    assert_eq!(step, SignInStep::Done);
    (fake, proton)
}

#[tokio::test]
async fn sign_in_with_the_browser() {
    let (fake, proton) = setup(&[]);
    assert_eq!(proton.account().await.unwrap_err(), Error::SignedOut);
    let short = proton.sign_in(BROWSER, values(&[("passcode", "short")]));
    assert!(short.await.is_err());
    assert!(proton.sign_in(WAIT, values(&[])).await.is_err());

    let start = values(&[("passcode", PASSCODE)]);
    let step = proton.sign_in(BROWSER, start).await.unwrap();
    let SignInStep::Form(form) = step else {
        panic!("it waits for the browser")
    };
    let url = "https://account.proton.me/desktop/login?app=pass#abc";
    assert_eq!((form.id, form.url.as_deref()), (WAIT, Some(url)));
    assert!(!proton.is_unlocked());
    fake.set("browser", "");
    let step = proton.sign_in(WAIT, values(&[])).await.unwrap();
    assert_eq!(step, SignInStep::Done);
    assert!(proton.is_unlocked());
    let account = proton.account().await.unwrap();
    assert_eq!(account.name.as_deref(), Some("me@proton.me"));
    assert_eq!(proton.items().await.unwrap().len(), 4);

    let calls = fake.read("calls");
    assert!(!calls.contains(PASSCODE));
    assert!(calls.lines().all(|call| call.ends_with("token= env 1")));
}

#[tokio::test]
async fn a_sign_in_that_fails() {
    for (file, extra, says) in [
        ("no_plan", "", "Your Proton plan does not include"),
        ("browser", "wrong", "The extra password"),
    ] {
        let (fake, proton) = setup(&[]);
        fake.set("browser", "");
        fake.set(file, "");
        let start = values(&[("passcode", PASSCODE), ("extra_password", extra)]);
        proton.sign_in(BROWSER, start).await.unwrap();
        let error = proton.sign_in(WAIT, values(&[])).await.unwrap_err();
        assert!(error.to_string().starts_with(says), "{error}");
        assert!(!proton.is_unlocked());
        assert_eq!(proton.account().await.unwrap_err(), Error::SignedOut);
    }
    let (_fake, proton) = setup(&[]);
    let start = values(&[("passcode", PASSCODE)]);
    proton.sign_in(BROWSER, start).await.unwrap();
    proton.cancel_sign_in().await;
    assert!(proton.sign_in(WAIT, values(&[])).await.is_err());
}

#[tokio::test]
async fn lock_unlock_and_sign_out() {
    let (fake, proton) = signed_in().await;
    let session = proton.session().unwrap();
    proton.lock().await.unwrap();
    assert!(!proton.is_unlocked() && proton.session().is_none());
    assert_eq!(proton.items().await.unwrap_err(), Error::Locked);

    // `pass-cli` never gets a wrong key: it would sign out.
    let calls = fake.read("calls");
    let wrong = proton.unlock(given("another passcode")).await;
    assert_eq!(wrong.unwrap_err(), Error::WrongPassword);
    assert_eq!(fake.read("calls"), calls);
    proton.unlock(given(PASSCODE)).await.unwrap();
    assert_eq!(proton.items().await.unwrap().len(), 4);

    let again = ProtonPass::new(&fake.options(&[]), fake.own_dir());
    again.resume(session).await.unwrap();
    assert_eq!(again.items().await.unwrap().len(), 4);

    proton.sign_out().await.unwrap();
    assert!(!proton.is_unlocked());
    assert_eq!(proton.account().await.unwrap_err(), Error::SignedOut);
    let signed_out = proton.unlock(given(PASSCODE)).await;
    assert_eq!(signed_out.unwrap_err(), Error::SignedOut);

    // Proton ended the session.
    let (fake, proton) = signed_in().await;
    fake.set("expired", "");
    assert_eq!(proton.items().await.unwrap_err(), Error::SignedOut);
    assert!(!proton.is_unlocked());
    assert_eq!(proton.account().await.unwrap_err(), Error::SignedOut);
}

#[tokio::test]
async fn with_a_token() {
    let (fake, proton) = setup(&[("login", TOKEN_LOGIN)]);
    assert!(proton.account().await.is_ok());
    for wrong in ["right::key", "pst_right", "pst_wrong::key"] {
        let error = proton.unlock(given(wrong)).await.unwrap_err();
        assert_eq!(error, Error::WrongPassword, "{wrong}");
        assert!(!proton.is_unlocked());
    }
    proton.unlock(given(" pst_right::key ")).await.unwrap();
    assert_eq!(proton.items().await.unwrap().len(), 4);
    // It signs in again by itself.
    fake.set("expired", "");
    assert_eq!(proton.items().await.unwrap().len(), 4);
    assert_eq!(proton.session().unwrap().as_str(), "pst_right::key");

    let all = proton.secrets().await.unwrap().len();
    fake.set("agent", "");
    assert_eq!(proton.secrets().await.unwrap().len(), all);
    proton.lock().await.unwrap();
    assert!(!proton.is_unlocked() && proton.session().is_none());
    assert!(!fake.read("calls").contains("pst_right"));
}

#[tokio::test]
async fn locked_while_it_signs_in_again() {
    let (fake, proton) = setup(&[("login", TOKEN_LOGIN)]);
    proton.unlock(given("pst_right::key")).await.unwrap();
    fake.set("slow", "");
    fake.set("expired", "");
    let lock = async {
        fake.gone("expired").await;
        proton.lock().await.unwrap();
    };
    let (items, ()) = tokio::join!(proton.items(), lock);
    assert_eq!(items.unwrap_err(), Error::Locked);
    assert!(!proton.is_unlocked() && proton.session().is_none());
}

#[tokio::test]
async fn items_and_their_secrets() {
    let (fake, proton) = signed_in().await;
    let items = proton.items().await.unwrap();
    let kinds: Vec<_> = items.iter().map(|item| item.kind).collect();
    use ItemKind::{Card, SshKey};
    assert_eq!(kinds, [Login, Note, Card, SshKey]);
    assert_eq!(items[0].id, "share1==/item1==");
    assert_eq!(items[0].folder.as_deref(), Some("Personal/Work/Team"));
    assert_eq!(items[1].folder.as_deref(), Some("Personal"));

    let secrets = |item: &Item| -> Vec<(String, String)> {
        let all = item.secrets();
        all.map(|(name, secret)| (name.into(), secret.expose_to_redact().into()))
            .collect()
    };
    let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
    let mail = proton.item("share1==/item1==").await.unwrap();
    assert_eq!(
        secrets(&mail),
        [
            pair("password", "mail password"),
            pair("totp_seed", "otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP"),
            pair("API token", "plain token"),
            pair("hidden", "hidden value"),
            pair("notes", "a note"),
        ]
    );
    assert!(mail.totp.is_some());
    assert_eq!(mail.summary.id, items[0].id);
    assert_eq!(mail.summary.username.as_deref(), Some("me@example.com"));
    assert_eq!(
        mail.summary.urls,
        ["https://mail.example.com/login", "https://example.com"]
    );
    assert_eq!(mail.attachments, ["codes.txt"]);
    let region = mail.fields.iter().find(|f| f.name == "Region");
    assert_eq!(region.unwrap().value, FieldValue::Text("eu".into()));

    let note = proton.item("share1==/item2").await.unwrap();
    assert_eq!(note.summary.kind, Note);
    assert_eq!(secrets(&note), [pair("notes", "only text")]);
    let card = proton.item("share2/item3").await.unwrap();
    let mut names: Vec<_> = card.secrets().map(|(name, _)| name).collect();
    // In the order of the JSON or of the alphabet, by how serde_json is built.
    names.sort();
    assert_eq!(names, ["number", "pin", "verification number"]);
    let key = proton.item("share2/item4").await.unwrap();
    assert_eq!(
        secrets(&key),
        [
            pair("private key", "PRIVATE"),
            pair("Login: passphrase", "open it"),
        ]
    );

    for id in [
        "",
        "item1",
        "share1==/--help me",
        "share1==/a b",
        "share1==/other",
    ] {
        let error = proton.item(id).await.unwrap_err();
        assert!(matches!(error, Error::NotFound(_)), "{id}: {error}");
    }
    assert!(!fake.read("calls").contains("--help"));
    assert_eq!(proton.secrets().await.unwrap().len(), 11);
}

#[tokio::test]
async fn new_items() {
    let (fake, proton) = signed_in().await;
    let created = || -> Value { serde_json::from_str(&fake.read("created")).unwrap() };
    let mut draft = Draft {
        name: Some("New".into()),
        username: Some("me@example.com".into()),
        url: Some("https://example.com".into()),
        password: Some(crate::SecretField::new("new password")),
        notes: Some(crate::SecretField::new("new note")),
    };
    let id = proton.create(Login, &draft).await.unwrap();
    assert_eq!(id, "share1==/item5==");
    let login = created();
    assert_eq!(login["title"], "New");
    assert_eq!(login["email"], "me@example.com");
    assert_eq!(login["username"], Value::Null);
    assert_eq!(login["password"], "new password");
    assert_eq!(login["urls"], serde_json::json!(["https://example.com"]));
    assert_eq!(login["extra_fields"][0]["value"], "new note");
    draft.username = Some("me".into());
    draft.notes = None;
    proton.create(Login, &draft).await.unwrap();
    assert_eq!(created()["username"], "me");
    assert_eq!(created()["email"], Value::Null);

    let note = Draft {
        name: Some("Key".into()),
        notes: Some(crate::SecretField::new("new note")),
        ..Default::default()
    };
    proton.create(Note, &note).await.unwrap();
    assert_eq!(created()["note"], "new note");
    assert!(proton.update(&id, &draft).await.is_err());
    proton.delete("share1==/item1==").await.unwrap();
    assert!(fake.read("deleted").starts_with("item delete"));
    for bad in ["item1==", "share1==/--help", "share1==/item9"] {
        let error = proton.delete(bad).await.unwrap_err();
        assert!(matches!(error, Error::NotFound(_)), "{bad}: {error}");
    }
    let calls = fake.read("calls");
    assert!(!calls.contains("new password") && !calls.contains("new note"));
    proton.lock().await.unwrap();
    assert_eq!(proton.create(Note, &note).await, Err(Error::Locked));
}
