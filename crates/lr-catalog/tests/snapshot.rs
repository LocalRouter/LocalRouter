//! The build script's own code: tests inside it never run, as cargo compiles
//! it only into the build script.

#[allow(dead_code)]
#[path = "../buildtools/models.rs"]
mod models;
#[path = "../buildtools/snapshot.rs"]
mod snapshot;

const GOOD: &str = r#"{"openai":{"id":"openai","models":{"gpt-4":{"id":"gpt-4","name":"GPT-4"}}}}"#;

#[test]
fn a_useless_response_leaves_the_snapshot_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("modelsdev_raw.json");
    std::fs::write(&path, GOOD).unwrap();
    for body in [
        "<!doctype html><title>Down for maintenance</title>",
        "{}",
        r#"{"openai":{"models":{"gpt-4":{"cost":null}}}}"#,
        r#"{"openai":{"models":{"gpt-4":{"name":null}}}}"#,
    ] {
        assert!(snapshot::store_response(&path, body).is_err(), "{body}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), GOOD, "{body}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn a_good_response_becomes_the_snapshot_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("modelsdev_raw.json");
    let models = snapshot::store_response(&path, GOOD).unwrap();
    assert_eq!(models[0].full_id, "openai/gpt-4");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), GOOD);
    assert_eq!(snapshot::parse(GOOD).unwrap().len(), 1);
}
