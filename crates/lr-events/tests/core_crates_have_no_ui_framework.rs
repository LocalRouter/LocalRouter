//! The core crates must build without a UI framework so the headless daemon
//! can link them. UI notification goes through `lr-events` instead.

use std::path::Path;

/// Dependencies that would tie a core crate to the desktop shell.
const FORBIDDEN: &[&str] = &["tauri"];

#[test]
fn core_crates_do_not_depend_on_a_ui_framework() {
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut checked = 0;
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&crates_dir).expect("crates directory") {
        let manifest = entry.expect("dir entry").path().join("Cargo.toml");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        checked += 1;
        for line in text.lines() {
            let line = line.trim_start();
            for dep in FORBIDDEN {
                // Matches `tauri = ...`, `tauri-plugin-x = ...` and features
                // that enable them (`"tauri"`, `"tauri/..."`).
                let declares = line.starts_with(dep)
                    && line[dep.len()..].trim_start().starts_with(['=', '-', '.']);
                let enables =
                    line.contains(&format!("\"{dep}\"")) || line.contains(&format!("\"{dep}/"));
                if declares || enables {
                    offenders.push(format!("{}: {}", manifest.display(), line));
                }
            }
        }
    }
    assert!(
        checked > 10,
        "expected to scan the workspace crates, found {checked}"
    );
    assert!(
        offenders.is_empty(),
        "core crates must not depend on a UI framework:\n{}",
        offenders.join("\n")
    );
}
