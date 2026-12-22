//! The browser UI from a folder.

use std::path::{Component, Path, PathBuf};

use lr_core::api::{UiAssets, UiFile};

pub struct Folder(PathBuf);

const INSTALLED: &str = "/usr/share/localrouter/ui";

/// The given folder, or the first usual one that has a UI.
pub fn find(given: Option<PathBuf>) -> anyhow::Result<Option<Folder>> {
    let has_ui = |dir: &PathBuf| dir.join("index.html").is_file();
    if let Some(dir) = given {
        anyhow::ensure!(has_ui(&dir), "There is no UI in {}", dir.display());
        return Ok(Some(Folder(dir)));
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("ui")));
    let usual = beside.into_iter().chain([PathBuf::from(INSTALLED)]);
    Ok(usual.into_iter().find(has_ui).map(Folder))
}

fn mime(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match extension {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

impl UiAssets for Folder {
    fn get(&self, path: &str) -> Option<UiFile> {
        let path = Path::new(path);
        // Nothing outside the folder.
        if !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        let bytes = std::fs::read(self.0.join(path)).ok()?;
        Some(UiFile {
            bytes: bytes.into(),
            mime: mime(path).to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_the_folder_are_served() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("ui");
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(root.path().join("secret"), "x").unwrap();
        assert!(find(Some(dir.clone())).is_err());
        std::fs::write(dir.join("index.html"), "<html>").unwrap();
        std::fs::write(dir.join("assets/a.js"), "1").unwrap();
        let ui = find(Some(dir.clone())).unwrap().unwrap();
        assert_eq!(
            ui.get("index.html").unwrap().mime,
            "text/html; charset=utf-8"
        );
        assert_eq!(&*ui.get("assets/a.js").unwrap().bytes, b"1");
        for outside in [
            "../secret",
            "assets/../../secret",
            "/etc/hosts",
            "assets",
            "none",
        ] {
            assert!(ui.get(outside).is_none(), "{outside}");
        }
    }
}
