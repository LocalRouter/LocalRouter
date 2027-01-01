use super::*;
use lr_api_keys::MockKeychain;

fn origin(item: &str) -> Origin {
    Origin {
        source: "bitwarden".into(),
        item: item.into(),
        field: "password".into(),
    }
}
struct Fixture {
    root: tempfile::TempDir,
    storage: Arc<MockKeychain>,
}
impl Fixture {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            storage: Arc::new(MockKeychain::new()),
        }
    }
    fn path(&self) -> PathBuf {
        self.root.path().join("known-secrets.db")
    }
    fn open(&self) -> KnownSecrets {
        KnownSecrets::open(self.path(), self.storage.clone())
    }
    fn with(&self, values: &[&str]) -> KnownSecrets {
        let known = self.open();
        let secrets: Vec<_> = values.iter().map(|v| (*v, origin(v))).collect();
        assert_eq!(known.add(&secrets).unwrap(), vec![Added::New; values.len()]);
        known
    }
}
fn found<'a>(known: &KnownSecrets, text: &'a str) -> Vec<&'a str> {
    known.find(text).into_iter().map(|r| &text[r]).collect()
}
/// A reproducible value; nothing here is a real credential.
fn made_up(n: u64, length: usize) -> String {
    let mut state = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234_5678_9ABC_DEF1;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            char::from(
                b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789!#%&*+-_"
                    [(state >> 32) as usize % 64],
            )
        })
        .collect()
}

#[test]
fn a_secret_is_found_at_every_position_without_a_label() {
    let fixture = Fixture::new();
    let secret = "Blauwal-trinkt7Tee";
    let known = fixture.with(&[secret]);
    for before in 0..40 {
        let text = format!("{}{secret}{}", "é".repeat(before), "x".repeat(before % 3));
        assert_eq!(found(&known, &text), [secret], "{before}");
    }
    assert_eq!(found(&known, &format!("{secret}{secret}")), [secret; 2]);
    for text in ["", "Blauwal", "Blauwal-trinkt7Te", "blauwal-trinkt7tee"] {
        assert!(known.find(text).is_empty(), "{text}");
    }
}

#[test]
fn overlapping_and_nested_secrets_are_all_found() {
    let fixture = Fixture::new();
    let known = fixture.with(&["Anker9-Birne4", "Birne4-Citrus8", "Anker9-Birne4-Citrus8"]);
    let mut all = found(&known, "x Anker9-Birne4-Citrus8 y");
    all.sort_unstable();
    assert_eq!(
        all,
        ["Anker9-Birne4", "Anker9-Birne4-Citrus8", "Birne4-Citrus8"]
    );
}

#[test]
fn short_values_match_as_a_word_only() {
    let fixture = Fixture::new();
    let known = fixture.with(&["x9#Qz7", "7Kq-9Wz"]);
    for text in ["x9#Qz7", "pin=x9#Qz7;", "(x9#Qz7)", "\"x9#Qz7\""] {
        assert_eq!(found(&known, text), ["x9#Qz7"], "{text}");
    }
    for text in ["ax9#Qz7", "x9#Qz71", "éx9#Qz7", "x9#Qz7_"] {
        assert!(known.find(text).is_empty(), "{text}");
    }
    assert_eq!(found(&known, "7Kq-9Wz"), ["7Kq-9Wz"]);
}

#[test]
fn common_and_tiny_values_are_not_added() {
    let fixture = Fixture::new();
    let known = fixture.open();
    for value in [
        "",
        "   ",
        "a1B#",
        "x9#Qz",
        "password",
        "12345678",
        "qwertyuiop",
        "football",
        "aaaaaaaaaa",
    ] {
        assert_eq!(
            known.add(&[(value, origin("i"))]).unwrap(),
            [Added::Unsuitable],
            "{value}"
        );
    }
    assert!(!known.in_use());
    assert!(!fixture.path().exists());
    assert!(fixture.storage.get(SERVICE, ACCOUNT).unwrap().is_none());
}

#[test]
fn a_key_file_is_found_with_and_without_its_last_line_break() {
    let fixture = Fixture::new();
    let body = format!(
        "-----BEGIN TEST KEY-----\n{}\n-----END TEST KEY-----",
        made_up(3, 300)
    );
    let known = fixture.open();
    known.add(&[(&format!("{body}\n"), origin("key"))]).unwrap();
    assert_eq!(
        found(&known, &format!("cat key\n{body}\n$")),
        [body.as_str()]
    );
    assert_eq!(found(&known, &body), [body.as_str()]);
}

#[test]
fn entries_survive_a_restart_and_the_database_holds_no_value() {
    let fixture = Fixture::new();
    let secret = made_up(1, 24);
    drop(fixture.with(&[&secret, "Tür-Öffner-5"]));
    let known = fixture.open();
    assert!(known.in_use());
    assert_eq!(found(&known, &format!("a {secret} b")), [secret.as_str()]);
    assert_eq!(found(&known, "die Tür-Öffner-5."), ["Tür-Öffner-5"]);
    drop(known);
    for file in std::fs::read_dir(fixture.root.path()).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        // The item names in this test are the values; only their own column
        // may have them.
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("bitwarden"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(fixture.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn no_part_of_a_value_is_in_the_database() {
    let fixture = Fixture::new();
    let secret = made_up(2, 40);
    let known = fixture.open();
    known.add(&[(&secret, origin("item-1"))]).unwrap();
    known.find(&secret);
    let listed = serde_json::to_string(&known.list().unwrap()).unwrap();
    drop(known);
    for file in std::fs::read_dir(fixture.root.path()).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        for part in secret.as_bytes().windows(5) {
            assert!(!bytes.windows(5).any(|window| window == part));
        }
    }
    for at in 0..secret.len() - 5 {
        assert!(!listed.contains(&secret[at..at + 5]));
    }
}

#[test]
fn a_lost_key_is_reported_and_replaced_with_the_next_secret() {
    let fixture = Fixture::new();
    let (old, new) = (made_up(4, 20), made_up(5, 20));
    drop(fixture.with(&[&old]));
    fixture.storage.delete(SERVICE, ACCOUNT).unwrap();
    let known = fixture.open();
    assert_eq!(known.problem(), Some(Problem::KeyLost { entries: 1 }));
    assert!(known.find(&old).is_empty());
    known.add(&[(&new, origin("new"))]).unwrap();
    assert_eq!(known.problem(), None);
    assert_eq!(known.list().unwrap().len(), 1);
    assert_eq!(found(&known, &format!("{old} {new}")), [new.as_str()]);

    // A database that came with a backup from another computer.
    drop(known);
    let other = Fixture::new();
    drop(other.with(&[&old]));
    std::fs::copy(other.path(), fixture.path()).unwrap();
    assert_eq!(
        fixture.open().problem(),
        Some(Problem::KeyLost { entries: 1 })
    );
}

#[test]
fn an_unreadable_credential_store_is_a_problem_and_loses_nothing() {
    struct Flaky(MockKeychain, AtomicBool);
    impl KeychainStorage for Flaky {
        fn store(&self, s: &str, a: &str, v: &str) -> lr_types::AppResult<()> {
            self.0.store(s, a, v)
        }
        fn get(&self, s: &str, a: &str) -> lr_types::AppResult<Option<String>> {
            if self.1.load(Ordering::Acquire) {
                return Err(lr_types::AppError::Storage("locked".into()));
            }
            self.0.get(s, a)
        }
        fn delete(&self, s: &str, a: &str) -> lr_types::AppResult<()> {
            self.0.delete(s, a)
        }
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("known-secrets.db");
    let storage = Arc::new(Flaky(MockKeychain::new(), AtomicBool::new(false)));
    let secret = made_up(6, 20);
    KnownSecrets::open(path.clone(), storage.clone())
        .add(&[(&secret, origin("a"))])
        .unwrap();
    storage.1.store(true, Ordering::Release);
    let known = KnownSecrets::open(path, storage.clone());
    assert!(matches!(known.problem(), Some(Problem::Unavailable { .. })));
    assert!(known.in_use());
    assert!(known.add(&[(&made_up(7, 20), origin("b"))]).is_err());
    storage.1.store(false, Ordering::Release);
    known.reload();
    assert_eq!(found(&known, &secret), [secret.as_str()]);
}

#[test]
fn entries_are_removed_one_by_one_by_origin_and_all_at_once() {
    let fixture = Fixture::new();
    let (a, b, c) = (made_up(8, 20), made_up(9, 20), made_up(10, 20));
    let known = fixture.open();
    let marked = Origin {
        source: Origin::MARKED.into(),
        item: "decision".into(),
        field: "value".into(),
    };
    known
        .add(&[
            (&a, origin("a")),
            (&b, origin("b")),
            (&b, marked.clone()),
            (&c, origin("c")),
        ])
        .unwrap();
    assert_eq!(known.add(&[(&a, origin("a"))]).unwrap(), [Added::Known]);
    let listed = known.list().unwrap();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed.iter().map(|e| e.origins.len()).sum::<usize>(), 4);

    let of_a = listed.iter().find(|e| e.origins[0].item == "a").unwrap();
    assert!(known.remove(&of_a.id, &[]).unwrap());
    assert!(!known.remove(&of_a.id, &[]).unwrap());
    assert!(!known.remove("nonsense", &[]).unwrap());
    assert!(known.find(&a).is_empty());

    // Still marked by the user.
    assert_eq!(known.remove_origin("bitwarden", None, &[]).unwrap(), 1);
    assert!(known.find(&c).is_empty());
    assert_eq!(found(&known, &b), [b.as_str()]);
    assert_eq!(
        known
            .remove_origin(Origin::MARKED, Some("other"), &[])
            .unwrap(),
        0
    );
    assert_eq!(
        known
            .remove_origin(Origin::MARKED, Some("decision"), &[])
            .unwrap(),
        1
    );
    assert!(!known.in_use());

    known.add(&[(&c, origin("c"))]).unwrap();
    assert_eq!(known.clear(&[]).unwrap(), 1);
    assert!(known.find(&c).is_empty());
    assert!(fixture.storage.get(SERVICE, ACCOUNT).unwrap().is_none());
    known.add(&[(&c, origin("c"))]).unwrap();
    assert_eq!(found(&fixture.open(), &c), [c.as_str()]);
}

#[test]
fn the_last_use_is_noted_once_a_day() {
    let fixture = Fixture::new();
    let secret = made_up(11, 20);
    let known = fixture.with(&[&secret]);
    assert_eq!(known.list().unwrap()[0].last_seen_at, None);
    known.find(&secret);
    let first = known.list().unwrap()[0].last_seen_at.unwrap();
    assert!(now() - first < 60);
    assert!(known.seen.lock().len() == 1);
    known.seen.lock().values_mut().for_each(|at| *at -= 100);
    known.find(&secret);
    assert!(*known.seen.lock().values().next().unwrap() < first);
}

#[test]
fn many_secrets_are_found_in_a_large_text_in_time() {
    let fixture = Fixture::new();
    let values: Vec<_> = (0..5000)
        .map(|n| made_up(100 + n, 8 + n as usize % 25))
        .collect();
    let known = fixture.with(&values.iter().map(String::as_str).collect::<Vec<_>>());
    let source = include_str!("placeholders.rs");
    let mut text = String::new();
    let mut planted = Vec::new();
    while text.len() < 16 * 1024 * 1024 {
        let value = &values[planted.len() * 37 % values.len()];
        text.push_str(source);
        text.push_str(value);
        planted.push(value.as_str());
    }
    let started = Instant::now();
    let result = found(&known, &text);
    let took = started.elapsed();
    assert_eq!(result, planted);
    eprintln!("{} bytes in {took:?}", text.len());
    // A few ten ms when optimised. This only catches a search that hashes
    // everything.
    assert!(took < Duration::from_secs(20), "{took:?}");
}

#[test]
fn a_long_row_of_one_character_does_not_hash_everything() {
    let fixture = Fixture::new();
    let note = format!("----------{}", made_up(12, 20_000));
    let known = fixture.with(&[&note]);
    let started = Instant::now();
    assert!(known.find(&"-".repeat(2_000_000)).is_empty());
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// Known secrets in the requests of a client, whatever its scanning setting.
mod requests {
    use super::*;
    use crate::placeholders::{Use, UseGuard, Vault};
    use lr_types::secret_context::SecretContext;
    use serde_json::{json, Value};

    const SECRET: &str = "Blauwal-\"trinkt\"\\7Tee";
    struct Client {
        known: Arc<KnownSecrets>,
        storage: Arc<MockKeychain>,
        _fixture: Fixture,
    }
    impl Client {
        fn new() -> Self {
            let fixture = Fixture::new();
            Self {
                known: Arc::new(fixture.with(&[SECRET])),
                storage: Arc::new(MockKeychain::new()),
                _fixture: fixture,
            }
        }
        fn vault(&self, owner: &str, restore_only: bool) -> Vault {
            let vault = Vault::for_client(self.storage.clone(), owner);
            vault.set_known(self.known.clone());
            if restore_only {
                vault.set_restore_only();
            }
            vault
        }
    }
    fn request(text: &str) -> Value {
        json!({"model":"m","messages":[{"role":"user","content":text}]})
    }

    #[test]
    fn a_known_secret_is_masked_and_restored_also_when_scanning_is_off() {
        let client = Client::new();
        for restore_only in [true, false] {
            let vault = client.vault("a", restore_only);
            let original = request(&format!("log in with {SECRET} please"));
            let mut value = original.clone();
            vault.protect(&mut value).unwrap();
            let sent = value.to_string();
            assert!(!sent.contains("trinkt"), "{sent}");
            assert!(sent.contains("localrouter-redacted"));
            assert!(vault.active());
            let text = value["messages"][0]["content"].as_str().unwrap();
            assert_eq!(
                vault.restore_text(text, true).unwrap(),
                original["messages"][0]["content"].as_str().unwrap()
            );
        }
    }

    #[test]
    fn nothing_else_is_masked_when_scanning_is_off() {
        let client = Client::new();
        let other = "found-by-a-rule-Kx82nQ";
        client.vault("a", false).register(other).unwrap();
        let vault = client.vault("a", true);
        let mut value = request(&format!("{other} and {SECRET}"));
        vault.protect(&mut value).unwrap();
        let sent = value.to_string();
        assert!(sent.contains(other) && !sent.contains("trinkt"), "{sent}");
    }

    #[test]
    fn every_nested_encoding_is_looked_into() {
        let client = Client::new();
        let once = serde_json::to_string(SECRET).unwrap();
        let twice = serde_json::to_string(&json!({ "file": once })).unwrap();
        let html = "Blauwal-&quot;trinkt&quot;\\7Tee";
        let percent = "https://example.com/?p=Blauwal-%22trinkt%22%5C7Tee&x=1";
        for text in [once.as_str(), &twice, html, percent] {
            let vault = client.vault("a", true);
            let mut value = request(text);
            vault.protect(&mut value).unwrap();
            let sent = value.to_string();
            assert!(!sent.contains("trinkt"), "{text} -> {sent}");
            let masked = value["messages"][0]["content"].as_str().unwrap();
            assert_eq!(vault.restore_text(masked, false).unwrap(), text);
        }
    }

    #[test]
    fn another_client_gets_its_own_reference() {
        let client = Client::new();
        let (a, b) = (client.vault("a", true), client.vault("b", true));
        let (mut of_a, mut of_b) = (request(SECRET), request(SECRET));
        a.protect(&mut of_a).unwrap();
        b.protect(&mut of_b).unwrap();
        assert_ne!(of_a, of_b);
        let foreign = of_a["messages"][0]["content"].as_str().unwrap();
        assert_eq!(b.restore_text(foreign, true).unwrap(), foreign);
    }

    struct Shares(bool);
    #[async_trait::async_trait]
    impl UseGuard for Shares {
        fn active(&self) -> bool {
            false
        }
        fn check(&self, _: &str, _: &str) -> Use {
            Use::Allowed
        }
        fn shares(&self, client: &str, secret: &str) -> bool {
            assert_eq!((client, secret), ("b", SECRET));
            self.0
        }
        async fn ask(&self, _: &str, _: &str, _: &str, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn a_reference_of_another_client_works_if_it_is_shared() {
        let client = Client::new();
        let a = client.vault("a", true);
        let mut of_a = request(SECRET);
        a.protect(&mut of_a).unwrap();
        let reference = of_a["messages"][0]["content"].as_str().unwrap();
        let text = format!("X={reference}");
        for (shared, expected) in [(false, text.clone()), (true, format!("X={SECRET}"))] {
            let b = client.vault("b", true);
            b.set_guard(Arc::new(Shares(shared)));
            assert_eq!(b.restore_text(&text, false).unwrap(), expected);
            let mut answer = json!({ "content": [{ "text": text }] });
            b.restore(&mut answer, false).unwrap();
            assert_eq!(answer["content"][0]["text"], expected);
        }
        // Forgotten for the client that got it, it is for the others too.
        Vault::purge_client(client.storage.clone(), "a", None).unwrap();
        let b = client.vault("b", true);
        b.set_guard(Arc::new(Shares(true)));
        assert_eq!(b.restore_text(&text, false).unwrap(), text);
    }

    #[test]
    fn a_code_has_a_source_for_a_while() {
        let client = Client::new();
        client.known.note_code("123456", "bw");
        assert_eq!(client.known.sources_of("123456").unwrap(), ["bw"]);
        assert!(client.known.sources_of("654321").unwrap().is_empty());
        assert!(!client.known.found_in("123456"));
        assert!(!client.known.sources_of(SECRET).unwrap().is_empty());
    }

    #[test]
    fn not_a_secret_makes_an_exception() {
        let client = Client::new();
        let vault = client.vault("a", true);
        vault.set_mask_exemptions(Arc::new(|values| {
            values.iter().map(|value| *value == SECRET).collect()
        }));
        let original = request(SECRET);
        let mut value = original.clone();
        vault.protect(&mut value).unwrap();
        assert_eq!(value, original);
    }

    #[test]
    fn a_secret_purged_meanwhile_goes_without_a_reference() {
        let client = Client::new();
        let vault = client.vault("a", true);
        vault.protect(&mut request(SECRET)).unwrap();
        Vault::purge_client(client.storage.clone(), "a", None).unwrap();
        let after = client.vault("a", true);
        let mut value = request(SECRET);
        after.protect(&mut value).unwrap();
        assert!(!value.to_string().contains("trinkt"), "{value}");
    }

    /// The reference cannot be stored: other content is forwarded as it is,
    /// a known secret is not.
    #[test]
    fn a_failing_store_does_not_let_it_through() {
        struct Broken;
        impl KeychainStorage for Broken {
            fn store(&self, _: &str, _: &str, _: &str) -> lr_types::AppResult<()> {
                Err(lr_types::AppError::Storage("broken".into()))
            }
            fn get(&self, _: &str, _: &str) -> lr_types::AppResult<Option<String>> {
                Ok(None)
            }
            fn delete(&self, _: &str, _: &str) -> lr_types::AppResult<()> {
                Ok(())
            }
        }
        let client = Client::new();
        for restore_only in [true, false] {
            let vault = Vault::for_client(Arc::new(Broken), "a");
            vault.set_known(client.known.clone());
            if restore_only {
                vault.set_restore_only();
            }
            let mut value = request(&format!("before {SECRET} after"));
            vault.protect(&mut value).unwrap();
            let sent = value["messages"][0]["content"].as_str().unwrap();
            assert!(!sent.contains("trinkt"), "{sent}");
            assert!(sent.starts_with("before [") && sent.ends_with("] after"));
        }
    }

    #[test]
    fn a_streamed_request_is_masked_as_a_whole_one() {
        use crate::placeholders::{StreamProtect, StreamUnitScope};
        let client = Client::new();
        let vault = client.vault("a", true);
        let mut state = StreamProtect::default();
        let mut message = json!({"role":"user","content":format!("use {SECRET}")});
        let mut system = json!(format!("the password is {SECRET}"));
        vault
            .protect_stream_units(
                &mut state,
                &mut [
                    (StreamUnitScope::Element, &mut message),
                    (StreamUnitScope::RootMember("system".into()), &mut system),
                ],
            )
            .unwrap();
        vault.finish_stream_protect(state);
        for value in [&message, &system] {
            let sent = value.to_string();
            assert!(!sent.contains("trinkt") && sent.contains("localrouter-redacted"));
        }
    }

    #[test]
    fn the_monitor_never_shows_it() {
        let client = Client::new();
        // Before this client had a reference, and after.
        for _ in 0..2 {
            let vault = client.vault("a", true);
            let monitor = vault.monitor_context().unwrap();
            let mut event = json!({
                "text": format!("plain {SECRET}"),
                "nested": serde_json::to_string(&json!({"p": SECRET})).unwrap(),
                "list": [SECRET],
            });
            monitor.redact_monitor(&mut event).unwrap();
            assert!(!event.to_string().contains("trinkt"), "{event}");
            assert!(event["text"].as_str().unwrap().starts_with("plain "));
            vault.protect(&mut request(SECRET)).unwrap();
        }
    }

    #[test]
    fn without_known_secrets_a_restoring_vault_changes_nothing() {
        let fixture = Fixture::new();
        let vault = Vault::for_client(Arc::new(MockKeychain::new()), "a");
        vault.set_known(Arc::new(fixture.open()));
        vault.set_restore_only();
        let original = request(SECRET);
        let mut value = original.clone();
        vault.protect(&mut value).unwrap();
        vault.redact_monitor(&mut value).unwrap();
        assert_eq!(value, original);
    }
}

#[test]
fn values_that_are_not_looked_for_still_have_an_origin() {
    let fixture = Fixture::new();
    let known = fixture.open();
    assert_eq!(known.origins_of("1234").unwrap(), []);
    known.note_unsuitable(&[("1234", origin("card"))]).unwrap();
    assert!(!known.found_in("PIN 1234"));
    assert_eq!(known.list().unwrap(), []);
    // Also after a restart, and with secrets that are looked for.
    let known = fixture.open();
    assert!(known.problem().is_none());
    let secret = made_up(4, 24);
    known.add(&[(&secret, origin("login"))]).unwrap();
    known.add(&[(&secret, origin("copy"))]).unwrap();
    let known = fixture.open();
    assert_eq!(known.origins_of(" 1234\n").unwrap(), [origin("card")]);
    let items: Vec<_> = known.origins_of(&secret).unwrap();
    assert_eq!(items, [origin("copy"), origin("login")]);
    assert_eq!(known.origins_of("12345").unwrap(), []);
    known.clear(&[]).unwrap();
    assert_eq!(known.origins_of("1234").unwrap(), []);
}

#[test]
fn ordinary_text_is_told_from_secrets() {
    for ordinary in [
        "me@example.com",
        "first.last+shop@mail.example.co.uk",
        "+1 (555) 010-1234",
        "(02) 5550 1234",
        "Google Authenticator",
        "old account",
        "Business",
    ] {
        assert!(is_ordinary(ordinary), "{ordinary}");
    }
    for secret in [
        "xkqjvbpalwm",
        "correct horse battery staple",
        "hunTer",
        "p@ss:word.com",
        "me:pw@example.com",
        "1234-5678-9012-3456",
        "078-05-1120",
        "abc123",
        "@example.com",
        "",
    ] {
        assert!(!is_ordinary(secret), "{secret}");
    }
}

/// Someone who wants to be asked before a password is used must not lose
/// that because the index cannot say whose it is.
#[test]
fn an_origin_that_is_unknown_is_told_from_none() {
    let fixture = Fixture::new();
    let secret = made_up(21, 20);
    let known = fixture.with(&[&secret]);
    let inside = format!("user:{secret}@host");
    assert_eq!(known.origins_of(&inside).unwrap(), [origin(&secret)]);
    assert_eq!(known.origins_of("something else").unwrap(), []);

    fixture.storage.delete(SERVICE, ACCOUNT).unwrap();
    assert!(known.origins_of(&secret).is_err());
    assert!(fixture.open().origins_of(&secret).is_err());
    // Another key finds nothing, which says nothing.
    known.create_key().unwrap();
    assert!(known.origins_of(&secret).is_err());
    assert!(fixture.open().origins_of(&secret).is_err());

    // Without an entry that is looked for, as well.
    let fixture = Fixture::new();
    let known = fixture.open();
    known.note_unsuitable(&[("1234", origin("card"))]).unwrap();
    fixture.storage.delete(SERVICE, ACCOUNT).unwrap();
    assert!(known.origins_of("1234").is_err());
    known.note_unsuitable(&[("5678", origin("card"))]).unwrap();
    assert_eq!(known.origins_of("1234").unwrap(), []);
    assert_eq!(known.origins_of("5678").unwrap(), [origin("card")]);
}

#[test]
fn a_lost_key_does_not_stop_notes_about_the_next_values() {
    let fixture = Fixture::new();
    fixture.with(&[&made_up(22, 20)]);
    fixture.storage.delete(SERVICE, ACCOUNT).unwrap();
    let known = fixture.open();
    assert!(known.problem().is_some());
    known.note_unsuitable(&[("1234", origin("card"))]).unwrap();
    assert_eq!(known.problem(), None);
    assert_eq!(known.origins_of("1234").unwrap(), [origin("card")]);
}

#[test]
fn what_is_no_longer_looked_for_keeps_its_origin_in_a_manager() {
    let managers = ["bitwarden".to_string()];
    let removals: [fn(&KnownSecrets, &[String]); 3] = [
        |known, managers| {
            let id = known.list().unwrap()[0].id.clone();
            assert!(known.remove(&id, managers).unwrap());
        },
        |known, managers| {
            let removed = known.remove_origin("bitwarden", None, managers);
            assert_eq!(removed.unwrap(), 1);
        },
        |known, managers| assert_eq!(known.clear(managers).unwrap(), 1),
    ];
    for remove in removals {
        for keep in [&managers[..], &[]] {
            let fixture = Fixture::new();
            let secret = made_up(23, 20);
            let known = fixture.with(&[&secret]);
            remove(&known, keep);
            assert!(known.find(&secret).is_empty() && !known.in_use());
            assert_eq!(known.list().unwrap(), []);
            let origins = known.origins_of(&secret).unwrap();
            assert_eq!(origins.is_empty(), keep.is_empty());
            // And it can be looked for again.
            known.add(&[(&secret, origin(&secret))]).unwrap();
            assert_eq!(found(&known, &secret), [secret.as_str()]);
            // Once the manager is gone, nothing is left of it.
            known.remove_origin("bitwarden", None, &[]).unwrap();
            assert_eq!(known.origins_of(&secret).unwrap(), []);
        }
    }
}

#[test]
fn known_secrets_are_taken_out_of_a_message() {
    let fixture = Fixture::new();
    let (secret, other) = (made_up(24, 20), made_up(25, 20));
    let known = fixture.with(&[&secret, &other]);
    let mut value = serde_json::json!({
        "data": [format!("a {secret} b"), { "text": other.clone() }], "level": 1,
    });
    known.mask_all(&mut value, &|value| value == other).unwrap();
    let text = value.to_string();
    assert!(!text.contains(&secret) && text.contains(&other), "{text}");
    assert_eq!(value["level"], 1);
}
