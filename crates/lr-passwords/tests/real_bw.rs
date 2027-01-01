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

use lr_passwords::{Error, FormValues, PasswordManager, SignInStep, Unlock};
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
    let secrets = bw.secrets().await.unwrap();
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
        let found = |(_, _, value): &lr_passwords::VaultSecret| value.expose_to_redact() == secret;
        assert!(secrets.iter().any(found), "{secret}");
    }
    assert!(secrets
        .iter()
        .any(|(_, _, value)| value.expose_to_redact().contains("OPENSSH PRIVATE KEY")));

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
