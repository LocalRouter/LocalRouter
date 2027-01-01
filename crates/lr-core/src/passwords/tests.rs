use serde_json::json;

/// The demo on the website shows the same password managers as the app. To
/// write its file: `UPDATE_DEMO=1 cargo test -p lr-core the_demo_knows`.
#[test]
fn the_demo_knows_every_password_manager() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../website/src/components/demo/passwordManagers.json"
    );
    let tools: Vec<_> = super::TOOLS
        .into_iter()
        .map(|(name, description)| {
            json!({ "name": name, "description": description, "reveals": super::reveals(name) })
        })
        .collect();
    let mut expected = json!({ "kinds": lr_passwords::kinds(), "tools": tools });
    if std::env::var_os("UPDATE_DEMO").is_some() {
        let text = serde_json::to_string_pretty(&expected).unwrap();
        std::fs::write(file, text + "\n").unwrap();
    }
    let mut shown: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    if !cfg!(target_os = "macos") {
        // The demo is a Mac.
        for kinds in [&mut expected["kinds"], &mut shown["kinds"]] {
            for kind in kinds.as_array_mut().unwrap() {
                kind["app_unlock"] = kind["app_unlock"].is_string().into();
            }
        }
    }
    assert_eq!(shown, expected, "see the comment of this test");
}
