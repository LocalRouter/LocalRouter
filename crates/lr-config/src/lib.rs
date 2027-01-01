//! Configuration management module
//!
//! Handles loading, saving, and managing application configuration.
//! Supports file watching and event emission for real-time config updates.

use chrono::Utc;
use lr_events::{EventSinkExt, SharedEventSink};
use lr_types::{AppError, AppResult};
use parking_lot::RwLock;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, info, warn};
use uuid::Uuid;

mod control;
pub use control::*;
mod upstream_tools;
pub use upstream_tools::*;
mod routing_profiles;
pub use routing_profiles::*;
mod named_routes;
pub use named_routes::*;
mod password_managers;
mod provider_rename;
pub use password_managers::*;
mod push_relay;
pub use push_relay::*;
mod client_security;
pub use client_security::*;
mod response_cache;
pub use response_cache::*;
mod adaptive_routing;
pub mod known_client_tools;
mod merge;
mod migration;
mod routing_policy;
pub use adaptive_routing::*;
mod storage;
pub mod types;
pub use routing_policy::*;
mod validation;
pub use validation::validate_config;
mod watcher;

pub use storage::{
    content_hash, load_config, migrate_secrets_file_to_keychain, read_config, read_usable_config,
    save_config, ConfigRecovery, ContentHash,
};
pub use types::*;
pub use watcher::{ConfigWatcher, Debounce, ReloadGate, Seen};

/// Callback type for syncing clients to external managers
pub type ClientSyncCallback = Arc<dyn Fn(Vec<Client>) + Send + Sync>;

/// Emitted (payload: [`ConfigReloaded`]) after the config file was re-read
/// from disk — by the file watcher or a manual reload — and either replaced
/// the running configuration or cleared an earlier rejected edit.
pub const EVENT_CONFIG_RELOADED: &str = "config-reloaded";

/// Emitted (payload: the error message) when the config file on disk could
/// not be applied. The running configuration is unchanged.
pub const EVENT_CONFIG_RELOAD_FAILED: &str = "config-reload-failed";

/// Emitted (payload: a message naming the settings) when settings.yaml was
/// edited outside the app while the app held unsaved changes to the same
/// settings. A refused save, or a reload that kept the file's values for
/// those settings; every other change of both sides is kept.
pub const EVENT_CONFIG_MERGE_CONFLICT: &str = "config-merge-conflict";

/// Payload of [`EVENT_CONFIG_RELOADED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConfigReloaded {
    /// Whether the running configuration changed. `false` means the file is
    /// simply valid again (an earlier rejected edit was reverted or fixed
    /// without changing any setting).
    pub applied: bool,
}

/// What looking at the config file on disk led to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// The file holds what the app last wrote or loaded.
    Unchanged,
    /// New content that parses to the configuration already running
    /// (a comment or formatting edit).
    Equivalent,
    /// New content, validated and now the running configuration.
    Applied,
    /// New content, combined with in-app changes that were not saved yet
    /// (and written back). `conflicts` lists settings changed on both sides,
    /// where the file's value was kept.
    Merged { conflicts: Vec<String> },
    /// The file is not there or is empty (mid-save, or deleted). Nothing
    /// changed.
    Missing,
    /// This broken content was already reported. Nothing changed.
    StillRejected,
}

/// Thread-safe configuration manager with file watching and event emission
pub struct ConfigManager {
    config: Arc<RwLock<AppConfig>>,
    config_path: PathBuf,
    /// Receives config events. Copied by `clone`, so clones made before
    /// [`ConfigManager::set_event_sink`] do not emit.
    event_sink: Option<SharedEventSink>,
    /// Optional callback to sync clients to ClientManager when config changes
    client_sync_callback: Option<ClientSyncCallback>,
    /// Held while the callback takes a client list, so that the newest list
    /// is the last one it gets.
    client_sync: Arc<parking_lot::Mutex<()>>,
    /// Mutex to serialize disk writes, preventing concurrent save races.
    /// Reloads from disk hold it too, so a reload never sees the file from
    /// one side of a save and `reload_gate` from the other.
    save_mutex: Arc<AsyncMutex<()>>,
    /// What the app knows about the file's content; tells its own writes
    /// from outside edits. Read and written only under `save_mutex`.
    reload_gate: Arc<parking_lot::Mutex<ReloadGate>>,
    /// The configuration the file held when the app last read or wrote it:
    /// the common base when an outside edit meets unsaved in-app changes.
    /// Written only under `save_mutex`.
    synced: Arc<parking_lot::Mutex<AppConfig>>,
    /// Set when a backup replaced the file on load.
    recovery: Option<ConfigRecovery>,
}

// Manual Debug implementation since the event sink doesn't implement Debug
impl std::fmt::Debug for ConfigManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigManager")
            .field("config", &self.config)
            .field("config_path", &self.config_path)
            .field("event_sink", &self.event_sink.is_some())
            .field("client_sync_callback", &self.client_sync_callback.is_some())
            .field("save_mutex", &"AsyncMutex<()>")
            .finish()
    }
}

// Manual Clone implementation - callback is cloned by Arc
impl Clone for ConfigManager {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            config_path: self.config_path.clone(),
            event_sink: self.event_sink.clone(),
            client_sync_callback: self.client_sync_callback.clone(),
            client_sync: self.client_sync.clone(),
            save_mutex: self.save_mutex.clone(),
            reload_gate: self.reload_gate.clone(),
            synced: self.synced.clone(),
            recovery: self.recovery.clone(),
        }
    }
}

impl ConfigManager {
    /// Create a new configuration manager
    pub fn new(config: AppConfig, config_path: PathBuf) -> Self {
        Self {
            synced: Arc::new(parking_lot::Mutex::new(config.clone())),
            config: Arc::new(RwLock::new(config)),
            config_path,
            event_sink: None,
            client_sync_callback: None,
            client_sync: Arc::default(),
            save_mutex: Arc::new(AsyncMutex::new(())),
            reload_gate: Arc::new(parking_lot::Mutex::new(ReloadGate::default())),
            recovery: None,
        }
    }

    /// Load configuration from default location, for the process that runs the
    /// server. See [`load_config`] for what it does to a missing or damaged
    /// file.
    pub async fn load() -> AppResult<Self> {
        Self::load_from_path(lr_utils::paths::config_file()?).await
    }

    /// [`Self::load`] with custom path
    pub async fn load_from_path(path: PathBuf) -> AppResult<Self> {
        let loaded = storage::load(&path).await?;
        Ok(Self::from_loaded(loaded, path))
    }

    /// Open the configuration in a process that does not run the server.
    /// Nothing on disk changes before [`Self::save`]; see [`read_config`].
    pub async fn open() -> AppResult<Self> {
        Self::open_path(lr_utils::paths::config_file()?).await
    }

    /// [`Self::open`] with custom path
    pub async fn open_path(path: PathBuf) -> AppResult<Self> {
        let loaded = storage::read(&path).await?;
        Ok(Self::from_loaded(loaded, path))
    }

    fn from_loaded(loaded: storage::Loaded, path: PathBuf) -> Self {
        let mut manager = Self::new(loaded.config, path);
        // Otherwise the first file event would look like an outside edit.
        if let Some(hash) = loaded.synced {
            manager.reload_gate.lock().record_synced(hash);
        }
        manager.recovery = loaded.recovery;
        manager
    }

    /// The backup that replaced a damaged settings file when this was loaded.
    pub fn recovery(&self) -> Option<&ConfigRecovery> {
        self.recovery.as_ref()
    }

    /// Attach the sink that receives config events
    ///
    /// This enables the config manager to notify the UI when the config changes.
    /// Call this during app setup, after the ConfigManager is created.
    pub fn set_event_sink(&mut self, sink: SharedEventSink) {
        self.event_sink = Some(sink);
    }

    /// Set a callback to sync clients when config changes
    ///
    /// This callback is invoked whenever clients are modified in the config,
    /// allowing the ClientManager to stay in sync automatically.
    /// It must not change the config.
    pub fn set_client_sync_callback(&mut self, callback: ClientSyncCallback) {
        self.client_sync_callback = Some(callback);
    }

    /// Sync clients to the registered callback (if any)
    fn sync_clients(&self) {
        if let Some(ref callback) = self.client_sync_callback {
            let _in_order = self.client_sync.lock();
            let clients = self.config.read().clients.clone();
            callback(clients);
        }
    }

    /// Start watching the configuration file for outside edits.
    ///
    /// An edit made outside the app (in an editor, by a script, by restoring
    /// a backup) is validated and, if it is good, becomes the running
    /// configuration exactly as a manual [`Self::reload`] would make it. The
    /// app's own saves are recognized by content and do not cause a reload.
    /// See [`Self::reload_from_disk`] for what happens to a bad edit.
    ///
    /// Call after [`Self::set_event_sink`] (the watcher emits through this
    /// instance's sink), inside a Tokio runtime. Watching stops when the
    /// returned handle is dropped.
    pub fn start_watching(&self) -> AppResult<ConfigWatcher> {
        self.start_watching_with(Debounce::default())
    }

    /// [`Self::start_watching`] with explicit debounce timings.
    pub fn start_watching_with(&self, debounce: Debounce) -> AppResult<ConfigWatcher> {
        // A manager that was not loaded from the file has nothing recorded
        // yet. If a save holds the mutex right now, that save records its own
        // hash.
        if let Ok(_guard) = self.save_mutex.try_lock() {
            let mut gate = self.reload_gate.lock();
            if !gate.is_seeded() {
                if let Ok(bytes) = std::fs::read(&self.config_path) {
                    gate.record_synced(content_hash(&bytes));
                }
            }
        }
        ConfigWatcher::start(self.clone(), debounce)
    }

    /// Get a read-only copy of the configuration
    pub fn get(&self) -> AppConfig {
        self.config.read().clone()
    }

    /// The native API request-body limit in bytes, read per request without
    /// cloning the whole configuration.
    pub fn request_body_limit(&self) -> usize {
        self.config.read().server.request_body_limit()
    }

    /// The native API large-body budget settings, read per request without
    /// cloning the whole configuration.
    pub fn large_body_limits(&self) -> LargeBodyLimits {
        self.config.read().server.large_body_limits()
    }

    /// Read only one client's privacy policy without cloning credentials or
    /// unrelated provider/model configuration for each monitor update.
    pub fn client_privacy(&self, client_id: &str) -> ClientPrivacyConfig {
        self.config
            .read()
            .clients
            .iter()
            .find(|client| client.id == client_id)
            .map(|client| client.security.privacy.clone())
            .unwrap_or_default()
    }

    /// Read one client's remembered secret decisions without copying provider credentials.
    pub fn client_secret_scanning(&self, client_id: &str) -> Option<ClientSecretScanningConfig> {
        self.config
            .read()
            .clients
            .iter()
            .find(|client| client.id == client_id)
            .map(|client| client.secret_scanning.clone())
    }

    /// Update configuration with a function
    ///
    /// Updates the in-memory configuration and validates it.
    /// To persist changes, call `save()` afterwards.
    /// Emits "config-changed" event to frontend if app handle is set.
    pub fn update<F>(&self, f: F) -> AppResult<()>
    where
        F: FnOnce(&mut AppConfig),
    {
        self.try_update(|config| {
            f(config);
            Ok(())
        })
    }

    /// Validate a fallible edit against the current configuration under the write lock.
    pub fn try_update<F, T>(&self, edit: F) -> AppResult<T>
    where
        F: FnOnce(&mut AppConfig) -> AppResult<T>,
    {
        let (updated_config, result) = {
            let mut config = self.config.write();
            let mut new_config = config.clone();
            let result = edit(&mut new_config)?;
            validation::validate_config(&new_config)?;
            *config = new_config.clone();
            (new_config, result)
        };

        // Sync clients to ClientManager if callback is registered
        // This ensures in-memory state stays in sync with config
        self.sync_clients();

        // Emit event to frontend
        self.emit_config_changed(&updated_config);

        Ok(result)
    }

    /// Update machine-recorded derived state, such as remembered upstream
    /// capabilities.
    ///
    /// Validated like [`Self::update`], but emits no `config-changed` event
    /// and does not sync clients: nothing the user configured changed, so the
    /// UI must not reload as if it had. To persist, call `save()` afterwards.
    pub fn update_derived<F>(&self, f: F) -> AppResult<()>
    where
        F: FnOnce(&mut AppConfig),
    {
        let mut config = self.config.write();
        let mut new_config = config.clone();
        f(&mut new_config);
        validation::validate_config(&new_config)?;
        *config = new_config;
        Ok(())
    }

    /// Record upstream capability snapshots on their MCP server entries.
    ///
    /// Only entries whose content actually changed are written (the
    /// observation time alone is not a change), and servers that no longer
    /// exist are ignored. Returns whether anything changed, i.e. whether the
    /// caller needs to `save()`.
    pub fn record_capability_snapshots(
        &self,
        snapshots: &std::collections::HashMap<String, UpstreamCapabilitySnapshot>,
    ) -> AppResult<bool> {
        let changed = |server: &McpServerConfig| {
            snapshots.get(&server.id).is_some_and(|snapshot| {
                !server
                    .capability_snapshot
                    .as_ref()
                    .is_some_and(|existing| existing.same_content(snapshot))
            })
        };
        if !self.config.read().mcp_servers.iter().any(changed) {
            return Ok(false);
        }
        self.update_derived(|cfg| {
            for server in &mut cfg.mcp_servers {
                if changed(server) {
                    server.capability_snapshot = snapshots.get(&server.id).cloned();
                }
            }
        })?;
        Ok(true)
    }

    /// Save configuration to disk
    ///
    /// Writes the current in-memory configuration to the config file.
    /// Serialized by a mutex to prevent concurrent disk writes from racing.
    /// Does NOT emit an event: `update()` already did, and the file watcher
    /// recognizes this write as the app's own.
    pub async fn save(&self) -> AppResult<()> {
        // Serialize saves: if another save is in progress, wait for it to finish.
        // After acquiring the lock, we clone the latest in-memory config so that
        // queued saves always write the most up-to-date state.
        let guard = self.save_mutex.lock().await;
        // An outside edit the watcher has not loaded yet is merged in rather
        // than overwritten; a conflicting one refuses the save.
        let adopted = match self.merge_unloaded_edit().await {
            Ok(adopted) => adopted,
            Err(message) => {
                drop(guard);
                warn!("{message}");
                self.emit_merge_conflict(&message);
                return Err(AppError::Config(message));
            }
        };
        let config = self.config.read().clone();
        let written = storage::save_config_hashed(&config, &self.config_path).await?;
        // Recorded while still holding the mutex: the watcher takes it before
        // looking at the file, so it finds either the previous content with
        // the previous hash, or this content with this hash — never a mix.
        self.reload_gate.lock().record_synced(written);
        *self.synced.lock() = config.clone();
        drop(guard);
        if adopted {
            info!("Merged an outside edit of the configuration file into the app's save");
            self.sync_clients();
            self.emit_config_changed(&config);
            self.emit_config_reloaded(true);
        }
        Ok(())
    }

    /// The outside edit on disk that the app has not loaded yet, parsed:
    /// `None` when the file holds content the app knows (its own write, a
    /// loaded edit), is missing or empty, or does not parse (that edit is
    /// replaced by the save, so it is kept under another name). Call with
    /// `save_mutex` held.
    async fn unloaded_edit(&self) -> Option<AppConfig> {
        let bytes = tokio::fs::read(&self.config_path).await.ok()?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        let seen = {
            let gate = self.reload_gate.lock();
            gate.is_seeded().then(|| gate.check(&content_hash(&bytes)))
        };
        match seen {
            Some(Seen::New) => {}
            Some(Seen::Rejected) => {
                storage::keep_unreadable(&self.config_path, &bytes).await;
                return None;
            }
            Some(Seen::Synced) | None => return None,
        }
        match storage::parse_config_bytes(&bytes) {
            Ok(theirs) => Some(theirs),
            Err(e) => {
                warn!(
                    "Configuration file {:?} was edited outside the app but is not valid ({}); \
                     the app's save replaces it",
                    self.config_path, e
                );
                storage::keep_unreadable(&self.config_path, &bytes).await;
                None
            }
        }
    }

    /// Before a save: fold an outside edit not loaded yet into the running
    /// configuration (three-way, against what the file held when the app
    /// last read or wrote it). Returns whether the running configuration
    /// took anything from the file, or, when the two sides changed the same
    /// setting differently, the message refusing the save. Call with
    /// `save_mutex` held.
    async fn merge_unloaded_edit(&self) -> Result<bool, String> {
        let Some(theirs) = self.unloaded_edit().await else {
            return Ok(false);
        };
        let base = self.synced.lock().clone();
        let mut config = self.config.write();
        let ours = config.clone();
        let merged = merge::merge3(&base, &ours, &theirs).map_err(|e| {
            format!(
                "Not saved: settings.yaml was changed outside the app and cannot be combined \
                 with the changes made in the app ({e}). Reload the file or make the change again."
            )
        })?;
        if !merged.conflicts.is_empty() {
            return Err(conflict_message("Not saved", &merged.conflicts));
        }
        let adopted = merged.config != ours;
        *config = merged.config;
        Ok(adopted)
    }

    fn emit_merge_conflict(&self, message: &str) {
        if let Some(ref sink) = self.event_sink {
            sink.emit(EVENT_CONFIG_MERGE_CONFLICT, message);
        }
    }

    /// Manually reload configuration from disk
    ///
    /// Forces a reload even when the file holds what the app last wrote
    /// (discarding in-memory changes that were never saved). The file is
    /// validated first; if it is missing or invalid the running configuration
    /// is kept and the error returned.
    /// Emits "config-changed" event to frontend.
    pub async fn reload(&self) -> AppResult<()> {
        match self.reload_from_disk(true).await? {
            ReloadOutcome::Missing => Err(AppError::Config(format!(
                "Configuration file {:?} is missing or empty",
                self.config_path
            ))),
            _ => Ok(()),
        }
    }

    /// Look at the config file and make it the running configuration if it
    /// holds something new and valid. The one path by which disk content
    /// reaches a running app: the manual reload (`force`) and the file
    /// watcher both come through here.
    ///
    /// - Content the app wrote or already loaded is left alone (unless
    ///   `force`): this is what keeps the app's own saves from reloading it.
    /// - New content is parsed, migrated and validated **before** anything
    ///   changes. If that fails the running configuration stays as it is,
    ///   the file is not touched (no backup is restored over the user's
    ///   edit), [`EVENT_CONFIG_RELOAD_FAILED`] is emitted and the error is
    ///   returned. The same broken content is reported once.
    /// - Valid new content replaces the running configuration, the client
    ///   manager is synced, and "config-changed" plus
    ///   [`EVENT_CONFIG_RELOADED`] are emitted.
    ///
    /// Nothing here writes the config file, so a reload cannot trigger
    /// another reload.
    pub async fn reload_from_disk(&self, force: bool) -> AppResult<ReloadOutcome> {
        // Held across read, validation and swap: a concurrent save either
        // finished before the file is read (and its hash is recorded) or
        // starts after the new configuration is in place.
        let guard = self.save_mutex.lock().await;

        let bytes = match tokio::fs::read(&self.config_path).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                debug!(
                    "Config file {:?} is not there; keeping the running configuration",
                    self.config_path
                );
                return Ok(ReloadOutcome::Missing);
            }
            Err(e) => {
                return Err(AppError::Config(format!(
                    "Failed to read configuration file: {}",
                    e
                )))
            }
        };
        let hash = content_hash(&bytes);

        let seen = self.reload_gate.lock().check(&hash);
        match seen {
            Seen::Synced if !force => {
                let recovered = self.reload_gate.lock().clear_rejected();
                drop(guard);
                if recovered {
                    info!("Configuration file is back to the running configuration");
                    self.emit_config_reloaded(false);
                }
                return Ok(ReloadOutcome::Unchanged);
            }
            Seen::Rejected if !force => return Ok(ReloadOutcome::StillRejected),
            _ => {}
        }

        // An editor that truncates and rewrites in place can be caught with
        // an empty file; that is a save in progress, not a configuration —
        // and must never be read as "every setting at its default".
        if bytes.iter().all(u8::is_ascii_whitespace) {
            debug!("Config file is empty; waiting for the rest of the save");
            return Ok(ReloadOutcome::Missing);
        }

        let new_config = match storage::parse_config_bytes(&bytes) {
            Ok(config) => config,
            Err(e) => {
                self.reload_gate.lock().record_rejected(hash);
                drop(guard);
                warn!(
                    "Configuration file changed on disk but was not applied; \
                     keeping the running configuration: {}",
                    e
                );
                self.emit_config_reload_failed(&e.to_string());
                return Err(e);
            }
        };

        // Unsaved in-app changes are kept where they do not collide with the
        // edit (a forced reload discards them, as documented).
        let base = self.synced.lock().clone();
        let (changed, merged) = {
            let mut config = self.config.write();
            let ours = config.clone();
            let merged = if !force && ours != base {
                match merge::merge3(&base, &ours, &new_config) {
                    Ok(merged) => Some(merged),
                    Err(e) => {
                        warn!("Unsaved in-app changes cannot be combined with the edited file and are replaced by it: {e}");
                        None
                    }
                }
            } else {
                None
            };
            let next = merged
                .as_ref()
                .map_or(&new_config, |merged| &merged.config)
                .clone();
            let changed = *config != next;
            if changed {
                *config = next;
            }
            (changed, merged)
        };
        let recovered = self.reload_gate.lock().record_synced(hash);
        *self.synced.lock() = new_config.clone();
        // The in-app changes that were kept exist only in memory; write them
        // now (their hash is recorded, so this is not reloaded).
        let mut merge_outcome = None;
        if let Some(merged) = merged {
            if merged.config != new_config {
                match storage::save_config_hashed(&merged.config, &self.config_path).await {
                    Ok(written) => {
                        self.reload_gate.lock().record_synced(written);
                        *self.synced.lock() = merged.config.clone();
                    }
                    Err(e) => warn!("Failed to save the merged configuration: {e}"),
                }
            }
            merge_outcome = Some(merged.conflicts);
        }
        drop(guard);
        if let Some(conflicts) = merge_outcome.as_ref().filter(|c| !c.is_empty()) {
            let message = conflict_message("Kept the file's values", conflicts);
            warn!("{message}");
            self.emit_merge_conflict(&message);
        }

        if !changed {
            debug!("Configuration file changed on disk without changing any setting");
            if recovered {
                self.emit_config_reloaded(false);
            }
            return Ok(ReloadOutcome::Equivalent);
        }

        migrate_secrets_file_to_keychain(&new_config);
        info!("Configuration reloaded from disk");

        // Same order as `update()`: the client manager first, so listeners of
        // the events below already see the new clients.
        let running = self.get();
        self.sync_clients();
        self.emit_config_changed(&running);
        self.emit_config_reloaded(true);

        Ok(match merge_outcome {
            Some(conflicts) => ReloadOutcome::Merged { conflicts },
            None => ReloadOutcome::Applied,
        })
    }

    fn emit_config_reloaded(&self, applied: bool) {
        if let Some(ref sink) = self.event_sink {
            sink.emit(EVENT_CONFIG_RELOADED, &ConfigReloaded { applied });
        }
    }

    fn emit_config_reload_failed(&self, message: &str) {
        if let Some(ref sink) = self.event_sink {
            sink.emit(EVENT_CONFIG_RELOAD_FAILED, message);
        }
    }

    /// Emit config-changed event to frontend
    fn emit_config_changed(&self, config: &AppConfig) {
        if let Some(ref sink) = self.event_sink {
            sink.emit("config-changed", config);
            debug!("Emitted config-changed event to frontend");
        }
    }

    /// Get the configuration file path
    pub fn config_path(&self) -> &PathBuf {
        &self.config_path
    }

    /// Get global filesystem roots
    ///
    /// Returns a clone of the configured global roots for MCP servers.
    /// Use with per-client roots to determine final roots for a session.
    pub fn get_roots(&self) -> Vec<RootConfig> {
        let config = self.config.read();
        config.roots.clone()
    }

    /// Create a client with an auto-created strategy
    pub fn create_client_with_strategy(&self, name: String) -> AppResult<(Client, Strategy)> {
        self.create_client_with(name, |_| {})
    }

    /// Create a client with an auto-created strategy, and `configure` it
    /// before it is validated and added.
    pub fn create_client_with(
        &self,
        name: String,
        configure: impl FnOnce(&mut Client),
    ) -> AppResult<(Client, Strategy)> {
        let client_id = Uuid::new_v4().to_string();
        let strategy = Strategy::new_for_client(client_id.clone(), name.clone());

        // Generate unique memory folder slug
        let existing_folders: Vec<String> = self
            .get()
            .clients
            .iter()
            .filter_map(|c| c.memory_folder.clone())
            .collect();
        let memory_folder = unique_memory_folder(&name, &existing_folders);

        let mut client = Client {
            id: client_id,
            name,
            enabled: true,
            strategy_id: strategy.id.clone(),
            security: Default::default(),
            allowed_llm_providers: Vec::new(),
            mcp_server_access: McpServerAccess::None,
            context_management_enabled: None,
            catalog_compression_enabled: None,
            client_tools_indexing: None,
            skills_access: SkillsAccess::None,
            created_at: Utc::now(),
            last_used: None,
            roots: None,
            mcp_sampling_enabled: false,
            mcp_sampling_requires_approval: true,
            mcp_sampling_max_tokens: None,
            mcp_sampling_rate_limit: None,
            firewall: FirewallRules::default(),
            marketplace_enabled: false,
            mcp_permissions: McpPermissions::default(),
            skills_permissions: SkillsPermissions::default(),
            model_permissions: ModelPermissions::default(),
            marketplace_permission: PermissionState::default(),
            client_mode: ClientMode::default(),
            llm_mode: LlmMode::default(),
            mcp_mode: McpMode::default(),
            template_id: None,
            sync_config: false,
            reverse_proxy: None,
            guardrails_enabled: None,
            guardrails: ClientGuardrailsConfig::default(),
            prompt_compression: ClientPromptCompressionConfig::default(),
            json_repair: ClientJsonRepairConfig::default(),
            secret_scanning: ClientSecretScanningConfig::default(),
            coding_agents_permissions: CodingAgentsPermissions::default(),
            coding_agent_permission: PermissionState::default(),
            coding_agent_type: None,
            mcp_sampling_permission: PermissionState::Ask,
            mcp_elicitation_permission: PermissionState::Ask,
            memory_enabled: None,
            memory_folder: Some(memory_folder),
            push_permissions: PushPermissions::default(),
            push_webhook_urls: Vec::new(),
        };
        configure(&mut client);

        self.update(|cfg| {
            cfg.clients.push(client.clone());
            cfg.strategies.push(strategy.clone());
            // New clients show up in the tray stats automatically (and the
            // first one turns labels on). Clone has its own push and calls
            // this too; "Try it out" test clients deliberately don't.
            cfg.ui.tray_stats.on_client_created(&client.id);
        })?;

        Ok((client, strategy))
    }

    /// Delete a client and cascade delete its owned strategies
    pub fn delete_client(&self, client_id: &str) -> AppResult<()> {
        self.update(|cfg| {
            // Collect strategy IDs owned by this client (will be cascade deleted)
            let owned_strategy_ids: Vec<String> = cfg
                .strategies
                .iter()
                .filter(|s| s.parent.as_ref() == Some(&client_id.to_string()))
                .map(|s| s.id.clone())
                .collect();

            // Remove client
            cfg.clients.retain(|c| c.id != client_id);

            // Drop its tray stats row so the icon/menu don't keep a ghost panel
            cfg.ui.tray_stats.remove_source(&TraySource::Client {
                id: client_id.to_string(),
            });

            // Cascade delete owned strategies
            cfg.strategies
                .retain(|s| s.parent.as_ref() != Some(&client_id.to_string()));

            // Clean up any other clients that reference the deleted strategies
            // (e.g., test clients created by "Try It Out")
            cfg.clients
                .retain(|c| !owned_strategy_ids.contains(&c.strategy_id));
        })?;

        Ok(())
    }
}

/// The message for settings changed both in the app and in the file.
fn conflict_message(lead: &str, conflicts: &[String]) -> String {
    format!(
        "{lead}: settings.yaml was changed outside the app while the app had unsaved \
         changes to the same settings ({}). The file's values are used for them; make \
         the change in the app again if it is still wanted.",
        conflicts.join(", ")
    )
}

#[cfg(test)]
mod reload_tests;
mod session_routing;
mod ui_state;
pub use session_routing::SessionRoutingConfig;
pub use ui_state::*;
