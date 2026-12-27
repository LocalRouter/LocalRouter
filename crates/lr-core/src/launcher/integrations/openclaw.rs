//! OpenClaw integration
//!
//! Config-file only (no try-it-out). Writes TWO files:
//! - **LLM**: `models.providers.localrouter` in `~/.openclaw/openclaw.json`,
//!   and the default model `agents.defaults.model`: only while it names a
//!   LocalRouter model, or when none is set and LocalRouter is the only
//!   configured provider. A default the user chose for another provider
//!   (including OpenClaw's built-in ones) is never replaced.
//! - **MCP**: `mcpServers.localrouter` in `~/.openclaw/config/mcporter.json`
//!   (requires the MCPorter skill: https://clawhub.ai/steipete/mcporter).

use crate::control::commands_clients::{AppCapabilities, LaunchResult};
use crate::launcher::backup;
use crate::launcher::{AppIntegration, ConfigSyncContext};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

use super::json_edits::{object_at, remove_key, set_mcp_server, JsonEdits};

pub struct OpenClawIntegration;

/// Provider key LocalRouter owns in `models.providers`.
const PROVIDER_ID: &str = "localrouter";

/// Model advertised when no model list is available (direct configure).
const FALLBACK_MODEL: &str = "localrouter/auto";

/// Files the integration reads and writes.
struct Paths {
    config: PathBuf,
    mcp: PathBuf,
    backups: PathBuf,
}

impl Paths {
    fn user() -> Self {
        Self {
            config: config_path(),
            mcp: mcporter_config_path(),
            backups: backup::default_backup_dir(),
        }
    }
}

fn config_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".openclaw")
        .join("openclaw.json")
}

/// Environment variable OpenClaw reads for an extra root CA. Node semantics:
/// **additive** to the bundled Mozilla roots, and OpenClaw's own network-proxy
/// docs name this var for exactly the TLS-inspection case.
pub const PROXY_CA_ENV_VAR: &str = "NODE_EXTRA_CA_CERTS";

/// OpenClaw's global env file (`$OPENCLAW_STATE_DIR/.env`, default
/// `~/.openclaw/.env`). This is the documented durable place for proxy
/// settings: the gateway loads it, and `openclaw gateway install` bakes it
/// into the launchd/systemd service definition.
pub fn env_file_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".openclaw")
        .join(".env")
}

/// Keys we own in that file.
pub fn proxy_env_keys() -> [&'static str; 2] {
    ["HTTPS_PROXY", PROXY_CA_ENV_VAR]
}

/// One-off terminal command to launch OpenClaw through the inspection proxy.
pub fn proxy_oneoff_command(proxy_url: &str, ca_cert_path: &str) -> String {
    format!("HTTPS_PROXY={proxy_url} {PROXY_CA_ENV_VAR}={ca_cert_path} openclaw")
}

/// The `.env` fragment that configures the proxy permanently.
pub fn proxy_env_fragment(proxy_url: &str, ca_cert_path: &str) -> String {
    format!("HTTPS_PROXY={proxy_url}\n{PROXY_CA_ENV_VAR}={ca_cert_path}\n")
}

fn mcporter_config_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".openclaw")
        .join("config")
        .join("mcporter.json")
}

impl AppIntegration for OpenClawIntegration {
    fn name(&self) -> &str {
        "OpenClaw"
    }

    fn check_installed(&self) -> AppCapabilities {
        // Audit: only 'openclaw' is documented in public docs.
        // See: https://docs.openclaw.ai/cli/models
        let binary = super::find_binary("openclaw");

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

    fn needs_model_list(&self) -> bool {
        true
    }

    fn configure_permanent(
        &self,
        base_url: &str,
        client_secret: &str,
        _client_id: &str,
    ) -> Result<LaunchResult, String> {
        write_config_at(&Paths::user(), base_url, client_secret, true, true, None)
    }

    fn sync_config(&self, ctx: &ConfigSyncContext) -> Result<LaunchResult, String> {
        write_config_at(
            &Paths::user(),
            &ctx.base_url,
            &ctx.client_secret,
            ctx.should_sync_llm(),
            ctx.should_sync_mcp(),
            Some(ctx.models.as_slice()),
        )
    }
}

fn write_config_at(
    paths: &Paths,
    base_url: &str,
    client_secret: &str,
    sync_llm: bool,
    sync_mcp: bool,
    models: Option<&[String]>,
) -> Result<LaunchResult, String> {
    let mut edits = JsonEdits::new(paths.backups.clone());

    edits.edit(&paths.config, sync_llm, "LLM provider", |config| {
        if !sync_llm {
            let providers = config
                .get_mut("models")
                .and_then(|models| models.get_mut("providers"));
            if let Some(providers) = providers.and_then(Value::as_object_mut) {
                remove_key(providers, PROVIDER_ID);
            }
            release_default_model(config);
            return Ok(());
        }

        let model_ids = match models {
            Some(models) if !models.is_empty() => models.to_vec(),
            _ => vec![FALLBACK_MODEL.to_string()],
        };
        let entries: Vec<Value> = model_ids
            .iter()
            .map(|id| json!({ "id": id, "name": id }))
            .collect();
        let providers = object_at(object_at(config, "models")?, "providers")?;
        let had_other_providers = providers.keys().any(|key| key != PROVIDER_ID);
        providers.insert(
            PROVIDER_ID.to_string(),
            json!({
                "baseUrl": base_url,
                "apiKey": client_secret,
                "api": "openai-completions",
                "models": entries
            }),
        );
        claim_default_model(config, &model_ids, had_other_providers)
    });

    // Requires the MCPorter skill.
    edits.edit(&paths.mcp, sync_mcp, "MCP server", |config| {
        let entry = json!({
            "baseUrl": base_url,
            "headers": { "Authorization": format!("Bearer {client_secret}") }
        });
        set_mcp_server(config, sync_mcp.then_some(entry))?;
        if sync_mcp {
            config.entry("imports").or_insert_with(|| json!([]));
        }
        Ok(())
    });

    edits.finish("OpenClaw")
}

/// OpenClaw's reference to a model of ours: the provider, then the model id.
/// It finds an id that starts with the provider's name, such as
/// `localrouter/auto`, without repeating that name.
fn model_reference(id: &str) -> String {
    match id.strip_prefix(PROVIDER_ID) {
        Some(rest) if rest.starts_with('/') => id.to_string(),
        _ => format!("{PROVIDER_ID}/{id}"),
    }
}

/// The default model, which is either `agents.defaults.model` itself or its
/// `primary`. `None` when it is unset.
fn default_model(config: &Map<String, Value>) -> Option<&str> {
    let model = config.get("agents")?.get("defaults")?.get("model")?;
    let model = model.as_str().or_else(|| model.get("primary")?.as_str())?;
    (!model.is_empty()).then_some(model)
}

/// Whether `reference` names a model of LocalRouter's provider.
fn is_ours(reference: &str) -> bool {
    reference
        .strip_prefix(PROVIDER_ID)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Make a model of ours the default when allowed. One of ours that the user
/// picked stays as long as it is offered.
fn claim_default_model(
    config: &mut Map<String, Value>,
    model_ids: &[String],
    had_other_providers: bool,
) -> Result<(), String> {
    let is_offered = |reference: &str| {
        model_ids.iter().any(|id| {
            reference == model_reference(id) || reference == format!("{PROVIDER_ID}/{id}")
        })
    };
    match default_model(config) {
        Some(current) if !is_ours(current) || is_offered(current) => return Ok(()),
        None if had_other_providers => return Ok(()),
        _ => {}
    }
    let Some(first) = model_ids.first() else {
        return Ok(());
    };
    let defaults = object_at(object_at(config, "agents")?, "defaults")?;
    if defaults.get("model").is_some_and(Value::is_string) {
        defaults.insert("model".to_string(), json!(model_reference(first)));
    } else {
        object_at(defaults, "model")?.insert("primary".to_string(), json!(model_reference(first)));
    }
    Ok(())
}

/// Unset the default model if it is one of ours, with the objects around it
/// that this empties.
fn release_default_model(config: &mut Map<String, Value>) {
    if !default_model(config).is_some_and(is_ours) {
        return;
    }
    let Some(agents) = config.get_mut("agents").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(defaults) = agents.get_mut("defaults").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(model) = defaults.get_mut("model").and_then(Value::as_object_mut) {
        remove_key(model, "primary");
    }
    if defaults
        .get("model")
        .is_some_and(|model| model.as_object().is_none_or(Map::is_empty))
    {
        remove_key(defaults, "model");
    }
    if defaults.is_empty() {
        remove_key(agents, "defaults");
    }
    if agents.is_empty() {
        remove_key(config, "agents");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_env_fragment_uses_additive_node_ca_var() {
        let frag = proxy_env_fragment("http://p", "/ca.pem");
        assert_eq!(frag, "HTTPS_PROXY=http://p\nNODE_EXTRA_CA_CERTS=/ca.pem\n");
    }

    #[test]
    fn merge_preserves_existing_env_entries() {
        let existing = "# openclaw\nOPENCLAW_TOKEN=abc\n";
        let merged = super::super::dotenv::merge_env(
            existing,
            &[("HTTPS_PROXY", "http://p"), (PROXY_CA_ENV_VAR, "/ca.pem")],
        );
        assert_eq!(
            merged,
            "# openclaw\nOPENCLAW_TOKEN=abc\nHTTPS_PROXY=http://p\nNODE_EXTRA_CA_CERTS=/ca.pem\n"
        );
    }

    #[test]
    fn oneoff_command_carries_both_vars() {
        let cmd = proxy_oneoff_command("http://p", "/ca.pem");
        assert_eq!(
            cmd,
            "HTTPS_PROXY=http://p NODE_EXTRA_CA_CERTS=/ca.pem openclaw"
        );
    }

    fn paths(dir: &tempfile::TempDir) -> Paths {
        Paths {
            config: dir.path().join("openclaw.json"),
            mcp: dir.path().join("mcporter.json"),
            backups: dir.path().join("backups"),
        }
    }

    /// The config after a sync of `before` with these models offered; `None`
    /// is a client that left the LLM gateway mode.
    fn synced(before: Value, offered: Option<&[&str]>) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(&dir);
        std::fs::write(&paths.config, before.to_string()).unwrap();
        let models: Vec<String> = offered
            .unwrap_or_default()
            .iter()
            .map(|id| id.to_string())
            .collect();
        write_config_at(
            &paths,
            "http://localhost:3625",
            "lr-secret",
            offered.is_some(),
            false,
            Some(models.as_slice()),
        )
        .unwrap();
        serde_json::from_str(&std::fs::read_to_string(&paths.config).unwrap()).unwrap()
    }

    fn with_default(model: Value) -> Value {
        json!({ "agents": { "defaults": { "model": model } } })
    }

    #[test]
    fn a_default_of_another_provider_is_never_replaced() {
        for chosen in [json!({ "primary": "anthropic/x" }), json!("anthropic/x")] {
            let config = synced(with_default(chosen.clone()), Some(&["localrouter/auto"]));
            assert_eq!(config["agents"]["defaults"]["model"], chosen);
            assert!(config["models"]["providers"]["localrouter"].is_object());
            // Nor removed with our provider.
            let config = synced(config, None);
            assert_eq!(config["agents"]["defaults"]["model"], chosen);
            assert!(config["models"]["providers"]["localrouter"].is_null());
        }
    }

    #[test]
    fn an_unset_default_is_claimed_only_for_the_sole_provider() {
        let config = synced(json!({}), Some(&["openai/gpt-x", "localrouter/auto"]));
        assert_eq!(
            config["agents"]["defaults"]["model"]["primary"],
            "localrouter/openai/gpt-x"
        );
        let other = json!({ "models": { "providers": { "mine": {} } } });
        let config = synced(other, Some(&["localrouter/auto"]));
        assert!(config["agents"].is_null());
    }

    #[test]
    fn a_picked_model_of_ours_stays_while_it_is_offered() {
        let offered: &[&str] = &["localrouter/auto", "openai/gpt-x"];
        for (picked, expected) in [
            ("localrouter/openai/gpt-x", "localrouter/openai/gpt-x"),
            ("localrouter/auto", "localrouter/auto"),
            (
                "localrouter/localrouter/auto",
                "localrouter/localrouter/auto",
            ),
            ("localrouter/openai/gone", "localrouter/auto"),
        ] {
            let config = synced(with_default(json!({ "primary": picked })), Some(offered));
            let model = &config["agents"]["defaults"]["model"];
            assert_eq!(model["primary"], expected);
            let config = synced(with_default(json!(picked)), Some(offered));
            assert_eq!(config["agents"]["defaults"]["model"], expected);
        }
    }

    #[test]
    fn leaving_the_llm_mode_clears_a_default_of_ours() {
        let configured = synced(json!({ "theme": "dark" }), Some(&["localrouter/auto"]));
        let config = synced(configured, None);
        assert_eq!(
            config,
            json!({ "theme": "dark", "models": { "providers": {} } })
        );
        // Also without our provider entry, and with the user's fallbacks kept.
        let left = with_default(json!({
            "primary": "localrouter/auto",
            "fallbacks": ["anthropic/x"]
        }));
        let config = synced(left, None);
        assert_eq!(
            config["agents"]["defaults"]["model"],
            json!({ "fallbacks": ["anthropic/x"] })
        );
        assert_eq!(
            synced(with_default(json!("localrouter/auto")), None),
            json!({})
        );
    }

    #[test]
    fn a_commented_config_is_read_and_left_alone_when_nothing_changes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(&dir);
        let commented = "{\n  // mine\n  \"theme\": \"dark\",\n}\n";
        std::fs::write(&paths.config, commented).unwrap();
        write_config_at(&paths, "http://localhost:3625", "s", false, true, None).unwrap();
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), commented);
        assert!(paths.mcp.exists());
    }
}
