use serde_json::json;

/// The demo on the website shows the same password managers as the app. To
/// write its file: `UPDATE_DEMO=1 cargo test -p lr-core the_demo_knows`.
#[test]
fn the_demo_knows_every_password_manager() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../website/src/components/demo/passwordManagers.json"
    );
    let mut expected = json!({ "kinds": lr_passwords::kinds(), "tools": super::TOOLS });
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

#[test]
fn only_what_can_be_written_to_has_tools_for_it() {
    let writing = |kind: &str| {
        let tools = super::tools(kind).into_iter();
        let writing = tools.filter(|tool| tool.writes > lr_passwords::Writes::Nothing);
        writing.map(|tool| tool.name).collect::<Vec<_>>()
    };
    assert_eq!(
        writing("bitwarden"),
        ["create_item", "update_item", "delete_item"]
    );
    assert_eq!(writing("onepassword"), ["create_item", "delete_item"]);
    assert_eq!(writing("protonpass"), ["create_item", "delete_item"]);
    for kind in ["keepass", "lastpass", "keeper", "unknown"] {
        assert!(writing(kind).is_empty(), "{kind}");
        assert_eq!(super::tools(kind).len(), 4);
    }
}
