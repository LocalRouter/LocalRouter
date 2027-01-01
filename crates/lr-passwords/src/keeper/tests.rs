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
    let error = keeper.unlock(password("no")).await.unwrap_err();
    assert_eq!(error, Error::WrongPassword);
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

fn form(step: Result<SignInStep>) -> Form {
    match step.unwrap() {
        SignInStep::Form(form) => form,
        SignInStep::Done => panic!("it asks for nothing"),
    }
}

async fn answer(keeper: &Keeper, form: &Form, text: &str) -> Result<SignInStep> {
    let value = Zeroizing::new(text.to_string());
    let values = form
        .fields
        .iter()
        .map(|field| (field.key.into(), value.clone()));
    keeper.sign_in(form.id, values.collect()).await
}

#[tokio::test]
async fn approving_the_computer() {
    let (fake, keeper) = setup();
    fake.set("device", "123456");
    let start = || keeper.sign_in("password", values("me@example.com", PASSWORD));
    let first = form(start().await);
    assert_eq!(first.id, "approve");
    let choices: Vec<_> = first.fields[0]
        .choices
        .iter()
        .map(|c| c.0.as_str())
        .collect();
    assert_eq!(choices, ["1", "2", "3"]);
    // Keeper's reason, and another choice.
    let again = form(answer(&keeper, &first, "2").await);
    assert_eq!(again.id, "approve");
    assert!(
        again.description.starts_with("Too many requests."),
        "{again:?}"
    );

    let sent = form(answer(&keeper, &again, "1").await);
    assert_eq!(sent.id, "approved");
    assert!(sent
        .description
        .starts_with("Keeper sent an email to me@example.com"));
    assert!(sent.fields[0].optional);
    let wrong = form(answer(&keeper, &sent, "111111").await);
    assert!(
        wrong.description.starts_with("The code is not correct."),
        "{wrong:?}"
    );
    let waiting = form(answer(&keeper, &wrong, "").await);
    assert!(
        waiting.description.starts_with("Keeper has not seen"),
        "{waiting:?}"
    );
    assert!(!keeper.is_unlocked());
    assert_eq!(
        answer(&keeper, &waiting, "123456").await,
        Ok(SignInStep::Done)
    );
    assert!(keeper.is_unlocked());
    assert_eq!(fake.read("answers"), "2\n1\nc 111111\n\nc 123456\n");

    // Approved somewhere else, such as with the link. An authenticator app is
    // sent nothing.
    for way in ["1", "3"] {
        fake.set("device", "123456");
        let first = form(start().await);
        let next = form(answer(&keeper, &first, way).await);
        assert_eq!(next.id, "approved");
        fake.set("approved", "");
        assert_eq!(answer(&keeper, &next, "").await, Ok(SignInStep::Done));
        std::fs::remove_file(fake.path("approved")).unwrap();
    }
}

#[tokio::test]
async fn two_step_codes() {
    let (fake, keeper) = setup();
    let methods = "TOTP (Google and Microsoft Authenticator)\nWebAuthN (FIDO2 Security Key) k\nSend SMS Code ****12\n";
    fake.set("two_step", methods);
    let start = || keeper.sign_in("password", values("me@example.com", PASSWORD));
    let method = form(start().await);
    let choice = |key: &str, name: &str| (key.to_string(), name.to_string());
    let choices = [
        choice("1", "Authenticator app"),
        choice("3", "Text message ****12"),
    ];
    assert_eq!(method.fields[0].choices, choices);
    let code = form(answer(&keeper, &method, "3").await);
    assert_eq!(code.id, "code");
    let again = form(answer(&keeper, &code, "1").await);
    assert!(
        again.description.starts_with("The code is not correct."),
        "{again:?}"
    );
    assert_eq!(
        answer(&keeper, &again, " 424242 ").await,
        Ok(SignInStep::Done)
    );
    // The method is not asked for twice, and the code is remembered.
    assert_eq!(fake.read("answers"), "3\n30d\n3\n30d\n");
    assert!(keeper.is_unlocked());

    // One that can be used is no choice, and none is a problem.
    fake.set("two_step", "DUO\n");
    assert_eq!(form(start().await).id, "code");
    fake.set("two_step", "WebAuthN (FIDO2 Security Key)\n");
    let error = start().await.unwrap_err().to_string();
    assert!(error.contains("security key"), "{error}");
    fake.set("two_step", "DUO\n");
    fake.set("every_time", "");
    let error = start().await.unwrap_err().to_string();
    assert!(error.contains("a code every time"), "{error}");
}

#[tokio::test]
async fn a_code_is_wanted_again() {
    let (fake, keeper) = signed_in().await;
    fake.set("code_wanted", "");
    assert_eq!(keeper.items().await.unwrap_err(), Error::Locked);
    assert!(!keeper.is_unlocked());

    fake.set("two_step", "DUO\n");
    let error = keeper.unlock(password(PASSWORD)).await.unwrap_err();
    assert!(error.to_string().contains("Password managers"), "{error}");
    let code = form(keeper.start_unlock(password(PASSWORD)).await);
    assert_eq!(answer(&keeper, &code, "424242").await, Ok(SignInStep::Done));
    assert!(keeper.is_unlocked());

    // Cancelled, or never started.
    let code = form(keeper.start_unlock(password(PASSWORD)).await);
    keeper.cancel_sign_in().await;
    let error = answer(&keeper, &code, "424242").await.unwrap_err();
    assert!(error.to_string().contains("Start again"), "{error}");
}

#[tokio::test]
async fn accounts_that_cannot_be_used() {
    for (file, reason) in [("company", "company"), ("locked", "locked")] {
        let (fake, keeper) = setup();
        fake.set(file, "");
        let step = keeper.sign_in("password", values("me@example.com", PASSWORD));
        let error = step.await.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        assert!(!keeper.is_unlocked());
        assert_eq!(keeper.account().await.unwrap_err(), Error::SignedOut);
    }
}

/// Keeper answers an address without an account as any other. Run it with
/// `HOME` set to an empty directory and `KEEPER_CONFIG_STORAGE=file`, so it
/// does not touch the sign-in of the user.
#[tokio::test]
#[ignore = "needs keeper and Keeper's server"]
async fn with_the_real_program() {
    assert_eq!(std::env::var("KEEPER_CONFIG_STORAGE").unwrap(), "file");
    let dir = tempfile::tempdir().unwrap();
    let keeper = Keeper::new(&BTreeMap::new(), dir.path().into());
    let step = keeper.sign_in("password", values("nobody@example.com", PASSWORD));
    let first = form(step.await);
    assert_eq!(first.id, "approve");
    let next = form(answer(&keeper, &first, "3").await);
    eprintln!("{}", next.description);
    assert_eq!(next.id, "approved");
    let wrong = form(answer(&keeper, &next, "123456").await);
    assert!(
        wrong.description.starts_with("The code is not correct."),
        "{wrong:?}"
    );
    keeper.cancel_sign_in().await;
}

/// Keeper's own program, with a made-up account in place of its server.
#[tokio::test]
#[ignore = "needs keeper"]
async fn a_whole_account_with_the_real_program() {
    let found = crate::program::find("keeper").expect("keeper is installed");
    let found = std::fs::read_to_string(found).unwrap();
    let python = found.lines().next().unwrap();
    let script = include_str!("../../tests/simulated_keeper.py");
    let fake = Fake::new("keeper", &format!("{python}\n{script}"));
    let keeper = Keeper::new(&fake.options(&[]), fake.own_dir());

    let first = keeper.sign_in("password", values("me@example.com", PASSWORD));
    let first = form(first.await);
    let sent = form(answer(&keeper, &first, "1").await);
    assert!(
        sent.description.starts_with("Keeper sent an email"),
        "{sent:?}"
    );
    let wrong = form(answer(&keeper, &sent, "1").await);
    assert!(
        wrong.description.starts_with("The code is not correct."),
        "{wrong:?}"
    );
    let method = form(answer(&keeper, &wrong, "123456").await);
    assert_eq!(method.id, "method");
    assert_eq!(method.fields[0].choices[0].1, "Authenticator app phone");
    let code = form(answer(&keeper, &method, "1").await);
    let wrong = form(answer(&keeper, &code, "1").await);
    assert!(
        wrong.description.starts_with("The code is not correct."),
        "{wrong:?}"
    );
    assert_eq!(
        answer(&keeper, &wrong, "424242").await,
        Ok(SignInStep::Done)
    );

    let items = keeper.items().await.unwrap();
    let names: Vec<_> = items.iter().map(|item| item.name.as_str()).collect();
    assert_eq!(names, ["Mail", "Plain"]);
    assert_eq!(items[0].username.as_deref(), Some("me"));
    let secrets = |item: &Item| -> Vec<String> {
        let all = item.secrets();
        all.map(|(_, secret)| secret.expose_to_redact().into())
            .collect()
    };
    let mail = keeper.item(&items[0].id).await.unwrap();
    let totp = "otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP";
    assert_eq!(
        secrets(&mail),
        ["mail password", totp, "hidden value", "a note"]
    );
    assert!(mail.totp.is_some());
    let note = keeper.item(&items[1].id).await.unwrap();
    assert_eq!(secrets(&note), ["a secret note"]);
    let missing = keeper.item("CCCC").await.unwrap_err();
    assert!(matches!(missing, Error::NotFound(_)), "{missing}");

    // From now on the password is enough.
    keeper.lock().await.unwrap();
    let wrong = keeper.start_unlock(password("no")).await;
    assert_eq!(wrong, Err(Error::WrongPassword));
    assert_eq!(
        keeper.start_unlock(password(PASSWORD)).await,
        Ok(SignInStep::Done)
    );

    // It asks that in the middle of everything.
    fake.set("share_request", "");
    let waiting = [
        keeper.items().await.unwrap_err(),
        keeper.start_unlock(password(PASSWORD)).await.unwrap_err(),
    ];
    for error in waiting {
        assert!(error.to_string().contains("wants to share"), "{error}");
    }
    std::fs::remove_file(fake.path("share_request")).unwrap();

    // Keeper wants the code again.
    std::fs::remove_file(fake.path("trusted")).unwrap();
    assert_eq!(keeper.items().await.unwrap_err(), Error::Locked);
    let method = form(keeper.start_unlock(password(PASSWORD)).await);
    assert_eq!(method.id, "method");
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
    fake.set("empty", "");
    assert!(keeper.items().await.unwrap().is_empty());
}
