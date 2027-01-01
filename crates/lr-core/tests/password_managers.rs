//! Every password manager through the whole server: a client finds and reads
//! an item, and gets none of its secrets.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use common::{call, new_home};
use lr_core::Core;
use serde_json::{json, Value};

/// A manager, the file that stands in for it, and how it is opened.
struct Case {
    kind: &'static str,
    file: &'static str,
    /// The option that has the path of the file.
    option: &'static str,
    /// Steps of the sign-in.
    sign_in: Vec<(&'static str, Value)>,
    password: Option<&'static str>,
}

/// What the one item has in all of them.
const SECRETS: &[&str] = &[
    "mail password",
    "a note",
    "plain token",
    "hidden value",
    "JBSWY3DPEHPK3PXP",
];

fn cases() -> Vec<Case> {
    let program = |kind, file, sign_in, password| Case {
        kind,
        file,
        option: "program",
        sign_in,
        password,
    };
    let account = |password: &str| json!({ "email": "me@example.com", "password": password });
    vec![
        program("onepassword", "fake-op.sh", vec![], None),
        Case {
            option: "file",
            ..program("keepass", "keepassxc.kdbx", vec![], Some("right"))
        },
        program(
            "lastpass",
            "fake-lpass.sh",
            vec![("password", account("the password"))],
            Some("the password"),
        ),
        program(
            "protonpass",
            "fake-pass-cli.sh",
            vec![
                ("browser", json!({ "passcode": "my own passcode" })),
                ("wait", json!({})),
            ],
            Some("my own passcode"),
        ),
        program(
            "keeper",
            "fake-keeper.sh",
            vec![("password", account("the  'right' password"))],
            Some("the  'right' password"),
        ),
    ]
}

#[test]
fn no_secret_leaves_any_of_them() {
    let home = new_home(|_| {});
    let core = Core::start(Default::default()).unwrap();
    let created = call(&core, "create_client", json!({ "name": "Agent" }));
    let (key, client) = (created[0].as_str().unwrap(), &created[1]["id"]);
    let http = reqwest::Client::new();
    let ask = |name: String, arguments: Value| -> String {
        let request = http
            .post(format!("http://127.0.0.1:{}/", home.gateway))
            .bearer_auth(key)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": arguments },
            }));
        let answer: Value = core
            .handle()
            .runtime()
            .block_on(async { request.send().await.unwrap().json().await.unwrap() });
        assert!(answer["result"]["isError"] != true, "{name}: {answer}");
        let text = answer["result"]["content"][0]["text"].as_str();
        text.unwrap_or_else(|| panic!("{name}: {answer}")).into()
    };

    let files = Path::new(env!("CARGO_MANIFEST_DIR")).join("../lr-passwords/tests");
    let programs = tempfile::tempdir().unwrap();
    for case in cases() {
        let kind = case.kind;
        let dir = programs.path().join(kind);
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("it");
        std::fs::copy(files.join(case.file), &file).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("browser"), "").unwrap();

        let options = json!({ case.option: file });
        let args = json!({ "kind": kind, "name": null, "options": options });
        let created = call(&core, "create_password_manager", args);
        let (id, slug) = (&created["id"], created["slug"].as_str().unwrap());
        for (form, values) in &case.sign_in {
            let args = json!({ "id": id, "form": form, "values": values });
            call(&core, "password_manager_sign_in", args);
        }
        let status = || call(&core, "get_password_manager_status", json!({ "id": id }));
        if !case.sign_in.is_empty() {
            assert_eq!(status()["state"], "unlocked", "{kind}");
            call(&core, "lock_password_manager", json!({ "id": id }));
        }
        assert_eq!(status()["state"], "locked", "{kind}");
        assert_eq!(status()["password"].is_string(), case.password.is_some());
        let args = json!({ "id": id, "password": case.password });
        call(&core, "unlock_password_manager", args);
        let permission =
            json!({ "clientId": client, "level": "server", "key": id, "state": "allow" });
        call(&core, "set_client_mcp_permission", permission);

        let found = ask(format!("{slug}__search"), json!({ "query": "mail" }));
        let items: Value = serde_json::from_str(&found).unwrap();
        let items = items["items"].as_array().unwrap();
        let mail = items.iter().find(|item| item["name"] == "Mail");
        let mail = mail.unwrap_or_else(|| panic!("{kind}: {found}"));
        let read = ask(format!("{slug}__get_item"), json!({ "id": mail["id"] }));
        for secret in SECRETS {
            assert!(
                !read.contains(secret) && !found.contains(secret),
                "{kind}: {read}"
            );
        }
        let item: Value = serde_json::from_str(&read).unwrap();
        let password = item["fields"]["password"].as_str().unwrap();
        assert!(
            password.starts_with("<localrouter-redacted id="),
            "{kind}: {read}"
        );
        // `lpass` shows no one-time codes.
        if kind != "lastpass" {
            let code = ask(format!("{slug}__get_totp"), json!({ "id": mail["id"] }));
            assert!(code.contains("localrouter-redacted"), "{kind}: {code}");
        }
    }

    core.shutdown();
    // What the system's keychain holds outside tests.
    let keychain = ["secrets.json", "redacted-secrets.debug.json"];
    let mut pending = vec![home.dir.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let text = std::fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&text);
            let given = ["my own passcode", "the password", "'right' password"];
            let secret = SECRETS.iter().chain(&given).find(|s| text.contains(**s));
            // Words that occur by chance in other files are not passwords.
            let secret = secret.filter(|secret| **secret != "a note");
            assert!(
                secret.is_none() || keychain.contains(&name.as_str()),
                "{path:?}: {secret:?}"
            );
        }
    }
}
