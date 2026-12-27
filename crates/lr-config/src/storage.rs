//! Configuration storage - loading and saving YAML files

use super::{migration, validation, AppConfig, ProviderType, Strategy};
use chrono::Utc;
use lr_types::{AppError, AppResult};
use lr_utils::paths;
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::{debug, error, info, warn};

/// Auto-create a strategy for any client whose `strategy_id` doesn't
/// resolve to an existing strategy.
///
/// Run on every config load (after migration, before validation) so a
/// client that lost its strategy — through any path: partial save,
/// past bug, manual config edit, copying a config from a different
/// machine — gets a fresh default strategy and recovers automatically
/// instead of dead-ending in the UI with "Strategy not found".
///
/// The new strategy uses `Strategy::new_for_client(client.id, client.name)`
/// so it's parented to the client and matches what the create-client
/// path would have produced originally.
/// Drop stale legacy-shape "ChatGPT Plus" provider entries that were
/// stored as `Custom` (openai_compatible) before the dedicated
/// `openai-chatgpt-plus` factory existed. Such entries:
///   - fail to load every startup with `"base_url is required"`,
///   - block re-adding ChatGPT Plus from the UI because the name
///     collision triggers `"Duplicate provider name: ChatGPT Plus"`
///     in `validate_providers`,
///   - have no salvageable runtime state — the OAuth token lives in
///     the keychain, not the config row.
///
/// We drop them iff:
///   - `provider_type == Custom`,
///   - `provider_config` is empty / missing `base_url`,
///   - `name == "ChatGPT Plus"` (case-insensitive).
fn heal_stale_chatgpt_plus(config: &mut AppConfig) {
    let before = config.providers.len();
    config.providers.retain(|p| {
        let is_chatgpt_plus = p.name.eq_ignore_ascii_case("ChatGPT Plus");
        let is_custom = matches!(p.provider_type, ProviderType::Custom);
        let has_base_url = p
            .provider_config
            .as_ref()
            .and_then(|v| v.as_object())
            .and_then(|o| o.get("base_url"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        if is_chatgpt_plus && is_custom && !has_base_url {
            warn!(
                "Dropping stale legacy-shape 'ChatGPT Plus' provider entry (Custom without base_url) — re-add via the UI to use the dedicated openai-chatgpt-plus factory."
            );
            false
        } else {
            true
        }
    });
    let dropped = before - config.providers.len();
    if dropped > 0 {
        info!(
            "Healed {} stale legacy 'ChatGPT Plus' provider entr{}.",
            dropped,
            if dropped == 1 { "y" } else { "ies" }
        );
    }
}

fn heal_orphan_client_strategies(config: &mut AppConfig) {
    use std::collections::HashSet;
    let mut known: HashSet<String> = config.strategies.iter().map(|s| s.id.clone()).collect();
    let mut to_create: Vec<(String, String)> = Vec::new();
    for client in &config.clients {
        if known.insert(client.strategy_id.clone()) {
            warn!(
                "Client '{}' references missing strategy '{}'; auto-creating it (self-heal on load).",
                client.name, client.strategy_id
            );
            // Reuse the dangling strategy_id so the client → strategy
            // link stays intact without mutating the client.
            let new_strategy = Strategy::new_for_client_with_id(
                client.strategy_id.clone(),
                client.id.clone(),
                client.name.clone(),
            );
            to_create.push((new_strategy.id.clone(), client.name.clone()));
            config.strategies.push(new_strategy);
        }
    }
    if !to_create.is_empty() {
        info!(
            "Healed {} orphan client(s) by auto-creating their strategies: {:?}",
            to_create.len(),
            to_create.iter().map(|(_, n)| n).collect::<Vec<_>>()
        );
    }
}

/// Maximum number of timestamped backups to keep
const MAX_BACKUPS: usize = 3;

/// Maximum allowed config file size (10 MB)
const MAX_CONFIG_FILE_SIZE: u64 = 10 * 1024 * 1024;

/// Load configuration from a file
///
/// If the file doesn't exist, returns a default configuration.
/// If the file exists but is invalid, tries to recover from backups.
/// Only returns an error if all recovery attempts fail.
pub async fn load_config(path: &Path) -> AppResult<AppConfig> {
    // Ensure config directory exists
    if let Some(parent) = path.parent() {
        paths::ensure_dir_exists(&parent.to_path_buf())?;
    }

    // Check if file exists
    if !path.exists() {
        info!(
            "Configuration file not found at {:?}, creating default configuration",
            path
        );
        let default_config = AppConfig::default();
        save_config(&default_config, path).await?;
        return Ok(default_config);
    }

    // Try to load from main file
    match load_config_from_file(path).await {
        Ok(config) => {
            info!("Configuration loaded successfully from {:?}", path);
            Ok(config)
        }
        Err(main_error) => {
            error!(
                "Failed to load configuration from {:?}: {}",
                path, main_error
            );

            // Try to recover from backups
            if let Some(parent) = path.parent() {
                let backups = list_backups(parent).await;
                if !backups.is_empty() {
                    info!("Attempting to recover from {} backup(s)...", backups.len());

                    for backup_path in &backups {
                        match load_config_from_file(backup_path).await {
                            Ok(config) => {
                                warn!("Recovered configuration from backup: {:?}", backup_path);
                                // Save the recovered config as the main file
                                // (this also creates a new backup of the corrupted file)
                                if let Err(e) = save_config(&config, path).await {
                                    warn!("Failed to save recovered config: {}", e);
                                }
                                return Ok(config);
                            }
                            Err(e) => {
                                debug!("Backup {:?} also failed: {}", backup_path, e);
                            }
                        }
                    }

                    error!("All {} backup(s) failed to load", backups.len());
                }
            }

            // All recovery attempts failed
            Err(main_error)
        }
    }
}

/// SHA-256 of a config file's exact bytes.
///
/// Identifies what is on disk without any reference to time: the save path
/// records the hash of what it wrote, so the file watcher can tell the app's
/// own writes from someone else's edit.
pub type ContentHash = [u8; 32];

/// Hash config file bytes.
pub fn content_hash(bytes: &[u8]) -> ContentHash {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

/// Turn config file bytes into a validated configuration: size check, parse,
/// migrate, self-heal, validate.
///
/// Pure with respect to the filesystem — it reads nothing, writes nothing and
/// never falls back to a backup — so it is safe to run against a file the
/// user is in the middle of editing.
pub(crate) fn parse_config_bytes(bytes: &[u8]) -> AppResult<AppConfig> {
    if bytes.len() as u64 > MAX_CONFIG_FILE_SIZE {
        return Err(AppError::Config(format!(
            "Config file too large: {} bytes (max {} bytes)",
            bytes.len(),
            MAX_CONFIG_FILE_SIZE
        )));
    }
    let contents = std::str::from_utf8(bytes)
        .map_err(|e| AppError::Config(format!("Failed to read configuration file: {}", e)))?;

    // Parse YAML
    let mut config: AppConfig = serde_yaml::from_str(contents)
        .map_err(|e| AppError::Config(format!("Failed to parse configuration YAML: {}", e)))?;

    // Migrate if necessary
    if config.version < super::CONFIG_VERSION {
        warn!(
            "Configuration version {} is outdated (current: {}), migrating...",
            config.version,
            super::CONFIG_VERSION
        );
        config = migration::migrate_config(config)?;
    }

    // Self-heal: auto-create strategies for any client whose
    // `strategy_id` doesn't resolve to a real strategy. This recovers
    // from any past state where strategy creation succeeded but the
    // strategy got dropped (e.g. partial save, corrupt config copy,
    // or a prior bug). Without this, the LLM tab shows
    // "Strategy not found" for the affected client.
    heal_orphan_client_strategies(&mut config);

    // Self-heal: drop stale "ChatGPT Plus" entries that predate the
    // dedicated `openai-chatgpt-plus` factory. Older configs stored
    // it as `Custom` (openai_compatible) without a base_url, which
    // fails to load every startup. Without this, re-adding ChatGPT
    // Plus from the UI errors out with "Duplicate provider name".
    heal_stale_chatgpt_plus(&mut config);

    // Self-heal: MCP servers whose tools would have the same names
    heal_shared_mcp_slugs(&mut config);

    // Validate configuration
    validation::validate_config(&config)?;

    Ok(config)
}

/// Work that follows every successful load from disk.
///
/// In production, migrate any plaintext secrets file to the system keychain.
/// This runs on every config load so the user can copy dev config to prod at any time.
#[cfg_attr(debug_assertions, allow(unused_variables))]
pub(crate) fn after_load(config: &AppConfig) {
    #[cfg(not(debug_assertions))]
    migrate_secrets_file_to_keychain(config);
}

/// Number each MCP server whose slug an earlier one has already
/// ([`super::unique_mcp_server_name`]). The first keeps its name and with it
/// the names of its tools.
fn heal_shared_mcp_slugs(config: &mut AppConfig) {
    let servers = &mut config.mcp_servers;
    for i in 1..servers.len() {
        let slug = super::mcp_server_slug(&servers[i].name);
        if !servers[..i]
            .iter()
            .any(|earlier| super::mcp_server_slug(&earlier.name) == slug)
        {
            continue;
        }
        let others = servers.iter().enumerate().filter(|(j, _)| *j != i);
        let name = super::unique_mcp_server_name(
            &servers[i].name,
            others.map(|(_, server)| server.name.as_str()),
        );
        warn!(
            "MCP server '{}' is now '{}': another server has the same tool prefix",
            servers[i].name, name
        );
        servers[i].name = name;
    }
}

/// Load and parse configuration from a specific file
async fn load_config_from_file(path: &Path) -> AppResult<AppConfig> {
    debug!("Loading configuration from {:?}", path);

    // Check file size before reading to prevent excessive memory usage
    let metadata = fs::metadata(path)
        .await
        .map_err(|e| AppError::Config(format!("Failed to read config metadata: {}", e)))?;
    if metadata.len() > MAX_CONFIG_FILE_SIZE {
        return Err(AppError::Config(format!(
            "Config file too large: {} bytes (max {} bytes)",
            metadata.len(),
            MAX_CONFIG_FILE_SIZE
        )));
    }

    // Read file contents
    let contents = fs::read(path)
        .await
        .map_err(|e| AppError::Config(format!("Failed to read configuration file: {}", e)))?;

    let config = parse_config_bytes(&contents)?;
    after_load(&config);
    Ok(config)
}

/// Save configuration to a file
///
/// Creates a timestamped backup of the existing file before writing.
/// Keeps up to MAX_BACKUPS most recent backups.
pub async fn save_config(config: &AppConfig, path: &Path) -> AppResult<()> {
    save_config_hashed(config, path).await.map(|_| ())
}

/// [`save_config`], returning the hash of the bytes that are now on disk.
pub(crate) async fn save_config_hashed(config: &AppConfig, path: &Path) -> AppResult<ContentHash> {
    debug!("Saving configuration to {:?}", path);

    // Ensure parent directory exists
    if let Some(parent) = path.parent() {
        paths::ensure_dir_exists(&parent.to_path_buf())?;
    }

    // Validate before saving
    validation::validate_config(config)?;

    // Create timestamped backup of existing file
    if path.exists() {
        if let Some(parent) = path.parent() {
            let backup_path = unused_backup_path(parent);

            if let Err(e) = fs::copy(path, &backup_path).await {
                warn!("Failed to create backup: {}", e);
            } else {
                debug!("Created timestamped backup at {:?}", backup_path);

                // Set restrictive file permissions on backup file (Unix only)
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let permissions = std::fs::Permissions::from_mode(0o600);
                    if let Err(e) = std::fs::set_permissions(&backup_path, permissions) {
                        warn!("Failed to set backup file permissions: {}", e);
                    }
                }

                // Clean up old backups
                cleanup_old_backups(parent).await;
            }
        }
    }

    // Serialize to YAML
    let yaml = serde_yaml::to_string(config).map_err(|e| {
        AppError::Config(format!("Failed to serialize configuration to YAML: {}", e))
    })?;

    // Write to temporary file first (use unique name to avoid races between concurrent saves)
    let unique_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = path.with_extension(format!("yaml.tmp.{}", unique_id));

    // Use explicit file operations with sync to ensure data is written before rename
    {
        use tokio::io::AsyncWriteExt;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temp_path).await.map_err(|e| {
            AppError::Config(format!(
                "Failed to create temp file '{}': {}",
                temp_path.display(),
                e
            ))
        })?;
        file.write_all(yaml.as_bytes()).await.map_err(|e| {
            AppError::Config(format!(
                "Failed to write to temp file '{}': {}",
                temp_path.display(),
                e
            ))
        })?;
        file.sync_all().await.map_err(|e| {
            AppError::Config(format!(
                "Failed to sync temp file '{}': {}",
                temp_path.display(),
                e
            ))
        })?;
    }

    // Verify temp file exists before attempting rename
    if !temp_path.exists() {
        return Err(AppError::Config(format!(
            "Temp file '{}' does not exist after write (possible race condition)",
            temp_path.display()
        )));
    }

    // Atomically rename temporary file to actual file
    if let Err(e) = fs::rename(&temp_path, path).await {
        // Clean up the temp file on failure
        let _ = fs::remove_file(&temp_path).await;
        return Err(AppError::Config(format!(
            "Failed to rename '{}' to '{}': {}",
            temp_path.display(),
            path.display(),
            e
        )));
    }

    // Set restrictive file permissions on Unix (owner read/write only)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::Permissions::from_mode(0o600);
        if let Err(e) = std::fs::set_permissions(path, permissions) {
            warn!("Failed to set config file permissions: {}", e);
        }
    }

    info!("Configuration saved successfully to {:?}", path);
    Ok(content_hash(yaml.as_bytes()))
}

/// `settings.yaml.backup.<UTC timestamp>`, with `.001`, `.002`, … appended when
/// a backup of the same second exists: a second save within that second
/// must not overwrite the first one's backup, which may be the only copy of
/// an outside edit the save replaced.
fn unused_backup_path(dir: &Path) -> PathBuf {
    let base = format!(
        "settings.yaml.backup.{}",
        Utc::now().format("%Y%m%d-%H%M%S")
    );
    let mut candidate = dir.join(&base);
    let mut n = 1;
    while candidate.exists() && n < 1000 {
        candidate = dir.join(format!("{base}.{n:03}"));
        n += 1;
    }
    candidate
}

/// List available backup files, sorted by most recent first
async fn list_backups(dir: &Path) -> Vec<PathBuf> {
    let mut backups = Vec::new();

    // Read directory entries
    let mut entries = match fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) => {
            debug!("Failed to read backup directory: {}", e);
            return backups;
        }
    };

    // Collect backup files
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            // Match both old-style .yaml.backup and new timestamped .yaml.backup.YYYYMMDD-HHMMSS
            if name.starts_with("settings.yaml.backup") {
                backups.push(path);
            }
        }
    }

    // Sort by filename descending (newer timestamps come first)
    // Timestamped backups sort naturally: settings.yaml.backup.20260125-120000 > settings.yaml.backup.20260124-120000
    // Old-style settings.yaml.backup sorts after timestamped ones (no timestamp = older)
    backups.sort_by(|a, b| {
        let a_name = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let b_name = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        b_name.cmp(a_name)
    });

    backups
}

/// Clean up old backups, keeping only the most recent MAX_BACKUPS
async fn cleanup_old_backups(dir: &Path) {
    let backups = list_backups(dir).await;

    if backups.len() > MAX_BACKUPS {
        for backup_path in backups.into_iter().skip(MAX_BACKUPS) {
            if let Err(e) = fs::remove_file(&backup_path).await {
                debug!(
                    "Failed to remove old backup {}: {} (may have been cleaned up by another process)",
                    backup_path.display(),
                    e
                );
            } else {
                debug!("Removed old backup: {:?}", backup_path);
            }
        }
    }
}

#[cfg(any(not(debug_assertions), test))]
/// Secret keys ("service:account", the secrets.json format) the config refers to.
fn referenced_secret_keys(config: &super::AppConfig) -> std::collections::HashSet<String> {
    use super::{
        McpAuthConfig, CLIENT_KEYRING_SERVICE, MCP_KEYRING_SERVICE, OAUTH_CLIENT_KEYRING_SERVICE,
        PROVIDER_KEYRING_SERVICE,
    };
    use std::collections::HashSet;

    // Build the set of secret keys that are actually referenced by the config.
    // Key format in secrets.json is "service:account".
    let mut referenced_keys: HashSet<String> = HashSet::new();

    // Providers: "LocalRouter-Providers:{provider_name}"
    for provider in &config.providers {
        referenced_keys.insert(format!("{}:{}", PROVIDER_KEYRING_SERVICE, provider.name));
    }

    // MCP servers: "LocalRouter-McpServers:{ref_uuid}"
    for server in &config.mcp_servers {
        if let Some(ref auth_config) = server.auth_config {
            match auth_config {
                McpAuthConfig::BearerToken { token_ref } => {
                    referenced_keys.insert(format!("{}:{}", MCP_KEYRING_SERVICE, token_ref));
                    if token_ref == crate::LEGACY_PENDING_BEARER_TOKEN_REF {
                        referenced_keys.insert(format!("{}:{}", MCP_KEYRING_SERVICE, server.id));
                    }
                }
                McpAuthConfig::CustomHeaders { header_refs } => {
                    for ref_key in header_refs.values() {
                        referenced_keys.insert(format!("{}:{}", MCP_KEYRING_SERVICE, ref_key));
                    }
                }
                McpAuthConfig::EnvVars { env_refs } => {
                    for ref_key in env_refs.values() {
                        referenced_keys.insert(format!("{}:{}", MCP_KEYRING_SERVICE, ref_key));
                    }
                }
                McpAuthConfig::OAuth {
                    client_secret_ref, ..
                }
                | McpAuthConfig::OAuthBrowser {
                    client_secret_ref, ..
                } => {
                    referenced_keys
                        .insert(format!("{}:{}", MCP_KEYRING_SERVICE, client_secret_ref));
                }
                McpAuthConfig::None => {}
            }
        }
    }

    // Clients: "LocalRouter-Clients:{client_id}"
    for client in &config.clients {
        referenced_keys.insert(format!("{}:{}", CLIENT_KEYRING_SERVICE, client.id));
    }

    // OAuth clients: "LocalRouter-OAuthClients:{oauth_client_id}"
    for oauth_client in &config.oauth_clients {
        referenced_keys.insert(format!(
            "{}:{}",
            OAUTH_CLIENT_KEYRING_SERVICE, oauth_client.id
        ));
    }

    referenced_keys
}

/// Migrate secrets from a plaintext secrets.json file to the system keychain.
///
/// When the user copies their dev config directory to production, the file-based
/// keychain (`secrets.json`) comes along. This function cross-references the secrets
/// against the loaded config, stores referenced secrets in the OS keychain, and
/// deletes the file (and any backup copies).
///
/// Runs on every config load (not a one-time migration) so the user can re-copy
/// dev config to prod at any time.
///
/// No-op if:
/// - `LOCALROUTER_KEYCHAIN` is set to `"file"`
/// - The file is where credentials belong, as on Linux with a background service
/// - The secrets file does not exist
#[cfg(not(debug_assertions))]
fn migrate_secrets_file_to_keychain(config: &super::AppConfig) {
    use lr_api_keys::keychain_trait::{KeychainStorage, SystemKeychain};

    // If the user explicitly wants file-based storage, don't migrate
    if matches!(std::env::var("LOCALROUTER_KEYCHAIN").as_deref(), Ok("file")) {
        return;
    }

    let secrets_path = match lr_utils::paths::secrets_file() {
        Ok(p) => p,
        Err(e) => {
            warn!("Could not resolve secrets file path: {}", e);
            return;
        }
    };

    if !secrets_path.exists() || lr_api_keys::handover::uses_file(&secrets_path) {
        return;
    }

    info!(
        "Found plaintext secrets file at {}, migrating to system keychain...",
        secrets_path.display()
    );

    // Read and parse the secrets file
    let contents = match std::fs::read_to_string(&secrets_path) {
        Ok(c) => c,
        Err(e) => {
            warn!("Failed to read secrets file: {}", e);
            return;
        }
    };

    if contents.trim().is_empty() {
        cleanup_secrets_files(&secrets_path);
        info!("Removed empty secrets file");
        return;
    }

    let secrets: std::collections::HashMap<String, String> = match serde_json::from_str(&contents) {
        Ok(s) => s,
        Err(e) => {
            warn!("Failed to parse secrets file: {}", e);
            return;
        }
    };

    if secrets.is_empty() {
        cleanup_secrets_files(&secrets_path);
        info!("Removed empty secrets file");
        return;
    }

    let referenced_keys = referenced_secret_keys(config);

    // Migrate referenced secrets to system keychain
    let system_keychain = SystemKeychain;
    let mut migrated = 0u32;
    let mut skipped = 0u32;
    let mut errors = 0u32;

    for (key, secret) in &secrets {
        if !referenced_keys.contains(key) {
            skipped += 1;
            continue;
        }

        let Some((service, account)) = key.split_once(':') else {
            warn!("Skipping secret with invalid key format: {}", key);
            continue;
        };

        match system_keychain.store(service, account, secret) {
            Ok(()) => {
                info!("Migrated secret {}:{} to system keychain", service, account);
                migrated += 1;
            }
            Err(e) => {
                warn!(
                    "Failed to migrate secret {}:{} to system keychain: {}",
                    service, account, e
                );
                errors += 1;
            }
        }
    }

    info!(
        "Secrets migration: {} migrated, {} skipped (not in config), {} errors (total {} in file)",
        migrated,
        skipped,
        errors,
        secrets.len()
    );

    if errors > 0 {
        warn!(
            "Some secrets failed to migrate ({} errors). Keeping secrets file for retry on next launch.",
            errors
        );
        return;
    }

    cleanup_secrets_files(&secrets_path);
    info!(
        "Deleted secrets file and backups: {}",
        secrets_path.display()
    );
}

/// Delete the secrets file and any backup/leftover copies in the same directory.
#[cfg(not(debug_assertions))]
fn cleanup_secrets_files(secrets_path: &Path) {
    // Delete the main file
    if let Err(e) = std::fs::remove_file(secrets_path) {
        warn!("Failed to delete secrets file: {}", e);
    }

    // Clean up any backup files (e.g. secrets.json.bak, secrets.json.backup.*)
    if let Some(dir) = secrets_path.parent() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                // Match secrets.json.* but not the main file itself (already deleted)
                if name_str.starts_with("secrets.json.") {
                    if let Err(e) = std::fs::remove_file(entry.path()) {
                        warn!("Failed to delete secrets backup {}: {}", name_str, e);
                    } else {
                        debug!("Deleted secrets backup: {}", name_str);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LogLevel, LoggingConfig, ServerConfig};
    use tempfile::TempDir;

    #[test]
    fn loaded_mcp_servers_have_tool_prefixes_of_their_own() {
        let server = |name: &str| {
            crate::McpServerConfig::new(
                name.to_string(),
                crate::McpTransportType::Stdio,
                crate::McpTransportConfig::Stdio {
                    command: "true".to_string(),
                    args: vec![],
                    env: Default::default(),
                    cwd: None,
                },
            )
        };
        let names = ["Gmail", "gmail", "Gmail (2)", "猫", "犬", "Files"];
        let config = AppConfig {
            mcp_servers: names.map(server).to_vec(),
            ..Default::default()
        };
        let load = |config: &AppConfig| {
            let yaml = serde_yaml::to_string(config).unwrap();
            parse_config_bytes(yaml.as_bytes()).unwrap()
        };
        let names = |config: &AppConfig| -> Vec<String> {
            config.mcp_servers.iter().map(|s| s.name.clone()).collect()
        };
        let loaded = load(&config);
        assert_eq!(
            names(&loaded),
            [
                "Gmail",
                "gmail (3)",
                "Gmail (2)",
                "猫",
                "犬 (mcp-1)",
                "Files"
            ]
        );
        assert_eq!(names(&load(&loaded)), names(&loaded), "once");
    }

    #[tokio::test]
    async fn saves_within_one_second_keep_each_others_backups() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.yaml");
        std::fs::write(&path, b"# an edit only the backup keeps\n").unwrap();
        let mut config = AppConfig::default();
        save_config(&config, &path).await.unwrap();
        config.server.port = 4999;
        save_config(&config, &path).await.unwrap();

        let backups: Vec<Vec<u8>> = list_backups(dir.path())
            .await
            .iter()
            .map(|p| std::fs::read(p).unwrap())
            .collect();
        assert_eq!(backups.len(), 2);
        assert!(backups
            .iter()
            .any(|b| b.as_slice() == b"# an edit only the backup keeps\n"));
        // Newest first, also within one second.
        let names: Vec<String> = list_backups(dir.path())
            .await
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(names[0] > names[1], "{names:?}");
    }

    #[test]
    fn legacy_pending_bearer_token_keeps_its_bare_id_secret() {
        let server = |id: &str, token_ref: &str| crate::McpServerConfig {
            id: id.to_string(),
            name: id.to_string(),
            transport: crate::McpTransportType::HttpSse,
            transport_config: crate::McpTransportConfig::HttpSse {
                url: "https://example.com/mcp".to_string(),
                headers: Default::default(),
            },
            auth_config: Some(crate::McpAuthConfig::BearerToken {
                token_ref: token_ref.to_string(),
            }),
            discovered_oauth: None,
            oauth_config: None,
            enabled: true,
            created_at: chrono::Utc::now(),
            capability_snapshot: None,
        };
        let config = AppConfig {
            mcp_servers: vec![
                server("legacy", crate::LEGACY_PENDING_BEARER_TOKEN_REF),
                server("current", &crate::mcp_bearer_token_account("current")),
            ],
            ..Default::default()
        };

        let keys = referenced_secret_keys(&config);

        assert!(keys.contains("LocalRouter-McpServers:legacy"));
        assert!(keys.contains("LocalRouter-McpServers:current_bearer_token"));
        assert!(!keys.contains("LocalRouter-McpServers:current"));
    }

    /// A settings file as written by 0.0.153 (config v28) with RouteLLM on.
    const ROUTELLM_0_0_153_YAML: &str = r#"
version: 28
server:
  host: 127.0.0.1
  port: 3625
  enable_cors: true
providers:
- name: OpenAI
  provider_type: open_a_i
  enabled: true
- name: Ollama
  provider_type: ollama
  enabled: true
  provider_config:
    base_url: http://localhost:11434
clients:
- id: client-1
  name: Coding agent
  enabled: true
  created_at: 2026-09-30T12:00:00Z
  strategy_id: strategy-1
strategies:
- id: strategy-1
  name: Coding agent
  parent: client-1
  auto_config:
    permission: allow
    model_name: auto
    prioritized_models:
    - - OpenAI
      - gpt-5
    available_models: []
    routellm_config:
      enabled: true
      threshold: 0.3
      weak_models:
      - - Ollama
        - qwen3:8b
  rate_limits: []
  free_tier_only: false
routellm_settings:
  onnx_model_path: /Users/example/.localrouter/routellm/model
  tokenizer_path: /Users/example/.localrouter/routellm/tokenizer
  idle_timeout_secs: 600
  download_status:
    state: downloaded
    progress: 1.0
    current_file: null
    total_bytes: 440000000
    downloaded_bytes: 440000000
    error: null
"#;

    #[tokio::test]
    async fn routellm_0_0_153_yaml_loads_validates_and_saves_routing_policy() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.yaml");
        fs::write(&path, ROUTELLM_0_0_153_YAML).await.unwrap();

        let loaded = load_config(&path).await.unwrap();
        validation::validate_config(&loaded).unwrap();
        let auto = loaded.strategies[0].auto_config.as_ref().unwrap();
        assert_eq!(
            auto.prioritized_models,
            vec![("OpenAI".into(), "gpt-5".into())]
        );
        let policy = auto.routing_policy.as_ref().unwrap();
        assert!(policy.enabled);
        assert!(policy.decision_model.is_none());
        assert_eq!(policy.default_route, "thorough");
        assert_eq!(
            policy.options[1].models,
            vec![("Ollama".into(), "qwen3:8b".into())]
        );
        assert_eq!(
            policy.setup_issue(),
            Some(crate::RoutingPolicyIssue::NeedsDecisionModel)
        );

        save_config(&loaded, &path).await.unwrap();
        let saved = fs::read_to_string(&path).await.unwrap();
        assert!(saved.contains("routing_policy:"), "{saved}");
        assert!(!saved.contains("routellm"), "{saved}");
        let reloaded = load_config(&path).await.unwrap();
        assert_eq!(reloaded.strategies, loaded.strategies);
    }

    #[tokio::test]
    async fn shared_orphan_strategy_is_healed_once() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.yaml");
        let config = AppConfig {
            clients: vec![
                crate::Client::new_with_strategy("First".into(), "missing".into()),
                crate::Client::new_with_strategy("Second".into(), "missing".into()),
            ],
            ..Default::default()
        };
        fs::write(&path, serde_yaml::to_string(&config).unwrap())
            .await
            .unwrap();
        let loaded = load_config(&path).await.unwrap();
        assert_eq!(
            loaded
                .strategies
                .iter()
                .filter(|strategy| strategy.id == "missing")
                .count(),
            1
        );
        assert!(loaded
            .clients
            .iter()
            .all(|client| client.strategy_id == "missing"));
        validation::validate_config(&loaded).unwrap();
    }

    #[tokio::test]
    async fn test_save_and_load_config() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("settings.yaml");

        // Create a custom config
        let config = AppConfig {
            server: ServerConfig {
                host: "0.0.0.0".to_string(),
                port: 8080,
                enable_cors: false,
                max_request_body_bytes: 32 * 1024 * 1024,
                large_body_budget_bytes: 64 * 1024 * 1024,
                ..ServerConfig::default()
            },
            ..Default::default()
        };

        // Save config
        save_config(&config, &config_path).await.unwrap();

        // Load config
        let loaded_config = load_config(&config_path).await.unwrap();

        // Verify
        assert_eq!(loaded_config.server.host, "0.0.0.0");
        assert_eq!(loaded_config.server.port, 8080);
        assert!(!loaded_config.server.enable_cors);
        assert_eq!(
            loaded_config.server.max_request_body_bytes,
            32 * 1024 * 1024
        );
        assert_eq!(
            loaded_config.server.large_body_budget_bytes,
            64 * 1024 * 1024
        );
    }

    #[tokio::test]
    async fn test_load_nonexistent_creates_default() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("settings.yaml");

        // Load config (should create default)
        let config = load_config(&config_path).await.unwrap();

        // Verify it's the default
        assert_eq!(config.server.host, "127.0.0.1");
        #[cfg(debug_assertions)]
        assert_eq!(config.server.port, 33625);
        #[cfg(not(debug_assertions))]
        assert_eq!(config.server.port, 3625);

        // Verify file was created
        assert!(config_path.exists());
    }

    #[tokio::test]
    async fn test_save_creates_timestamped_backup() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("settings.yaml");

        // Save first config
        let config1 = AppConfig::default();
        save_config(&config1, &config_path).await.unwrap();

        // Save second config (should create timestamped backup)
        let mut config2 = AppConfig::default();
        config2.server.port = 9000;
        save_config(&config2, &config_path).await.unwrap();

        // Check that a timestamped backup exists
        let backups = list_backups(temp_dir.path()).await;
        assert!(!backups.is_empty(), "Should have at least one backup");

        // Verify backup contains original config
        let backup_contents = fs::read_to_string(&backups[0]).await.unwrap();
        let backup_config: AppConfig = serde_yaml::from_str(&backup_contents).unwrap();
        #[cfg(debug_assertions)]
        assert_eq!(backup_config.server.port, 33625);
        #[cfg(not(debug_assertions))]
        assert_eq!(backup_config.server.port, 3625);
    }

    #[tokio::test]
    async fn test_backup_cleanup() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("settings.yaml");

        // Create more backups than MAX_BACKUPS
        for i in 0..(MAX_BACKUPS + 5) {
            let mut config = AppConfig::default();
            config.server.port = 3000 + i as u16;
            save_config(&config, &config_path).await.unwrap();
            // Small delay to ensure different timestamps
            tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        }

        // Check that only MAX_BACKUPS remain
        let backups = list_backups(temp_dir.path()).await;
        assert!(
            backups.len() <= MAX_BACKUPS,
            "Should have at most {} backups, found {}",
            MAX_BACKUPS,
            backups.len()
        );
    }

    #[tokio::test]
    async fn test_recovery_from_backup() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("settings.yaml");

        // Save a valid config (port 7777)
        let mut config = AppConfig::default();
        config.server.port = 7777;
        save_config(&config, &config_path).await.unwrap();

        // Save again to create a backup of the 7777 config
        config.server.port = 8888;
        save_config(&config, &config_path).await.unwrap();

        // Corrupt the main config file (which had port 8888)
        fs::write(&config_path, "invalid: yaml: content: [")
            .await
            .unwrap();

        // Load should recover from backup (which has port 7777)
        let loaded = load_config(&config_path).await.unwrap();
        // Backup contains the previous version before the 8888 save
        assert_eq!(loaded.server.port, 7777);
    }

    #[tokio::test]
    async fn test_invalid_yaml_returns_error() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("settings.yaml");

        // Write invalid YAML
        fs::write(&config_path, "invalid: yaml: content: [")
            .await
            .unwrap();

        // Try to load (should fail)
        let result = load_config(&config_path).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Failed to parse"));
    }

    #[tokio::test]
    async fn test_config_roundtrip() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("settings.yaml");

        // Create config with various settings
        let config = AppConfig {
            logging: LoggingConfig {
                level: LogLevel::Debug,
                enable_access_log: false,
                log_dir: Some(temp_dir.path().to_path_buf()),
                retention_days: 7,
            },
            ..Default::default()
        };

        // Save and load
        save_config(&config, &config_path).await.unwrap();
        let loaded = load_config(&config_path).await.unwrap();

        // Verify all fields
        assert_eq!(loaded.logging.level, LogLevel::Debug);
        assert!(!loaded.logging.enable_access_log);
        assert_eq!(loaded.logging.retention_days, 7);
    }
}
