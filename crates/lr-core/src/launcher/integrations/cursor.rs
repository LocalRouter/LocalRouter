//! Cursor integration
//!
//! Config-file only (no try-it-out, it's a GUI app). Writes TWO files:
//! - LLM: `settings.json` (openai.apiBaseUrl, openai.apiKey)
//! - MCP: `~/.cursor/mcp.json` (separate file)

use crate::control::commands_clients::{AppCapabilities, LaunchResult};
use crate::launcher::backup;
use crate::launcher::{AppIntegration, ConfigSyncContext};
use serde_json::{json, Value};
use std::path::PathBuf;

use super::json_edits::{remove_key, set_mcp_server, JsonEdits};

pub struct CursorIntegration;

fn settings_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_default()
            .join("Library/Application Support/Cursor/User/settings.json")
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        dirs::config_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config"))
            .join("Cursor/User/settings.json")
    }
    #[cfg(target_os = "windows")]
    {
        dirs::config_dir()
            .unwrap_or_default()
            .join("Cursor/User/settings.json")
    }
}

/// Files the integration reads and writes.
struct Paths {
    settings: PathBuf,
    mcp: PathBuf,
    backups: PathBuf,
}

impl Paths {
    fn user() -> Self {
        Self {
            settings: settings_path(),
            mcp: mcp_path(),
            backups: backup::default_backup_dir(),
        }
    }
}

fn mcp_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".cursor")
        .join("mcp.json")
}

impl AppIntegration for CursorIntegration {
    fn name(&self) -> &str {
        "Cursor"
    }

    fn check_installed(&self) -> AppCapabilities {
        // Check for cursor CLI in PATH
        let binary = super::find_binary("cursor");

        // Also check common macOS location
        #[cfg(target_os = "macos")]
        let binary = binary.or_else(|| {
            let path = PathBuf::from("/Applications/Cursor.app/Contents/MacOS/Cursor");
            if path.exists() {
                Some(path)
            } else {
                None
            }
        });

        AppCapabilities {
            installed: binary.is_some(),
            binary_path: binary.map(|p| p.to_string_lossy().to_string()),
            version: None,
            supports_try_it_out: self.supports_try_it_out(),
            supports_permanent_config: self.supports_permanent_config(),
        }
    }

    fn supports_permanent_config(&self) -> bool {
        true
    }

    fn configure_permanent(
        &self,
        base_url: &str,
        client_secret: &str,
        _client_id: &str,
    ) -> Result<LaunchResult, String> {
        write_config_at(&Paths::user(), base_url, client_secret, true, true)
    }

    fn sync_config(&self, ctx: &ConfigSyncContext) -> Result<LaunchResult, String> {
        write_config_at(
            &Paths::user(),
            &ctx.base_url,
            &ctx.client_secret,
            ctx.should_sync_llm(),
            ctx.should_sync_mcp(),
        )
    }
}

fn write_config_at(
    paths: &Paths,
    base_url: &str,
    client_secret: &str,
    sync_llm: bool,
    sync_mcp: bool,
) -> Result<LaunchResult, String> {
    let mut edits = JsonEdits::new(paths.backups.clone());

    edits.edit(&paths.settings, sync_llm, "LLM", |settings| {
        if sync_llm {
            settings.insert("openai.apiBaseUrl".to_string(), json!(base_url));
            settings.insert("openai.apiKey".to_string(), json!(client_secret));
        } else if settings
            .get("openai.apiKey")
            .and_then(Value::as_str)
            .is_some_and(super::is_client_key)
        {
            remove_key(settings, "openai.apiBaseUrl");
            remove_key(settings, "openai.apiKey");
        }
        Ok(())
    });

    edits.edit(&paths.mcp, sync_mcp, "MCP", |config| {
        // Audit: Cursor uses "transport": "streamableHttp" for remote HTTP MCP servers.
        let entry = json!({
            "transport": "streamableHttp",
            "url": base_url,
            "headers": { "Authorization": format!("Bearer {client_secret}") }
        });
        set_mcp_server(config, sync_mcp.then_some(entry))
    });

    edits.finish("Cursor")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const COMMENTED: &str = "{\n  // mine\n  \"editor.fontSize\": 13,\n}\n";

    fn paths(dir: &tempfile::TempDir) -> Paths {
        Paths {
            settings: dir.path().join("settings.json"),
            mcp: dir.path().join("mcp.json"),
            backups: dir.path().join("backups"),
        }
    }

    fn sync(paths: &Paths, llm: bool, mcp: bool) -> Result<LaunchResult, String> {
        write_config_at(paths, "http://localhost:3625", "lr-secret", llm, mcp)
    }

    fn read(path: &std::path::Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn mcp_alone_leaves_commented_settings_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(&dir);
        fs::write(&paths.settings, COMMENTED).unwrap();

        let result = sync(&paths, false, true).unwrap();
        assert_eq!(result.modified_files.len(), 1);
        assert_eq!(fs::read_to_string(&paths.settings).unwrap(), COMMENTED);
        assert_eq!(
            read(&paths.mcp)["mcpServers"]["localrouter"]["url"],
            "http://localhost:3625"
        );
    }

    #[test]
    fn llm_settings_are_added_to_a_commented_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(&dir);
        fs::write(&paths.settings, COMMENTED).unwrap();

        let result = sync(&paths, true, false).unwrap();
        assert!(result.message.contains("Comments"), "{}", result.message);
        let settings = read(&paths.settings);
        assert_eq!(settings["editor.fontSize"], 13);
        assert_eq!(settings["openai.apiBaseUrl"], "http://localhost:3625");
        assert_eq!(settings["openai.apiKey"], "lr-secret");

        // The user comments the file again: nothing to change, so it stays.
        let commented = fs::read_to_string(&paths.settings)
            .unwrap()
            .replacen('{', "{ // again", 1);
        fs::write(&paths.settings, &commented).unwrap();
        let result = sync(&paths, true, false).unwrap();
        assert!(result.modified_files.is_empty());
        assert_eq!(fs::read_to_string(&paths.settings).unwrap(), commented);
    }

    #[test]
    fn malformed_settings_are_reported_and_do_not_hold_up_mcp() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(&dir);
        fs::write(&paths.settings, "{ \"open\": ").unwrap();

        let error = sync(&paths, true, true).err().unwrap();
        assert!(error.contains("settings.json"), "{error}");
        assert!(error.contains("mcp.json"), "{error}");
        assert_eq!(fs::read_to_string(&paths.settings).unwrap(), "{ \"open\": ");
        assert!(read(&paths.mcp)["mcpServers"]["localrouter"].is_object());
    }

    #[test]
    fn leaving_the_llm_mode_keeps_the_users_own_key() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(&dir);
        sync(&paths, true, true).unwrap();
        sync(&paths, false, false).unwrap();
        assert_eq!(read(&paths.settings), json!({}));
        assert_eq!(read(&paths.mcp), json!({ "mcpServers": {} }));

        let own = "{\"openai.apiKey\": \"sk-own\"}";
        fs::write(&paths.settings, own).unwrap();
        sync(&paths, false, false).unwrap();
        assert_eq!(fs::read_to_string(&paths.settings).unwrap(), own);
    }
}
