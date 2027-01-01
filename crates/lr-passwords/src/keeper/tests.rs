//! Against a program that answers as Commander does.

use super::*;
use crate::program::tests::Fake;
use crate::{FieldValue, ItemKind};

const PASSWORD: &str = "the  'right' password";

fn setup() -> (Fake, Keeper) {
    let fake = Fake::new("keeper", include_str!("../../tests/fake-keeper.sh"));
    let keeper = Keeper::new(&fake.options(&[]), fake.own_dir());
    (fake, keeper)
}

fn values(email: &str, password: &str) -> FormValues {
    let value = |text: &str| Zeroizing::new(text.to_string());
    BTreeMap::from([
        ("email".into(), value(email)),
        ("password".into(), value(password)),
    ])
}

async fn signed_in() -> (Fake, Keeper) {
    let (fake, keeper) = setup();
    let values = values("Me@example.com", PASSWORD);
    let step = keeper.sign_in("password", values).await.unwrap();
    assert_eq!(step, SignInStep::Done);
    (fake, keeper)
}

fn password(text: &str) -> Unlock {
    Unlock::Password(Zeroizing::new(text.into()))
}

#[tokio::test]
async fn sign_in_lock_and_sign_out() {
    let (_fake, keeper) = setup();
    assert_eq!(keeper.account().await.unwrap_err(), Error::SignedOut);
    for (email, wrong) in [
        ("me@example.com", "no"),
        ("me", PASSWORD),
        ("me@example.com x", PASSWORD),
    ] {
        let result = keeper.sign_in("password", values(email, wrong)).await;
        assert!(result.is_err() && !keeper.is_unlocked(), "{email} {wrong}");
    }

    let (fake, keeper) = signed_in().await;
    let account = keeper.account().await.unwrap();
    assert_eq!(account.name.as_deref(), Some("me@example.com"));
    assert!(keeper.is_unlocked());
    keeper.lock().await.unwrap();
    assert!(!keeper.is_unlocked() && keeper.session().is_none());
    assert_eq!(keeper.items().await.unwrap_err(), Error::Locked);
    // Although Commander needs no password any more.
    fake.set("persistent", "");
    let error = keeper.unlock(password("no")).await.unwrap_err();
    assert!(error.to_string().contains("keeper login"), "{error}");
    assert!(!keeper.is_unlocked());
    keeper.unlock(password(PASSWORD)).await.unwrap();

    let again = Keeper::new(&fake.options(&[]), fake.own_dir());
    again.resume(keeper.session().unwrap()).await.unwrap();
    assert!(again.is_unlocked());

    keeper.sign_out().await.unwrap();
    assert!(!keeper.is_unlocked());
    assert_eq!(keeper.account().await.unwrap_err(), Error::SignedOut);
    assert!(!fake.read("calls").contains("right"));
}

#[test]
fn json_between_other_output() {
    let text = "Logging in\n{\n  \"a\": 1\n}\n[not json\n[1,\n2]\n{\"b\": 2}";
    let values = json_values(text);
    let values: Vec<_> = values.iter().map(Value::to_string).collect();
    assert_eq!(values, ["{\"a\":1}", "[1,2]", "{\"b\":2}"]);
}

#[tokio::test]
async fn items_and_their_secrets() {
    let (fake, keeper) = signed_in().await;
    let items = keeper.items().await.unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].id, "-mail");
    assert_eq!(items[0].username.as_deref(), Some("me"));
    assert_eq!(items[0].urls, ["https://mail.example.com/login"]);
    assert_eq!(items[1].username, None);
    assert_eq!(items[1].urls, ["https://old.example.com"]);
    assert_eq!((items[2].kind, &items[2].username), (ItemKind::Card, &None));

    let secrets = |item: &Item| -> Vec<(String, String)> {
        let all = item.secrets();
        all.map(|(name, secret)| (name.into(), secret.expose_to_redact().into()))
            .collect()
    };
    let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
    let mail = keeper.item("-mail").await.unwrap();
    assert_eq!(
        secrets(&mail),
        [
            pair("password", "mail password"),
            pair("totp_seed", "otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP"),
            pair("API token", "plain token"),
            pair("hidden", "hidden value"),
            pair("securityQuestion: answer", "Rex"),
            pair("notes", "a note"),
        ]
    );
    assert!(mail.totp.is_some());
    assert_eq!(mail.summary.folder.as_deref(), Some("/Work/Team"));
    let text = |item: &Item, name: &str| {
        let field = item.fields.iter().find(|field| field.name == name);
        field.map(|field| field.value.clone())
    };
    let is = |text: &str| Some(FieldValue::Text(text.into()));
    assert_eq!(text(&mail, "Region"), is("eu"));
    assert_eq!(text(&mail, "url"), is("https://mail.example.com/login"));
    assert_eq!(text(&mail, "fileRef"), None);

    let card = keeper.item("card").await.unwrap();
    let names: Vec<_> = card.secrets().map(|(name, _)| name).collect();
    assert_eq!(
        names,
        [
            "paymentCard: cardNumber",
            "paymentCard: cardSecurityCode",
            "pinCode"
        ]
    );
    let old = keeper.item("old").await.unwrap();
    assert_eq!(
        secrets(&old),
        [
            pair("password", "old password"),
            pair("totp_seed", "otpauth://totp/Old?secret=JBSWY3DPEHPK3PXP"),
            pair("Recovery code", "recover"),
        ]
    );
    assert_eq!(text(&old, "Color"), is("red"));
    assert_eq!(old.attachments, ["codes.txt"]);

    for id in ["", "a b", "other"] {
        let error = keeper.item(id).await.unwrap_err();
        assert!(matches!(error, Error::NotFound(_)), "{id}: {error}");
    }
    assert_eq!(keeper.secrets().await.unwrap().len(), 12);
    // Not all of them is worse than an error.
    fake.set("broken", "");
    assert!(keeper.secrets().await.is_err());
    fake.set("empty", "");
    assert!(keeper.items().await.unwrap().is_empty());
    assert!(keeper.secrets().await.unwrap().is_empty());
}
