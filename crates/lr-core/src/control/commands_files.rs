//! Browsing this machine's files, for UIs that cannot show its file dialog.

use std::path::{Path, PathBuf};

use lr_core_macros::command;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct DirListing {
    pub path: String,
    pub parent: Option<String>,
    /// Folders first, then by name.
    pub entries: Vec<DirEntry>,
}

/// The folder `path`, or the one a file is in; the home folder without one.
fn folder(path: Option<&str>) -> Result<PathBuf, String> {
    let home = || dirs::home_dir().ok_or("The home folder is unknown".to_string());
    let path = match path.map(str::trim).filter(|path| !path.is_empty()) {
        None | Some("~") => return home(),
        Some(path) => match path.strip_prefix("~/") {
            Some(rest) => home()?.join(rest),
            None => PathBuf::from(path),
        },
    };
    if !path.is_absolute() {
        return Err("Enter a full path".into());
    }
    if path.is_file() {
        return Ok(path.parent().map(Path::to_path_buf).unwrap_or(path));
    }
    Ok(path)
}

/// List a folder on the machine LocalRouter runs on.
#[command]
pub fn list_dir(path: Option<String>) -> Result<DirListing, String> {
    let folder = folder(path.as_deref())?;
    let read =
        std::fs::read_dir(&folder).map_err(|e| format!("Cannot open {}: {e}", folder.display()))?;
    let mut entries: Vec<DirEntry> = read
        .flatten()
        .map(|entry| {
            // Follows links: one to a folder opens like a folder.
            let metadata = std::fs::metadata(entry.path()).ok();
            let is_dir = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);
            DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: entry.path().to_string_lossy().into_owned(),
                is_dir,
                size: metadata.filter(|_| !is_dir).map(|m| m.len()),
            }
        })
        .collect();
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(DirListing {
        parent: folder.parent().map(|p| p.to_string_lossy().into_owned()),
        path: folder.to_string_lossy().into_owned(),
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_first_and_files_open_their_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "abc").unwrap();
        std::fs::create_dir(dir.path().join("Zoo")).unwrap();
        let listed = |path: &Path| list_dir(Some(path.to_string_lossy().into_owned())).unwrap();
        let listing = listed(dir.path());
        let names: Vec<_> = listing.entries.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["Zoo", "a.txt"]);
        assert_eq!(listing.entries[1].size, Some(3));
        assert_eq!(listing.entries[0].size, None);
        assert_eq!(
            listing.parent.as_deref(),
            dir.path().parent().and_then(Path::to_str)
        );
        assert_eq!(listed(&dir.path().join("a.txt")).path, listing.path);
        assert!(list_dir(Some("relative".into())).is_err());
        assert!(list_dir(Some(dir.path().join("none").display().to_string())).is_err());
        assert!(list_dir(None).is_ok());
    }
}
