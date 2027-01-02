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

/// Start of the names under which files that could not be used are kept. Unlike
/// backups these are never removed.
const UNREADABLE_PREFIX: &str = "settings.yaml.unreadable-";

/// A configuration that was read from disk.
pub(crate) struct Loaded {
    pub config: AppConfig,
    /// Hash of the file's content that corresponds to `config`, if any does.
    pub synced: Option<ContentHash>,
    pub recovery: Option<ConfigRecovery>,
}

/// What happened when the settings file could not be used at startup and a
/// backup took its place.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ConfigRecovery {
    /// When the server started with the backup.
    pub at: chrono::DateTime<Utc>,
    /// Why the file could not be used.
    pub error: String,
    /// Where the unusable file is now. `None` if it was empty or could not be
    /// copied.
    pub kept_as: Option<String>,
    /// The backup whose settings are used.
    pub restored_from: String,
}

/// Load the configuration for the process that runs the server.
///
/// - A missing file is created with the default configuration.
/// - A file that is not valid is kept under another name and replaced with the
///   newest usable backup.
/// - Without a usable backup, or when the file cannot be read, nothing is
///   changed and the error is returned. Only an empty file that has no backup
///   with content is then replaced with the default configuration.
///
/// Every other process uses [`read_config`] or [`read_usable_config`].
pub async fn load_config(path: &Path) -> AppResult<AppConfig> {
    load(path).await.map(|loaded| loaded.config)
}

/// [`load_config`] with everything that is known about it.
pub(crate) async fn load(path: &Path) -> AppResult<Loaded> {
    let save = |config: AppConfig, recovery| async move {
        let synced = match save_config_hashed(&config, path).await {
            Ok(written) => Some(written),
            // The server can run with it all the same.
            Err(e) => {
                warn!("Failed to save the loaded configuration: {}", e);
                None
            }
        };
        Loaded {
            config,
            synced,
            recovery,
        }
    };
    let Some(contents) = read_file(path).await? else {
        info!(
            "Configuration file not found at {:?}, creating default configuration",
            path
        );
        return Ok(save(AppConfig::default(), None).await);
    };
    let main_error = match parse_config_bytes(&contents) {
        Ok(config) => {
            info!("Configuration loaded successfully from {:?}", path);
            return Ok(Loaded {
                config,
                synced: Some(content_hash(&contents)),
                recovery: None,
            });
        }
        Err(e) => e,
    };
    error!(
        "Failed to load configuration from {:?}: {}",
        path, main_error
    );

    if let Some((config, backup)) = newest_usable_backup(path).await {
        warn!("Recovered configuration from backup: {:?}", backup);
        let kept = keep_unreadable(path, &contents).await;
        let recovery = ConfigRecovery {
            at: Utc::now(),
            error: main_error.to_string(),
            kept_as: kept.map(|path| path.display().to_string()),
            restored_from: backup.display().to_string(),
        };
        return Ok(save(config, Some(recovery)).await);
    }
    if never_configured(path, &contents).await {
        warn!("Configuration file {path:?} is empty, using the default configuration");
        return Ok(save(AppConfig::default(), None).await);
    }
    Err(main_error)
}

/// Read the configuration without changing anything on disk, for a process
/// that does not run the server but may save settings. A file that is not
/// valid is an error: saving would overwrite it. A missing one stands for the
/// default configuration.
pub async fn read_config(path: &Path) -> AppResult<AppConfig> {
    read(path).await.map(|loaded| loaded.config)
}

/// [`read_config`] with everything that is known about it.
pub(crate) async fn read(path: &Path) -> AppResult<Loaded> {
    let contents = read_file(path).await?;
    let never_configured = match &contents {
        None => true,
        Some(contents) => never_configured(path, contents).await,
    };
    Ok(Loaded {
        config: match &contents {
            Some(contents) if !never_configured => parse_config_bytes(contents)?,
            _ => AppConfig::default(),
        },
        synced: contents.as_deref().map(content_hash),
        recovery: None,
    })
}

/// Like [`read_config`], for a process that never saves: the newest usable
/// backup stands in for a file that is not valid.
pub async fn read_usable_config(path: &Path) -> AppResult<AppConfig> {
    match read_config(path).await {
        Ok(config) => Ok(config),
        Err(e) => match newest_usable_backup(path).await {
            Some((config, backup)) => {
                warn!("Using the backup {backup:?}: {e}");
                Ok(config)
            }
            None => Err(e),
        },
    }
}

fn directory(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("."))
}

fn is_blank(contents: &[u8]) -> bool {
    contents.iter().all(u8::is_ascii_whitespace)
}

/// Whether an empty file stands for the default configuration: nothing next
/// to it says that there were settings.
async fn never_configured(path: &Path, contents: &[u8]) -> bool {
    if !is_blank(contents) {
        return false;
    }
    for backup in list_backups(directory(path)).await {
        if !matches!(read_file(&backup).await, Ok(Some(earlier)) if is_blank(&earlier)) {
            return false;
        }
    }
    true
}

/// The content of a configuration file, `None` if there is none.
async fn read_file(path: &Path) -> AppResult<Option<Vec<u8>>> {
    debug!("Loading configuration from {:?}", path);
    let failed =
        |e: std::io::Error| AppError::Config(format!("Failed to read configuration file: {}", e));

    // Check file size before reading to prevent excessive memory usage
    let metadata = match fs::metadata(path).await {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    if metadata.len() > MAX_CONFIG_FILE_SIZE {
        return Err(AppError::Config(format!(
            "Config file too large: {} bytes (max {} bytes)",
            metadata.len(),
            MAX_CONFIG_FILE_SIZE
        )));
    }
    fs::read(path).await.map(Some).map_err(failed)
}

async fn newest_usable_backup(path: &Path) -> Option<(AppConfig, PathBuf)> {
    for backup in list_backups(directory(path)).await {
        let parsed = match read_file(&backup).await {
            Ok(Some(contents)) => parse_config_bytes(&contents),
            Ok(None) => continue,
            Err(e) => Err(e),
        };
        match parsed {
            Ok(config) => return Some((config, backup)),
            Err(e) => debug!("Backup {:?} also failed: {}", backup, e),
        }
    }
    None
}

/// Copy a settings file that is not valid and about to be replaced to a name
/// of its own, unless an identical copy exists. Returns where it is.
pub(crate) async fn keep_unreadable(path: &Path, contents: &[u8]) -> Option<PathBuf> {
    if is_blank(contents) {
        return None;
    }
    let dir = directory(path);
    for known in files_named(dir, UNREADABLE_PREFIX).await {
        if fs::read(&known).await.is_ok_and(|known| known == contents) {
            return Some(known);
        }
    }
    let kept = unused_path(dir, UNREADABLE_PREFIX);
    match write_new(&kept, contents).await {
        Ok(()) => {
            error!("The settings file that could not be used is kept as {kept:?}");
            Some(kept)
        }
        Err(e) => {
            error!("Failed to keep the unusable settings file as {kept:?}: {e}");
            None
        }
    }
}

/// Before the file of an older version is replaced: keep it as
/// `settings.yaml.v<version>`, so the older version can be used again. When it
/// was, and changed something, its file is kept under a name with the time too.
async fn keep_older_version(path: &Path, contents: &[u8]) {
    let Some(version) = written_version(contents).filter(|v| *v < super::CONFIG_VERSION) else {
        return;
    };
    let dir = directory(path);
    let mut kept = dir.join(format!("settings.yaml.v{version}"));
    match fs::read(&kept).await {
        Ok(earlier) if earlier == contents => return,
        Ok(_) => kept = unused_path(dir, &format!("settings.yaml.v{version}-")),
        Err(_) => {}
    }
    match write_new(&kept, contents).await {
        Ok(()) => info!("The settings from before the update are kept as {kept:?}"),
        Err(e) => warn!("Failed to keep the settings from before the update: {e}"),
    }
}

/// The format version a settings file names, also if it does not parse.
fn written_version(contents: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(contents).ok()?;
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("version:"))?;
    value.split('#').next()?.trim().parse().ok()
}

/// Write a file that must not exist yet and only this user can read. A failed
/// write leaves nothing behind.
async fn write_new(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await?;
    let written = match file.write_all(contents).await {
        Ok(()) => file.sync_all().await,
        Err(e) => Err(e),
    };
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(path).await;
    }
    written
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
    // It would parse as every setting at its default.
    if is_blank(bytes) {
        return Err(AppError::Config("Configuration file is empty".into()));
    }
    let contents = std::str::from_utf8(bytes)
        .map_err(|e| AppError::Config(format!("Failed to read configuration file: {}", e)))?;

    // Parse YAML
    let mut config: AppConfig =
        serde_yaml::from_str(contents).map_err(|e| match written_version(bytes) {
            Some(version) if version > super::CONFIG_VERSION => AppError::Config(format!(
                "The settings were written by a newer version of LocalRouter \
                 (format {version}, this version reads up to {}): {e}",
                super::CONFIG_VERSION
            )),
            _ => AppError::Config(format!("Failed to parse configuration YAML: {}", e)),
        })?;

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
        paths::ensure_dir_exists(parent)?;
    }

    // Validate before saving
    validation::validate_config(config)?;

    // Serialize to YAML
    let yaml = serde_yaml::to_string(config).map_err(|e| {
        AppError::Config(format!("Failed to serialize configuration to YAML: {}", e))
    })?;

    // Create timestamped backup of existing file
    let dir = directory(path);
    let backup = match fs::read(path).await {
        Ok(replaced) => {
            keep_older_version(path, &replaced).await;
            let backup = unused_path(dir, "settings.yaml.backup.");
            match write_new(&backup, &replaced).await {
                Ok(()) => {
                    debug!("Created timestamped backup at {:?}", backup);
                    Some(backup)
                }
                Err(e) => {
                    warn!("Failed to create backup: {}", e);
                    None
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            warn!("Failed to create backup: {}", e);
            None
        }
    };

    // Write to temporary file first (use unique name to avoid races between concurrent saves)
    let unique_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = path.with_extension(format!("yaml.tmp.{}", unique_id));

    if let Err(e) = replace_with(path, &temp_path, yaml.as_bytes()).await {
        // The file is as it was, so its backup would only push out another.
        if let Some(backup) = backup {
            let _ = fs::remove_file(&backup).await;
        }
        return Err(e);
    }
    cleanup_old_backups(dir).await;

    info!("Configuration saved successfully to {:?}", path);
    Ok(content_hash(yaml.as_bytes()))
}

/// Put `contents` at `path` through a temporary file, so that `path` never
/// holds a part of it. A failure leaves no temporary file behind.
async fn replace_with(path: &Path, temp_path: &Path, contents: &[u8]) -> AppResult<()> {
    write_new(temp_path, contents).await.map_err(|e| {
        AppError::Config(format!(
            "Failed to write temp file '{}': {}",
            temp_path.display(),
            e
        ))
    })?;
    if let Err(e) = fs::rename(temp_path, path).await {
        let _ = fs::remove_file(temp_path).await;
        return Err(AppError::Config(format!(
            "Failed to rename '{}' to '{}': {}",
            temp_path.display(),
            path.display(),
            e
        )));
    }
    Ok(())
}

/// `<prefix><UTC timestamp>`, with `.001`, `.002`, … appended when that name
/// is taken: a second save within the same second must not overwrite the first
/// one's backup, which may be the only copy of an outside edit the save
/// replaced.
fn unused_path(dir: &Path, prefix: &str) -> PathBuf {
    let base = format!("{prefix}{}", Utc::now().format("%Y%m%d-%H%M%S"));
    let mut candidate = dir.join(&base);
    let mut n = 1;
    while candidate.exists() && n < 1000 {
        candidate = dir.join(format!("{base}.{n:03}"));
        n += 1;
    }
    candidate
}

/// The files in `dir` whose names start with `prefix`.
async fn files_named(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut entries = match fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) => {
            debug!("Failed to read {:?}: {}", dir, e);
            return files;
        }
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if entry.file_name().to_string_lossy().starts_with(prefix) {
            files.push(entry.path());
        }
    }
    files
}

/// List available backup files, sorted by most recent first
async fn list_backups(dir: &Path) -> Vec<PathBuf> {
    // Match both old-style .yaml.backup and new timestamped .yaml.backup.YYYYMMDD-HHMMSS
    let mut backups = files_named(dir, "settings.yaml.backup").await;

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

    // Providers: "LocalRouter-Providers:{provider_name}", their custom headers
    // and a key they refer to by another name
    for provider in &config.providers {
        let own = [
            provider.name.clone(),
            crate::provider_headers_account(&provider.name),
        ];
        for account in own.into_iter().chain(provider.api_key_ref.clone()) {
            referenced_keys.insert(format!("{}:{}", PROVIDER_KEYRING_SERVICE, account));
        }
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

/// Whether an entry of the secrets file is still of use. The entries of
/// providers, MCP servers and clients are not once these are gone from the
/// config. All others, such as sign-in tokens, are not named in the config.
#[cfg(any(not(debug_assertions), test))]
fn is_in_use(service: &str, key: &str, referenced: &std::collections::HashSet<String>) -> bool {
    use super::{
        CLIENT_KEYRING_SERVICE, MCP_KEYRING_SERVICE, OAUTH_CLIENT_KEYRING_SERVICE,
        PROVIDER_KEYRING_SERVICE,
    };
    let named_in_config = [
        PROVIDER_KEYRING_SERVICE,
        MCP_KEYRING_SERVICE,
        CLIENT_KEYRING_SERVICE,
        OAUTH_CLIENT_KEYRING_SERVICE,
    ];
    !named_in_config.contains(&service) || referenced.contains(key)
}

/// Move the secrets in a plaintext secrets.json file to the system keychain.
///
/// When the user copies their dev config directory to production, the file-based
/// keychain (`secrets.json`) comes along. This stores what is in use in the OS
/// keychain and deletes the file (and any backup copies). It follows every load
/// in the server's process, so the user can copy again at any time.
///
/// Only the process that runs the server may call this: another one's server
/// may be using the file.
///
/// No-op if:
/// - This is a development build
/// - `LOCALROUTER_KEYCHAIN` is set to `"file"`
/// - The file is where credentials belong, as on Linux with a background service
/// - The secrets file does not exist
#[cfg_attr(debug_assertions, allow(unused_variables))]
pub fn migrate_secrets_file_to_keychain(config: &AppConfig) {
    #[cfg(not(debug_assertions))]
    {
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
        if let Err(e) = move_secrets(
            &secrets_path,
            config,
            &lr_api_keys::keychain_trait::SystemKeychain,
        ) {
            warn!("Failed to move the secrets to the system keychain: {}", e);
        }
    }
}

/// Move the entries of `secrets_path` to `keychain`. The file keeps those that
/// could not be moved, for the next attempt.
#[cfg(any(not(debug_assertions), test))]
fn move_secrets(
    secrets_path: &Path,
    config: &AppConfig,
    keychain: &dyn lr_api_keys::KeychainStorage,
) -> AppResult<()> {
    let file = lr_api_keys::keychain_trait::FileKeychain::new(secrets_path.to_path_buf())?;
    let referenced = referenced_secret_keys(config);
    let (mut migrated, mut skipped, mut failed) = (0u32, 0u32, 0u32);
    file.retain(|key, secret| {
        let Some((service, account)) = key.split_once(':') else {
            warn!("Secret with an invalid key format");
            failed += 1;
            return true;
        };
        if !is_in_use(service, key, &referenced) {
            skipped += 1;
            return false;
        }
        match keychain.store(service, account, secret) {
            Ok(()) => {
                info!("Migrated secret {}:{} to system keychain", service, account);
                migrated += 1;
                false
            }
            Err(e) => {
                warn!(
                    "Failed to migrate secret {}:{} to system keychain: {}",
                    service, account, e
                );
                failed += 1;
                true
            }
        }
    })?;
    info!(
        "Secrets migration: {} migrated, {} dropped (not in config), {} failed",
        migrated, skipped, failed
    );
    if failed > 0 {
        warn!("Keeping the secrets that failed to migrate in the file for the next launch.");
        return Ok(());
    }
    cleanup_secrets_files(secrets_path);
    info!(
        "Deleted secrets file and backups: {}",
        secrets_path.display()
    );
    Ok(())
}

/// Delete the secrets file and any backup/leftover copies in the same directory.
#[cfg(any(not(debug_assertions), test))]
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
            share_connection: false,
            sleep_after_minutes: None,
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

    const BROKEN: &[u8] = b"providers:\n- name: Later\n  provider_type: not_known_yet\n";

    fn names(dir: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Two saves: the file has port 8888, its backup 7777.
    async fn saved_twice(dir: &Path) -> PathBuf {
        let path = dir.join("settings.yaml");
        let mut config = AppConfig::default();
        for port in [7777, 8888] {
            config.server.port = port;
            save_config(&config, &path).await.unwrap();
        }
        path
    }

    #[tokio::test]
    async fn a_file_replaced_by_a_backup_is_kept_for_good() {
        let dir = TempDir::new().unwrap();
        let path = saved_twice(dir.path()).await;
        std::fs::write(&path, BROKEN).unwrap();

        let loaded = load(&path).await.unwrap();
        assert_eq!(loaded.config.server.port, 7777);
        let recovery = loaded.recovery.unwrap();
        assert!(recovery.error.contains("not_known_yet"), "{recovery:?}");
        let kept = PathBuf::from(recovery.kept_as.unwrap());

        // More saves than there are backups.
        for port in 0..6 {
            let mut config = AppConfig::default();
            config.server.port = 5000 + port;
            save_config(&config, &path).await.unwrap();
        }
        assert_eq!(std::fs::read(&kept).unwrap(), BROKEN);
        assert!(load(&path).await.unwrap().recovery.is_none());

        // The same mistake again does not add a copy.
        std::fs::write(&path, BROKEN).unwrap();
        let again = load(&path).await.unwrap().recovery.unwrap();
        assert_eq!(again.kept_as.as_deref(), kept.to_str());
        let copies = names(dir.path());
        let copies = copies.iter().filter(|n| n.starts_with(UNREADABLE_PREFIX));
        assert_eq!(copies.count(), 1);
    }

    #[tokio::test]
    async fn without_a_usable_backup_a_damaged_file_is_left_alone() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.yaml");
        std::fs::write(&path, BROKEN).unwrap();
        let backup = dir.path().join("settings.yaml.backup.20260101-000000");
        std::fs::write(&backup, BROKEN).unwrap();
        let before = names(dir.path());

        assert!(load_config(&path).await.is_err());
        assert!(read_config(&path).await.is_err());
        assert!(read_usable_config(&path).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), BROKEN);
        assert_eq!(names(dir.path()), before);
    }

    #[tokio::test]
    async fn settings_of_a_newer_version_are_called_that() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.yaml");
        let newer = format!("version: {} # later\n", crate::CONFIG_VERSION + 1);
        std::fs::write(&path, [newer.as_bytes(), BROKEN].concat()).unwrap();
        let error = load_config(&path).await.unwrap_err().to_string();
        assert!(error.contains("newer version of LocalRouter"), "{error}");
        // It is fine if it can be read.
        std::fs::write(&path, newer).unwrap();
        load_config(&path).await.unwrap();
    }

    #[tokio::test]
    async fn reading_the_configuration_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let path = saved_twice(dir.path()).await;
        assert_eq!(read_config(&path).await.unwrap().server.port, 8888);

        std::fs::write(&path, BROKEN).unwrap();
        let before = names(dir.path());
        assert!(read_config(&path).await.is_err());
        assert_eq!(read_usable_config(&path).await.unwrap().server.port, 7777);
        assert_eq!(std::fs::read(&path).unwrap(), BROKEN);
        assert_eq!(names(dir.path()), before);

        // An editor may be about to write it.
        std::fs::write(&path, "\n").unwrap();
        assert!(read_config(&path).await.is_err());
        assert_eq!(read_usable_config(&path).await.unwrap().server.port, 7777);

        let empty = TempDir::new().unwrap();
        let path = empty.path().join("settings.yaml");
        assert_eq!(read_config(&path).await.unwrap(), AppConfig::default());
        assert_eq!(
            read_usable_config(&path).await.unwrap(),
            AppConfig::default()
        );
        assert!(names(empty.path()).is_empty());
    }

    #[tokio::test]
    async fn an_empty_file_is_recovered_like_a_damaged_one() {
        for contents in ["", "\n \n"] {
            let dir = TempDir::new().unwrap();
            let path = saved_twice(dir.path()).await;
            std::fs::write(&path, contents).unwrap();
            let loaded = load(&path).await.unwrap();
            assert_eq!(loaded.config.server.port, 7777);
            assert_eq!(loaded.recovery.unwrap().kept_as, None);

            // Nothing was configured yet, as in a container that mounts it.
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("settings.yaml");
            std::fs::write(&path, contents).unwrap();
            assert_eq!(read_config(&path).await.unwrap(), AppConfig::default());
            assert_eq!(load_config(&path).await.unwrap(), AppConfig::default());
            assert!(!std::fs::read(&path).unwrap().is_empty());

            // The backup of an empty file does not say otherwise, one that is
            // of a newer version does.
            let backup = dir.path().join("settings.yaml.backup.20260101-000000");
            for (earlier, is_configured) in [(&b"\n"[..], false), (BROKEN, true)] {
                for name in names(dir.path()) {
                    std::fs::remove_file(dir.path().join(name)).unwrap();
                }
                std::fs::write(&path, contents).unwrap();
                std::fs::write(&backup, earlier).unwrap();
                assert_eq!(read_config(&path).await.is_err(), is_configured);
                assert_eq!(load_config(&path).await.is_err(), is_configured);
                assert_eq!(std::fs::read(&backup).unwrap(), earlier);
            }
        }
    }

    #[tokio::test]
    async fn the_settings_of_an_older_version_are_kept_when_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.yaml");
        std::fs::write(&path, ROUTELLM_0_0_153_YAML).unwrap();
        let config = load_config(&path).await.unwrap();
        for _ in 0..MAX_BACKUPS + 2 {
            save_config(&config, &path).await.unwrap();
        }
        let kept = std::fs::read_to_string(dir.path().join("settings.yaml.v28")).unwrap();
        assert_eq!(kept, ROUTELLM_0_0_153_YAML);
        let versions = || {
            let names = names(dir.path()).into_iter();
            names.filter(|n| n.starts_with("settings.yaml.v")).count()
        };
        assert_eq!(versions(), 1);

        // Back to the older version and here again: once without a change in
        // between, once with one.
        for (contents, expected) in [
            (ROUTELLM_0_0_153_YAML.to_string(), 1),
            (format!("{ROUTELLM_0_0_153_YAML}# changed\n"), 2),
        ] {
            std::fs::write(&path, contents).unwrap();
            let config = load_config(&path).await.unwrap();
            save_config(&config, &path).await.unwrap();
            assert_eq!(versions(), expected);
        }
    }

    #[tokio::test]
    async fn a_failed_save_leaves_nothing_behind() {
        let dir = TempDir::new().unwrap();
        let path = saved_twice(dir.path()).await;
        let contents = std::fs::read(&path).unwrap();
        let before = names(dir.path());

        // Something else has the name of the temporary file.
        let taken = dir.path().join("settings.yaml.tmp.1");
        std::fs::write(&taken, "other").unwrap();
        assert!(replace_with(&path, &taken, b"new").await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), contents);
        assert_eq!(std::fs::read(&taken).unwrap(), b"other");
        std::fs::remove_file(&taken).unwrap();

        // The new file cannot take its place.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("in the way"), "").unwrap();
        for _ in 0..2 {
            assert!(save_config(&AppConfig::default(), &path).await.is_err());
        }
        assert_eq!(names(dir.path()), before);
    }

    #[test]
    fn a_secrets_file_is_moved_completely_or_kept() {
        use lr_api_keys::{KeychainStorage, MockKeychain};

        /// Has no room for one account.
        struct Full(MockKeychain, &'static str);
        impl KeychainStorage for Full {
            fn store(&self, service: &str, account: &str, secret: &str) -> AppResult<()> {
                if account == self.1 {
                    return Err(AppError::Internal("full".into()));
                }
                self.0.store(service, account, secret)
            }
            fn get(&self, service: &str, account: &str) -> AppResult<Option<String>> {
                self.0.get(service, account)
            }
            fn delete(&self, service: &str, account: &str) -> AppResult<()> {
                self.0.delete(service, account)
            }
        }

        let mut config: AppConfig = serde_yaml::from_str(ROUTELLM_0_0_153_YAML).unwrap();
        config.providers[1].api_key_ref = Some("shared-key".into());
        let in_use = [
            ("LocalRouter-Providers", "OpenAI"),
            ("LocalRouter-Providers", "shared-key"),
            ("LocalRouter-Providers", "OpenAI:custom_headers"),
            ("LocalRouter-Clients", "client-1"),
            ("LocalRouter-ProviderTokens", "anthropic-claude"),
            ("LocalRouter-McpServerTokens", "server_access_token"),
            ("LocalRouter-HuggingFace", "token"),
            ("LocalRouter-TraceSigning", "key"),
        ];
        let stale = ("LocalRouter-Providers", "Removed");
        let secrets: std::collections::BTreeMap<String, String> = in_use
            .iter()
            .chain([&stale])
            .map(|(service, account)| (format!("{service}:{account}"), format!("s-{account}")))
            .collect();
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("secrets.json");
        let copy = dir.path().join("secrets.json.bak");
        let secrets = serde_json::to_string(&secrets).unwrap();
        std::fs::write(&path, &secrets).unwrap();
        std::fs::write(&copy, &secrets).unwrap();

        // What cannot be moved stays, and only that.
        let mut keychain = Full(MockKeychain::new(), "token");
        move_secrets(&path, &config, &keychain).unwrap();
        let left = std::fs::read_to_string(&path).unwrap();
        let left: std::collections::BTreeMap<String, String> = serde_json::from_str(&left).unwrap();
        assert_eq!(
            left.into_iter().collect::<Vec<_>>(),
            [(
                "LocalRouter-HuggingFace:token".to_string(),
                "s-token".to_string()
            )]
        );
        assert!(copy.exists());

        keychain.1 = "";
        move_secrets(&path, &config, &keychain).unwrap();
        for (service, account) in in_use {
            let moved = keychain.get(service, account).unwrap();
            assert_eq!(moved, Some(format!("s-{account}")), "{service}");
        }
        assert_eq!(keychain.get(stale.0, stale.1).unwrap(), None);
        assert!(names(dir.path()).is_empty());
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
