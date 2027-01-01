//! Against a program that answers as `lpass` does.

use super::*;
use crate::program::tests::Fake;
use crate::{FieldValue, ItemKind};

fn setup() -> (Fake, LastPass) {
    let fake = Fake::new("lpass", include_str!("../../tests/fake-lpass.sh"));
    let lastpass = LastPass::new(&fake.options(&[]), fake.own_dir());
    (fake, lastpass)
}

fn values(email: &str, password: &str) -> FormValues {
    let value = |text: &str| Zeroizing::new(text.to_string());
    BTreeMap::from([
        ("email".into(), value(email)),
        ("password".into(), value(password)),
    ])
}

fn code(text: &str) -> FormValues {
    BTreeMap::from([("code".into(), Zeroizing::new(text.to_string()))])
}

fn password(text: &str) -> Unlock {
    Unlock::Password(Zeroizing::new(text.into()))
}

#[tokio::test]
async fn sign_in_lock_and_sign_out() {
    let (fake, lastpass) = setup();
    assert_eq!(lastpass.account().await.unwrap_err(), Error::SignedOut);
    let wrong = lastpass.sign_in(SIGN_IN, values("me@example.com", "no"));
    assert_eq!(wrong.await.unwrap_err(), Error::WrongPassword);
    assert!(!lastpass.is_unlocked());

    let right = lastpass.sign_in(SIGN_IN, values(" me@example.com ", "the password"));
    assert_eq!(right.await.unwrap(), SignInStep::Done);
    let account = lastpass.account().await.unwrap();
    assert_eq!(account.name.as_deref(), Some("me@example.com"));
    assert_eq!(lastpass.items().await.unwrap().len(), 4);

    lastpass.lock().await.unwrap();
    assert!(!lastpass.is_unlocked() && lastpass.session().is_none());
    assert_eq!(lastpass.items().await.unwrap_err(), Error::Locked);
    let wrong = lastpass.unlock(password("no")).await;
    assert_eq!(wrong.unwrap_err(), Error::WrongPassword);
    assert!(!lastpass.is_unlocked());
    lastpass.unlock(password("the password")).await.unwrap();

    // After a restart.
    let again = LastPass::new(&fake.options(&[]), fake.own_dir());
    again.resume(lastpass.session().unwrap()).await.unwrap();
    assert!(again.is_unlocked());

    lastpass.sign_out().await.unwrap();
    assert!(!lastpass.is_unlocked());
    assert_eq!(lastpass.account().await.unwrap_err(), Error::SignedOut);
    let signed_out = lastpass.unlock(password("the password")).await;
    assert_eq!(signed_out.unwrap_err(), Error::SignedOut);

    let calls = fake.read("calls");
    assert!(!calls.contains("the password"));
    assert!(calls.lines().all(|call| call.ends_with("agent=1 askpass=")));
}

#[tokio::test]
async fn sign_in_with_a_code() {
    let (fake, lastpass) = setup();
    fake.set("code", "");
    let start = || lastpass.sign_in(SIGN_IN, values("me@example.com", "the password"));
    let step = start().await.unwrap();
    assert!(matches!(step, SignInStep::Form(form) if form.id == CODE));
    let wrong = lastpass.sign_in(CODE, code("000000")).await.unwrap_err();
    assert_eq!(wrong, Error::Failed("The code is not correct".into()));
    // It starts again with the password.
    assert!(lastpass.sign_in(CODE, code("123456")).await.is_err());
    start().await.unwrap();
    let step = lastpass.sign_in(CODE, code(" 123456 ")).await.unwrap();
    assert_eq!(step, SignInStep::Done);

    start().await.unwrap();
    lastpass.cancel_sign_in().await;
    assert!(lastpass.sign_in(CODE, code("123456")).await.is_err());
}

#[tokio::test]
async fn a_session_that_ended_is_renewed() {
    let (fake, lastpass) = setup();
    let values = values("me@example.com", "the password");
    lastpass.sign_in(SIGN_IN, values).await.unwrap();
    fake.set("expired", "");
    assert_eq!(lastpass.items().await.unwrap().len(), 4);

    // Not if that takes more than the password.
    fake.set("expired", "");
    fake.set("code", "");
    assert_eq!(lastpass.items().await.unwrap_err(), Error::SignedOut);
    assert!(!lastpass.is_unlocked());
    assert_eq!(lastpass.account().await.unwrap_err(), Error::SignedOut);
}

#[tokio::test]
async fn locked_while_it_signs_in_again() {
    let (fake, lastpass) = setup();
    let values = values("me@example.com", "the password");
    lastpass.sign_in(SIGN_IN, values).await.unwrap();
    fake.set("slow", "");
    fake.set("expired", "");
    let lock = async {
        fake.gone("expired").await;
        lastpass.lock().await.unwrap();
    };
    let (items, ()) = tokio::join!(lastpass.items(), lock);
    assert_eq!(items.unwrap_err(), Error::Locked);
    assert!(!lastpass.is_unlocked() && lastpass.session().is_none());
}

#[tokio::test]
async fn items_and_their_secrets() {
    let (fake, lastpass) = setup();
    let values = values("me@example.com", "the password");
    lastpass.sign_in(SIGN_IN, values).await.unwrap();

    let items = lastpass.items().await.unwrap();
    let kinds: Vec<_> = items.iter().map(|item| item.kind).collect();
    use ItemKind::*;
    assert_eq!(kinds, [Login, Card, SshKey, Note]);
    assert_eq!(items[0].urls, ["https://mail.example.com/login"]);
    assert_eq!(items[0].username.as_deref(), Some("me"));
    assert_eq!(items[0].folder.as_deref(), Some("Work/Team"));
    assert_eq!(items[1].folder.as_deref(), Some("Shared-Us"));
    assert!(items[1].urls.is_empty());

    let secrets = |item: &Item| -> Vec<(String, String)> {
        let all = item.secrets();
        all.map(|(name, secret)| (name.into(), secret.expose_to_redact().into()))
            .collect()
    };
    let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
    // It asks for the password a second time.
    let mail = lastpass.item("101").await.unwrap();
    assert_eq!(
        secrets(&mail),
        [pair("password", "mail password"), pair("notes", "a note")]
    );
    let card = lastpass.item("102").await.unwrap();
    assert_eq!(
        secrets(&card),
        [
            pair("Number", "4111111111111111"),
            pair("Security Code", "123"),
            pair("notes", "first: line\nsecond line"),
        ]
    );
    let name = card.fields.iter().find(|f| f.name == "Name on Card");
    assert_eq!(name.unwrap().value, FieldValue::Text("M E".into()));
    let key = lastpass.item("103").await.unwrap();
    let key = secrets(&key);
    assert_eq!(key[0], pair("Passphrase", "open it"));
    assert_eq!(key[1].0, "Private Key");
    assert!(key[1].1.starts_with("-----BEGIN") && key[1].1.ends_with("PRIVATE KEY-----"));
    assert!(key[1].1.contains("\nProc-Type: 4,ENCRYPTED\n\nAAAA\n"));
    assert_eq!(key.len(), 2);

    for id in ["", "Mail", "--all", "999"] {
        let error = lastpass.item(id).await.unwrap_err();
        assert!(matches!(error, Error::NotFound(_)), "{id}: {error}");
    }
    assert!(!fake.read("calls").contains("--all"));
    assert_eq!(lastpass.secrets().await.unwrap().len(), 8);
}
