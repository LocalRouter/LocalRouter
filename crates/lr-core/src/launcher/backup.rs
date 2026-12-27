//! Atomic file write with backup utility
//!
//! Port of Ollama's `writeWithBackup` pattern for safe config file modification.

use std::fs;
use std::path::{Path, PathBuf};

/// How many of the latest backups of one file are kept, besides its first.
const KEEP: usize = 10;

/// Write data to path via temp file + rename, backing up any existing file first.
/// Returns the backup path if one was created.
pub fn write_with_backup(path: &Path, data: &[u8]) -> Result<Option<PathBuf>, String> {
    write_with_backup_in(path, data, &default_backup_dir())
}

/// Shared directory for config backups. For every file it keeps the newest
/// ones and the first, which is the file before LocalRouter changed it.
pub fn default_backup_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("localrouter-backups")
}

/// The file to write for `path`: what it links to, so that a config kept in a
/// dotfiles repository is edited there and stays linked.
fn link_target(path: &Path) -> Result<PathBuf, String> {
    let is_link = fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
    if !is_link {
        return Ok(path.to_path_buf());
    }
    fs::canonicalize(path)
        .map_err(|e| format!("{} is a link that leads nowhere: {e}", path.display()))
}

/// [`write_with_backup`] with an explicit backup directory, so tests can keep
/// their backups (and the pruning of old ones) out of the user's real directory.
pub fn write_with_backup_in(
    path: &Path,
    data: &[u8],
    backup_dir: &Path,
) -> Result<Option<PathBuf>, String> {
    use std::io::Write;

    let target = link_target(path)?;
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create directory {:?}: {}", parent, e))?;

    // Do not overwrite a file that could not be read: the backup is required
    // for a recoverable edit, not an optional best effort on permission errors.
    let existing = match fs::read(&target) {
        Ok(existing) => Some(existing),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!(
                "Failed to read existing file {:?}: {}",
                target, error
            ))
        }
    };
    if existing.as_deref() == Some(data) {
        return Ok(None);
    }

    let backup_path = existing
        .map(|existing| save_backup(path, &existing, backup_dir))
        .transpose()?;

    // Configs and backups can contain API keys. NamedTempFile creates them
    // owner-private on Unix before the first byte is written, and cleans up
    // failed writes automatically. Same-directory persistence is atomic.
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
        format!(
            "Failed to create a private temp file in {:?}: {}",
            parent, e
        )
    })?;
    temp.write_all(data)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|e| format!("Failed to write temp file: {}", e))?;
    temp.persist(&target)
        .map_err(|e| format!("Failed to replace {:?}: {}", target, e.error))?;

    // Prune only after the replacement succeeds so a failed edit cannot
    // destroy recovery points while leaving the original config unchanged.
    if backup_path.is_some() {
        prune_backups(path, backup_dir);
    }
    Ok(backup_path)
}

/// What the names of all backups of `path` start with. The hash tells files of
/// the same name apart.
fn backup_prefix(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let hash = lr_utils::crypto::sha256_hex(path.as_os_str().as_encoded_bytes());
    format!("{name}.{}.", &hash[..8])
}

/// Save `contents` as a backup of `path`. The caller prunes older ones with
/// [`prune_backups`] once its change is made.
pub fn save_backup(path: &Path, contents: &[u8], backup_dir: &Path) -> Result<PathBuf, String> {
    use std::io::Write;

    fs::create_dir_all(backup_dir).map_err(|e| format!("Failed to create backup dir: {}", e))?;
    let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    // Random suffixes prevent same-second writes from overwriting an earlier
    // backup.
    let mut backup = tempfile::Builder::new()
        .prefix(&format!("{}{timestamp}.", backup_prefix(path)))
        .suffix(".bak")
        .tempfile_in(backup_dir)
        .map_err(|e| format!("Failed to create private backup: {}", e))?;
    backup
        .write_all(contents)
        .and_then(|()| backup.as_file().sync_all())
        .map_err(|e| format!("Failed to write backup: {}", e))?;
    let (_, backup_path) = backup
        .keep()
        .map_err(|e| format!("Failed to preserve backup: {}", e))?;
    tracing::info!("Backed up {:?} to {:?}", path, backup_path);
    Ok(backup_path)
}

/// Remove backups of `path` other than its first and its [`KEEP`] newest.
/// Backups of other files are not looked at.
pub fn prune_backups(path: &Path, backup_dir: &Path) {
    let prefix = backup_prefix(path);
    let is_ours = |name: &str| name.starts_with(&prefix) && name.ends_with(".bak");
    let Ok(entries) = fs::read_dir(backup_dir) else {
        return;
    };
    let mut backups: Vec<_> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_str().is_some_and(is_ours))
        .map(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.path()))
        .collect();
    backups.sort();

    let superseded = backups.len().saturating_sub(KEEP + 1);
    for (_, path) in backups.into_iter().skip(1).take(superseded) {
        if let Err(e) = fs::remove_file(&path) {
            tracing::debug!("Failed to remove old backup {:?}: {}", path, e);
        } else {
            tracing::debug!("Removed old backup: {:?}", path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rapid_backups_preserve_each_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let backup_dir = dir.path().join("backups");
        fs::write(&path, "first").unwrap();
        let first = write_with_backup_in(&path, b"second", &backup_dir)
            .unwrap()
            .unwrap();
        let second = write_with_backup_in(&path, b"third", &backup_dir)
            .unwrap()
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(first).unwrap(), "first");
        assert_eq!(fs::read_to_string(second).unwrap(), "second");
        assert_eq!(fs::read_to_string(path).unwrap(), "third");
    }

    #[cfg(unix)]
    #[test]
    fn configs_and_backups_are_owner_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.env");
        let backup_dir = dir.path().join("backups");
        write_with_backup_in(&path, b"SECRET=old", &backup_dir).unwrap();
        let backup = write_with_backup_in(&path, b"SECRET=new", &backup_dir)
            .unwrap()
            .unwrap();
        for file in [&path, &backup] {
            assert_eq!(
                fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn unreadable_destination_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("directory");
        fs::create_dir(&path).unwrap();
        let result = write_with_backup_in(&path, b"replacement", &dir.path().join("backups"));
        assert!(result.is_err());
        assert!(path.is_dir());
        assert!(!dir.path().join("backups").exists());
    }

    #[test]
    fn test_write_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.json");

        let result = write_with_backup_in(&path, b"hello", &dir.path().join("backups")).unwrap();
        assert!(result.is_none(), "no backup for new file");
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello");
    }

    #[test]
    fn test_write_same_content_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same.json");
        fs::write(&path, b"hello").unwrap();

        let result = write_with_backup_in(&path, b"hello", &dir.path().join("backups")).unwrap();
        assert!(result.is_none(), "no backup when content unchanged");
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello");
    }

    #[test]
    fn test_write_different_content_creates_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("changed.json");
        fs::write(&path, b"old content").unwrap();

        let result =
            write_with_backup_in(&path, b"new content", &dir.path().join("backups")).unwrap();
        assert!(result.is_some(), "backup should be created");

        let backup_path = result.unwrap();
        assert!(backup_path.exists());
        assert_eq!(fs::read_to_string(&backup_path).unwrap(), "old content");
        assert_eq!(fs::read_to_string(&path).unwrap(), "new content");
    }

    #[test]
    fn test_write_creates_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("b").join("c").join("file.json");

        let result = write_with_backup_in(&path, b"nested", &dir.path().join("backups"));
        assert!(result.is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap(), "nested");
    }

    fn backups_of(contents: &str, backup_dir: &Path) -> usize {
        fs::read_dir(backup_dir)
            .unwrap()
            .filter(|e| {
                fs::read_to_string(e.as_ref().unwrap().path())
                    .unwrap()
                    .starts_with(contents)
            })
            .count()
    }

    #[test]
    fn each_file_keeps_its_first_and_its_newest_backups() {
        let dir = tempfile::tempdir().unwrap();
        let backup_dir = dir.path().join("backups");
        // The same file name in two folders.
        let rare = dir.path().join("a/settings.json");
        let busy = dir.path().join("b/settings.json");
        for (path, contents) in [(&rare, "rare original"), (&busy, "busy original")] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        // Another program's file, and a backup under a name without the hash.
        fs::create_dir_all(&backup_dir).unwrap();
        fs::write(backup_dir.join("readme.txt"), "not a backup").unwrap();
        fs::write(
            backup_dir.join("settings.json.20260101_000000.x.bak"),
            "older name",
        )
        .unwrap();

        write_with_backup_in(&rare, b"rare changed", &backup_dir).unwrap();
        for i in 0..15 {
            // Distinct modification times where the file system is coarse.
            std::thread::sleep(std::time::Duration::from_millis(10));
            write_with_backup_in(&busy, format!("busy {i:02}").as_bytes(), &backup_dir).unwrap();
        }

        assert_eq!(backups_of("rare original", &backup_dir), 1);
        assert_eq!(backups_of("not a backup", &backup_dir), 1);
        assert_eq!(backups_of("older name", &backup_dir), 1);
        assert_eq!(backups_of("busy original", &backup_dir), 1);
        assert_eq!(backups_of("busy", &backup_dir), 11);
        // The versions before the last write: 04 to 13.
        assert_eq!(backups_of("busy 03", &backup_dir), 0);
        assert_eq!(backups_of("busy 04", &backup_dir), 1);
        assert_eq!(backups_of("busy 13", &backup_dir), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_config_is_edited_where_it_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("dotfiles/settings.json");
        let link = dir.path().join("app/settings.json");
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        fs::write(&kept, "old").unwrap();
        std::os::unix::fs::symlink(&kept, &link).unwrap();

        let backup = write_with_backup_in(&link, b"new", &dir.path().join("backups"))
            .unwrap()
            .unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&kept).unwrap(), "new");
        assert_eq!(fs::read_to_string(backup).unwrap(), "old");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_nowhere_is_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("settings.json");
        std::os::unix::fs::symlink(dir.path().join("gone.json"), &link).unwrap();

        let error = write_with_backup_in(&link, b"new", &dir.path().join("backups")).unwrap_err();
        assert!(error.contains("settings.json"), "{error}");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(!dir.path().join("gone.json").exists());
    }
}
