//! Against the real `bw`, with a made-up account on this machine. Needs `bw`,
//! `node` and `openssl`:
//!
//!     cargo test -p lr-passwords --test real_bw -- --ignored
#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use lr_passwords::{
    Draft, Error, FormValues, ItemKind, PasswordManager, SecretField, SignInStep, Unlock,
};
use zeroize::Zeroizing;

const EMAIL: &str = "me@example.com";
const PASSWORD: &str = "made up master password";

struct World {
    dir: tempfile::TempDir,
    server: Child,
    address: String,
    bw: Arc<dyn PasswordManager>,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn world(asks: &str) -> World {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let made = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        ])
        .args(["-subj", "/CN=localhost"])
        .args(["-addext", "subjectAltName=DNS:localhost"])
        .arg("-keyout")
        .arg(path("key.pem"))
        .arg("-out")
        .arg(path("cert.pem"))
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(made.success());
    let mut server = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/bitwarden-server.mjs"
        ))
        .arg(dir.path())
        .arg(asks)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let program = path("bw");
    let certificate = path("cert.pem");
    let script = format!(
        "#!/bin/sh\nexport NODE_EXTRA_CA_CERTS='{}'\nexec '{}' \"$@\"\n",
        certificate.display(),
        lr_utils::binary::find_binary("bw")
            .expect("bw is installed")
            .display(),
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let options = BTreeMap::from([
        ("program".into(), program.to_string_lossy().into_owned()),
        ("login".into(), "own".into()),
    ]);
    World {
        bw: lr_passwords::create("bitwarden", &options, path("data")).unwrap(),
        address: format!("https://localhost:{}", port.trim()),
        server,
        dir,
    }
}

fn values<const N: usize>(values: [(&str, &str); N]) -> FormValues {
    values
        .into_iter()
        .map(|(key, value)| (key.into(), Zeroizing::new(value.into())))
        .collect()
}

impl World {
    async fn sign_in(&self, password: &str) -> Result<SignInStep, Error> {
        let form = [
            ("server", self.address.as_str()),
            ("email", EMAIL),
            ("password", password),
        ];
        self.bw.sign_in("password", values(form)).await
    }
}

#[tokio::test]
#[ignore = "needs the real bw"]
async fn an_account_from_signing_in_to_signing_out() {
    let w = world("");
    let bw = &w.bw;
    assert_eq!(bw.account().await, Err(Error::SignedOut));
    assert_eq!(w.sign_in("wrong").await, Err(Error::WrongPassword));
    assert_eq!(w.sign_in(PASSWORD).await, Ok(SignInStep::Done));
    let account = bw.account().await.unwrap();
    assert_eq!(account.name.as_deref(), Some(EMAIL));
    assert_eq!(account.server.as_deref(), Some(w.address.as_str()));

    let items = bw.items().await.unwrap();
    let mail = items.iter().find(|item| item.name == "Mail").unwrap();
    assert_eq!(mail.username.as_deref(), Some("me"));
    assert_eq!(mail.folder.as_deref(), Some("Work"));
    assert_eq!(mail.urls, ["https://mail.example.com"]);
    let mail = bw.item(&mail.id).await.unwrap();
    assert!(mail.totp.is_some());
    let mut secrets = Vec::new();
    for item in &items {
        let item = bw.item(&item.id).await.unwrap();
        secrets.extend(item.secrets().map(|(_, secret)| secret.clone()));
    }
    for secret in [
        "Tr0ub4dor&3-made-up",
        "JBSWY3DPEHPK3PXP",
        "made-up-hidden-42",
        "older-made-up-pw",
        "recovery words: alpha beta gamma",
        "token made-up-note-token-9931",
        "4111111111111111",
        "123",
    ] {
        let found = |value: &lr_passwords::SecretField| value.expose_to_redact() == secret;
        assert!(secrets.iter().any(found), "{secret}");
    }
    assert!(secrets
        .iter()
        .any(|value| value.expose_to_redact().contains("OPENSSH PRIVATE KEY")));

    // Another program can go on with the session, and locking ends it.
    let session = bw.session().unwrap();
    bw.lock().await.unwrap();
    assert!(!bw.is_unlocked());
    assert_eq!(bw.items().await.unwrap_err(), Error::Locked);
    assert!(bw.resume(session).await.is_err());
    let unlock = |password: &str| bw.unlock(Unlock::Password(Zeroizing::new(password.into())));
    assert_eq!(unlock("wrong").await, Err(Error::WrongPassword));
    unlock(PASSWORD).await.unwrap();
    let session = bw.session().unwrap();
    bw.resume(session).await.unwrap();
    assert_eq!(bw.items().await.unwrap().len(), items.len());
    // Its data directory has no secret in the clear.
    let stored = std::fs::read_to_string(w.dir.path().join("data/data.json")).unwrap();
    assert!(!stored.contains("made-up") && !stored.contains(PASSWORD));
    bw.sign_out().await.unwrap();
    assert_eq!(bw.account().await, Err(Error::SignedOut));

    let form = [
        ("server", w.address.as_str()),
        ("client_id", "user.1"),
        ("client_secret", "made-up-api-secret"),
        ("password", PASSWORD),
    ];
    let signed_in = bw.sign_in("api_key", values(form)).await;
    assert_eq!(signed_in, Ok(SignInStep::Done));
    assert_eq!(bw.items().await.unwrap().len(), items.len());
}

#[tokio::test]
#[ignore = "needs the real bw"]
async fn codes_are_asked_for() {
    for (asks, right) in [("steps", "123456"), ("device", "654321")] {
        let w = world(asks);
        for (given, works) in [("000000", false), (right, true)] {
            let SignInStep::Form(form) = w.sign_in(PASSWORD).await.unwrap() else {
                panic!("{asks}: no code was asked for");
            };
            assert_eq!(form.fields[0].key, "code", "{asks}");
            let step = w.bw.sign_in(form.id, values([("code", given)])).await;
            assert_eq!(step == Ok(SignInStep::Done), works, "{asks}: {step:?}");
        }
        assert!(!w.bw.items().await.unwrap().is_empty());
    }
}

#[tokio::test]
#[ignore = "needs the real bw"]
async fn items_are_added_and_changed() {
    let w = world("");
    let bw = &w.bw;
    w.sign_in(PASSWORD).await.unwrap();
    let all = |item: &lr_passwords::Item| -> Vec<(String, String)> {
        let secrets = item.secrets();
        secrets
            .map(|(name, secret)| (name.into(), secret.expose_to_redact().into()))
            .collect()
    };
    let pair = |name: &str, value: &str| (name.to_string(), value.to_string());

    let draft = Draft {
        name: Some("New login".into()),
        username: Some("somebody".into()),
        url: Some("https://new.example.com/login".into()),
        password: Some(SecretField::new("made-up-new-password")),
        notes: Some(SecretField::new("line 1\nline \u{1f511}")),
    };
    let id = bw.create(ItemKind::Login, &draft).await.unwrap();
    let item = bw.item(&id).await.unwrap();
    assert_eq!(item.summary.name, "New login");
    assert_eq!(item.summary.username.as_deref(), Some("somebody"));
    assert_eq!(item.summary.urls, ["https://new.example.com/login"]);
    let (password, notes) = ("made-up-new-password", "line 1\nline \u{1f511}");
    assert_eq!(
        all(&item),
        [pair("password", password), pair("notes", notes)]
    );

    let key = "-----BEGIN PRIVATE KEY-----\n".to_string() + &"made+up/".repeat(400);
    let note = Draft {
        name: Some("New note".into()),
        notes: Some(SecretField::new(key.as_str())),
        ..Default::default()
    };
    let note = bw.create(ItemKind::Note, &note).await.unwrap();
    let note = bw.item(&note).await.unwrap();
    assert_eq!(note.summary.kind, ItemKind::Note);
    assert_eq!(all(&note), [pair("notes", &key)]);

    // Nothing else of an item changes, and the old password is kept.
    let items = bw.items().await.unwrap();
    assert!(items.iter().any(|item| item.id == id));
    let mail = items.iter().find(|item| item.name == "Mail").unwrap();
    let before = bw.item(&mail.id).await.unwrap();
    let change = Draft {
        password: Some(SecretField::new("made-up-changed")),
        ..Default::default()
    };
    bw.update(&mail.id, &change).await.unwrap();
    let after = bw.item(&mail.id).await.unwrap();
    assert_eq!(after.summary, before.summary);
    assert!(after.totp.is_some());
    assert!(all(&after).contains(&pair("passkey", "made-up-passkey")));
    let mut expected = all(&before);
    expected[0].1 = "made-up-changed".into();
    let old = expected.iter().position(|(name, _)| name == "old_password");
    let old = old.unwrap();
    expected.insert(old, pair("old_password", "Tr0ub4dor&3-made-up"));
    expected[old + 1].0 = "old_password (2)".into();
    assert_eq!(all(&after), expected);

    bw.delete(&id).await.unwrap();
    let items = bw.items().await.unwrap();
    assert!(items.iter().all(|item| item.id != id));

    // The server got none of it in the clear.
    let sent = std::fs::read_to_string(w.dir.path().join("requests")).unwrap();
    assert_eq!(sent.lines().count(), 3);
    assert!(!sent.contains("made") && !sent.contains("New login"));
}
