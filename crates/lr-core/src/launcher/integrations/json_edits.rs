//! Changes one sync makes to the JSON settings files of an app.
//!
//! The files are read as JSON with comments, the format several of these apps
//! use. A file is only written when one of its values changes: rewriting it
//! drops its comments, which the result of the sync then says.

use super::jsonc;
use crate::control::commands_clients::LaunchResult;
use crate::launcher::backup;
use serde_json::{json, Map, Value};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(super) struct JsonEdits {
    backup_dir: PathBuf,
    modified_files: Vec<String>,
    backup_files: Vec<String>,
    /// What was changed, for the user.
    done: Vec<String>,
    errors: Vec<String>,
    dropped_comments: bool,
}

impl JsonEdits {
    pub fn new(backup_dir: PathBuf) -> Self {
        Self {
            backup_dir,
            modified_files: vec![],
            backup_files: vec![],
            done: vec![],
            errors: vec![],
            dropped_comments: false,
        }
    }

    /// Set (`sync`) or remove LocalRouter's settings for `what` in `path`,
    /// which is created only to set them. A failure is reported by
    /// [`Self::finish`], so that it does not keep the app's other files from
    /// being changed.
    pub fn edit(
        &mut self,
        path: &Path,
        sync: bool,
        what: &str,
        edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
    ) {
        if let Err(e) = self.try_edit(path, sync, what, edit) {
            self.errors.push(e);
        }
    }

    fn try_edit(
        &mut self,
        path: &Path,
        sync: bool,
        what: &str,
        edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
    ) -> Result<(), String> {
        let shown = path.display();
        let text = match std::fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == ErrorKind::NotFound && sync => None,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("Failed to read {shown}: {e}")),
        };
        let original = match &text {
            Some(text) => super::config_parse::jsonc(text, path)?,
            None => Map::new(),
        };
        let mut config = original.clone();
        edit(&mut config).map_err(|e| format!("{e} in {shown}"))?;
        if config == original {
            return Ok(());
        }

        let data = serde_json::to_string_pretty(&config)
            .map_err(|e| format!("Failed to serialize {shown}: {e}"))?;
        let saved = backup::write_with_backup_in(path, data.as_bytes(), &self.backup_dir)?;
        self.modified_files.push(shown.to_string());
        self.backup_files
            .extend(saved.map(|saved| saved.display().to_string()));
        self.done.push(if sync {
            format!("{what} at {shown}")
        } else {
            format!("removed {what} from {shown}")
        });
        if text.is_some_and(|text| jsonc::has_comments(&text)) {
            tracing::info!("Comments in {shown} were removed (a backup was saved)");
            self.dropped_comments = true;
        }
        Ok(())
    }

    /// The result for the user; an error if one of the files failed.
    pub fn finish(self, app: &str) -> Result<LaunchResult, String> {
        let done = self.done.join(", ");
        let mut message = if done.is_empty() {
            "No config changes needed".to_string()
        } else {
            format!("Configured {app}: {done}")
        };
        if self.dropped_comments {
            message.push_str(". Comments in the original file were removed (a backup was saved)");
        }
        if !self.errors.is_empty() {
            let mut error = self.errors.join("; ");
            if !done.is_empty() {
                error.push_str(&format!(". {message}"));
            }
            return Err(error);
        }
        Ok(LaunchResult {
            success: true,
            message,
            modified_files: self.modified_files,
            backup_files: self.backup_files,
            terminal_command: None,
        })
    }
}

/// The object under `key`, created when missing. Any other value there is the
/// user's and an error.
pub(super) fn object_at<'a>(
    map: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    map.entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("Expected \"{key}\" to be an object"))
}

/// Remove `key`, leaving the others in the user's order.
pub(super) fn remove_key(map: &mut Map<String, Value>, key: &str) {
    map.retain(|name, _| name != key);
}

/// Set (`Some`) or remove LocalRouter's entry in `mcpServers`.
pub(super) fn set_mcp_server(
    config: &mut Map<String, Value>,
    entry: Option<Value>,
) -> Result<(), String> {
    match entry {
        Some(entry) => {
            object_at(config, "mcpServers")?.insert("localrouter".to_string(), entry);
        }
        None => {
            if let Some(servers) = config.get_mut("mcpServers").and_then(Value::as_object_mut) {
                remove_key(servers, "localrouter");
            }
        }
    }
    Ok(())
}
