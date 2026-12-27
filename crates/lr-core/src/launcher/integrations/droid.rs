//! Droid integration
//!
//! Config-file only (no try-it-out). Writes TWO files:
//! - LLM: `~/.factory/settings.json` (customModels)
//! - MCP: `~/.factory/mcp.json` (separate file)

use crate::control::commands_clients::{AppCapabilities, LaunchResult};
use crate::launcher::backup;
use crate::launcher::{AppIntegration, ConfigSyncContext};
use serde_json::{json, Value};
use std::path::PathBuf;

use super::json_edits::{set_mcp_server, JsonEdits};

pub struct DroidIntegration;

fn settings_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".factory")
        .join("settings.json")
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
        .join(".factory")
        .join("mcp.json")
}

impl AppIntegration for DroidIntegration {
    fn name(&self) -> &str {
        "Droid"
    }

    fn check_installed(&self) -> AppCapabilities {
        let binary = super::find_binary("droid");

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
        let is_ours =
            |model: &Value| model.get("model").and_then(Value::as_str) == Some("localrouter");
        if !sync_llm {
            if let Some(models) = settings
                .get_mut("customModels")
                .and_then(Value::as_array_mut)
            {
                models.retain(|model| !is_ours(model));
            }
            return Ok(());
        }
        let entry = json!({
            "model": "localrouter",
            "baseUrl": base_url,
            "apiKey": client_secret,
            "provider": "generic-chat-completion-api"
        });
        let models = settings
            .entry("customModels")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Expected \"customModels\" to be a list")?;
        match models.iter_mut().find(|model| is_ours(model)) {
            Some(existing) => *existing = entry,
            None => models.push(entry),
        }
        Ok(())
    });

    edits.edit(&paths.mcp, sync_mcp, "MCP", |config| {
        let entry = json!({
            "type": "http",
            "url": base_url,
            "headers": { "Authorization": format!("Bearer {client_secret}") }
        });
        set_mcp_server(config, sync_mcp.then_some(entry))
    });

    edits.finish("Droid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn unreadable_settings_do_not_hold_up_mcp() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            settings: dir.path().join("settings.json"),
            mcp: dir.path().join("mcp.json"),
            backups: dir.path().join("backups"),
        };
        let sync = |llm| write_config_at(&paths, "http://localhost:3625", "lr-secret", llm, true);
        fs::write(&paths.settings, "{ broken").unwrap();
        assert!(sync(false).is_err());
        let mcp: Value = serde_json::from_str(&fs::read_to_string(&paths.mcp).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["localrouter"]["type"], "http");

        // The user's models keep their place around ours.
        fs::write(
            &paths.settings,
            r#"{"customModels": [{"model": "a"}, {"model": "localrouter"}, {"model": "b"}]}"#,
        )
        .unwrap();
        sync(true).unwrap();
        let settings: Value =
            serde_json::from_str(&fs::read_to_string(&paths.settings).unwrap()).unwrap();
        assert_eq!(settings["customModels"][1]["apiKey"], "lr-secret");
        assert_eq!(settings["customModels"][2]["model"], "b");
        assert!(sync(true).unwrap().modified_files.is_empty());
    }
}
