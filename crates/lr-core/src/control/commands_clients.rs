//! Client and strategy-related Tauri command handlers
//!
//! Unified client management and routing strategy commands.

use std::sync::Arc;

use crate::host::{AppHandle, State};
use lr_config::{
    client_strategy_name, CodingAgentType, ConfigManager, LlmMode, McpMode, McpPermissions,
    ModelPermissions, PermissionState, SkillsPermissions,
};
use lr_core_macros::command;
use serde::{Deserialize, Serialize};

// ============================================================================
// Unified Client Management Commands
// ============================================================================

/// The client's effective guardrail category actions: the sparse per-client
/// override merged over the global defaults. Uses the same merge the request
/// pipeline uses, so what the UI reports matches what actually runs.
fn effective_guardrail_actions(
    client: &lr_config::Client,
    config: &lr_config::AppConfig,
) -> Vec<lr_config::CategoryActionEntry> {
    lr_server::routes::pipeline::merge_guardrail_category_actions(
        client.guardrails.category_actions.as_deref(),
        &config.guardrails.category_actions,
    )
}

/// Whether guardrails will actually do anything for this client. Mirrors the
/// pipeline's short-circuit: an all-Allow policy never runs a safety model.
fn guardrails_active_for(client: &lr_config::Client, config: &lr_config::AppConfig) -> bool {
    !lr_server::routes::pipeline::guardrails_allow_everything(&effective_guardrail_actions(
        client, config,
    ))
}

/// Let everything pass the client's guardrails. "Allow" is named for every
/// category the global list names, because those would otherwise be inherited.
fn allow_all_guardrails(client: &mut lr_config::Client, global: &[lr_config::CategoryActionEntry]) {
    let mut actions: Vec<lr_config::CategoryActionEntry> = Vec::new();
    let categories = global.iter().map(|entry| entry.category.as_str());
    for category in std::iter::once(lr_guardrails::GLOBAL_DEFAULT_CATEGORY).chain(categories) {
        if !actions.iter().any(|entry| entry.category == category) {
            actions.push(lr_config::CategoryActionEntry {
                category: category.to_string(),
                action: "allow".to_string(),
            });
        }
    }
    client.guardrails.category_actions = Some(actions);
}

/// Set what happens to the categories a guardrail request was held for.
fn set_flagged_categories(
    client: &mut lr_config::Client,
    details: &lr_mcp::gateway::firewall::GuardrailApprovalDetails,
    action: &str,
) {
    let flagged = details
        .actions_required
        .iter()
        .filter_map(|required| required.get("category").and_then(flagged_category_key));
    let actions = client
        .guardrails
        .category_actions
        .get_or_insert_with(Vec::new);
    for category in flagged {
        match actions.iter_mut().find(|entry| entry.category == category) {
            Some(entry) => entry.action = action.to_string(),
            None => actions.push(lr_config::CategoryActionEntry {
                category,
                action: action.to_string(),
            }),
        }
    }
}

/// Give a client that was just added to the configuration its secret. Without
/// one it cannot connect, so it is removed again if that fails.
pub(crate) fn add_secret_or_remove_client(
    client: &lr_config::Client,
    client_manager: &lr_clients::ClientManager,
    config_manager: &ConfigManager,
) -> Result<String, String> {
    client_manager
        .add_client_with_secret(client.clone())
        .map_err(|error| {
            if let Err(e) = config_manager.delete_client(&client.id) {
                tracing::error!("Failed to remove client {} without a key: {e}", client.id);
            }
            error.to_string()
        })
}

/// Turn a client on or off in the settings and wherever it signs in.
fn apply_client_enabled(
    client_id: &str,
    enabled: bool,
    client_manager: &lr_clients::ClientManager,
    config_manager: &ConfigManager,
    token_store: &lr_clients::TokenStore,
) -> Result<(), String> {
    if !enabled {
        // Access ends at once, even if the settings cannot be changed. A token
        // issued until now is revoked, and no other can follow.
        client_manager
            .disable_client(client_id)
            .map_err(|e| e.to_string())?;
        token_store.revoke_client_tokens(client_id);
    }
    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.enabled = enabled;
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;
    if !found {
        return Err(format!("Client not found: {client_id}"));
    }
    if enabled {
        // Only now: the settings may refuse it, for example over its port.
        client_manager
            .enable_client(client_id)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Metadata only: no secret or credential fingerprint is returned.
#[derive(Debug, Clone, Serialize)]
pub struct ClientSecurityStatus {
    pub enabled: bool,
    pub has_credential: bool,
    pub credential_active: bool,
    pub credential_expires_at: Option<String>,
    pub review_idle_after_days: Option<u32>,
    pub last_used: Option<String>,
    pub idle_review_due: bool,
}
fn security_status(
    client_id: &str,
    manager: &lr_clients::ClientManager,
) -> Result<ClientSecurityStatus, String> {
    let client = manager
        .get_client(client_id)
        .ok_or_else(|| "Client not found".to_owned())?;
    let has_credential = manager
        .get_secret(client_id)
        .map_err(|e| e.to_string())?
        .is_some();
    Ok(ClientSecurityStatus {
        enabled: client.enabled,
        has_credential,
        credential_active: has_credential && client.credentials_active(),
        credential_expires_at: client
            .security
            .credential_expires_at
            .map(|date| date.to_rfc3339()),
        review_idle_after_days: client.security.review_idle_after_days,
        last_used: client.last_used.map(|date| date.to_rfc3339()),
        idle_review_due: client.idle_review_due_at(chrono::Utc::now()),
    })
}
#[command]
pub async fn get_client_security(
    client_id: String,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
) -> Result<ClientSecurityStatus, String> {
    security_status(&client_id, &client_manager)
}
#[command]
pub async fn set_client_security(
    client_id: String,
    credential_expires_at: Option<String>,
    review_idle_after_days: Option<u32>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    token_store: State<'_, Arc<lr_clients::TokenStore>>,
    app: AppHandle,
) -> Result<ClientSecurityStatus, String> {
    let expiry = credential_expires_at
        .map(|text| {
            chrono::DateTime::parse_from_rfc3339(&text)
                .map(|date| date.with_timezone(&chrono::Utc))
                .map_err(|_| "Credential expiry must be a valid ISO timestamp".to_owned())
        })
        .transpose()?;
    let mut security = client_manager
        .get_client(&client_id)
        .ok_or_else(|| "Client not found".to_owned())?
        .security;
    security.credential_expires_at = expiry;
    security.review_idle_after_days = review_idle_after_days;
    security.validate()?;
    client_manager
        .set_security(&client_id, security.clone())
        .map_err(|e| e.to_string())?;
    if !client_manager
        .get_client(&client_id)
        .is_some_and(|client| client.credentials_active())
    {
        token_store.revoke_client_tokens(&client_id);
    }
    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|client| client.id == client_id) {
                client.security.credential_expires_at = expiry;
                client.security.review_idle_after_days = review_idle_after_days;
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;
    if !found {
        return Err("Client not found in configuration".into());
    }
    config_manager.save().await.map_err(|e| e.to_string())?;
    app.emit("clients-changed", ()).map_err(|e| e.to_string())?;
    security_status(&client_id, &client_manager)
}
#[command]
pub async fn revoke_client_credentials(
    client_id: String,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    token_store: State<'_, Arc<lr_clients::TokenStore>>,
    app: AppHandle,
) -> Result<ClientSecurityStatus, String> {
    // Deny first, even if a later disk/keychain operation fails.
    client_manager
        .disable_client(&client_id)
        .map_err(|e| e.to_string())?;
    token_store.revoke_client_tokens(&client_id);
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|client| client.id == client_id) {
                client.enabled = false;
            }
        })
        .map_err(|e| e.to_string())?;
    // Persist disabled state before removing the secret so restart also denies.
    config_manager.save().await.map_err(|e| e.to_string())?;
    client_manager
        .revoke_credentials(&client_id)
        .map_err(|e| e.to_string())?;
    app.emit("clients-changed", ()).map_err(|e| e.to_string())?;
    security_status(&client_id, &client_manager)
}

#[derive(Debug, Clone, Serialize)]
pub struct ClientPrivacyProvider {
    pub instance_name: String,
    pub enabled: bool,
    pub assessment: lr_providers::privacy::ProviderPrivacyAssessment,
}
#[derive(Debug, Clone, Serialize)]
pub struct ClientPrivacyStatus {
    pub local_only: bool,
    pub no_retention: bool,
    pub metadata_only: bool,
    pub effective_metadata_only: bool,
    pub providers: Vec<ClientPrivacyProvider>,
}
fn privacy_status(
    client_id: &str,
    config: &ConfigManager,
    registry: &lr_providers::registry::ProviderRegistry,
) -> Result<ClientPrivacyStatus, String> {
    if !config
        .get()
        .clients
        .iter()
        .any(|client| client.id == client_id)
    {
        return Err("Client not found".into());
    }
    let policy = config.client_privacy(client_id);
    let mut providers = registry
        .get_provider_names()
        .into_iter()
        .map(|name| ClientPrivacyProvider {
            enabled: registry.is_provider_enabled(&name) == Some(true),
            assessment: registry.privacy_assessment(&name, &policy),
            instance_name: name,
        })
        .collect::<Vec<_>>();
    providers.sort_by(|a, b| a.instance_name.cmp(&b.instance_name));
    Ok(ClientPrivacyStatus {
        local_only: policy.local_only,
        no_retention: policy.no_retention,
        metadata_only: policy.metadata_only,
        effective_metadata_only: policy.redact_payloads(),
        providers,
    })
}
#[command]
pub async fn get_client_privacy(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
    registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
) -> Result<ClientPrivacyStatus, String> {
    privacy_status(&client_id, &config_manager, &registry)
}
#[command]
pub async fn set_client_privacy(
    client_id: String,
    local_only: bool,
    no_retention: bool,
    metadata_only: bool,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<ClientPrivacyStatus, String> {
    let policy = lr_config::ClientPrivacyConfig {
        local_only,
        no_retention,
        metadata_only,
    };
    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|client| client.id == client_id) {
                client.security.privacy = policy;
                found = true;
            }
        })
        .map_err(|error| error.to_string())?;
    if !found {
        return Err("Client not found".into());
    }
    let security = config_manager
        .get()
        .clients
        .into_iter()
        .find(|client| client.id == client_id)
        .ok_or_else(|| "Client not found".to_owned())?
        .security;
    client_manager
        .set_security(&client_id, security)
        .map_err(|error| error.to_string())?;
    config_manager.save().await.map_err(|error| {
        format!("Policy is active in this session but could not be saved: {error}")
    })?;
    app.emit("clients-changed", ())
        .map_err(|error| error.to_string())?;
    privacy_status(&client_id, &config_manager, &registry)
}

/// Client information for display
///
/// NOTE: This struct does NOT contain the client secret. The secret is stored
/// securely in the keychain and must be fetched separately via `get_client_value`.
/// The `client_id` field here is just the public identifier (same as `id`),
/// NOT the secret key used for authentication.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    /// The unique client identifier (UUID)
    pub id: String,
    /// Human-readable name for the client
    pub name: String,
    /// Public client identifier for OAuth (same as `id`, NOT the secret).
    /// To get the actual secret/API key, use `get_client_value` command.
    pub client_id: String,
    pub enabled: bool,
    pub strategy_id: String,
    /// Per-client context management override (None = inherit global, Some(false) = disabled)
    pub context_management_enabled: Option<bool>,
    /// Per-client catalog compression override (None = inherit global)
    pub catalog_compression_enabled: Option<bool>,
    pub created_at: String,
    pub last_used: Option<String>,
    /// Unified MCP permissions (hierarchical Allow/Ask/Off)
    pub mcp_permissions: McpPermissions,
    /// Unified Skills permissions (hierarchical Allow/Ask/Off)
    pub skills_permissions: SkillsPermissions,
    /// Coding agent permission (Allow/Ask/Off)
    pub coding_agent_permission: PermissionState,
    /// Which coding agent type this client uses
    pub coding_agent_type: Option<CodingAgentType>,
    /// Unified Model permissions (hierarchical Allow/Ask/Off)
    pub model_permissions: ModelPermissions,
    /// Marketplace permission state
    pub marketplace_permission: PermissionState,
    /// Sampling permission (Allow/Ask/Off)
    pub mcp_sampling_permission: PermissionState,
    /// Elicitation permission (Allow/Ask/Off)
    pub mcp_elicitation_permission: PermissionState,
    /// LLM access mode (off, gateway, proxy_inspect, proxy_rewrite)
    pub llm_mode: LlmMode,
    /// MCP access mode (off, gateway, via_llm)
    pub mcp_mode: McpMode,
    /// Template ID used to create this client
    pub template_id: Option<String>,
    /// Whether auto-sync of external app config is enabled
    pub sync_config: bool,
    /// Reverse-proxy binding — the address apps use, so Try It Out can send
    /// requests through the wrapped port rather than the native gateway.
    pub reverse_proxy: Option<lr_config::ClientReverseProxy>,
    /// Whether guardrails are active (has non-allow category_actions)
    pub guardrails_active: bool,
    /// Whether JSON repair is active (resolved from per-client override or global)
    pub json_repair_active: bool,
    /// Push Relay permission tree (client → server → event type; absent = inherit)
    pub push_permissions: lr_config::PushPermissions,
    /// Webhook callback URLs the user approved for this client
    pub push_webhook_urls: Vec<String>,
}

/// List all clients
#[command]
pub async fn list_clients(
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
) -> Result<Vec<ClientInfo>, String> {
    let config = config_manager.get();
    let clients = client_manager.list_clients();
    Ok(clients
        .into_iter()
        .filter(|c| !c.name.starts_with("_test_strategy_"))
        .map(|c| {
            // Get model_permissions from the client's strategy (no longer on client)
            let strategy_model_perms = config
                .strategies
                .iter()
                .find(|s| s.id == c.strategy_id)
                .map(|s| s.model_permissions.clone())
                .unwrap_or_default();
            ClientInfo {
                id: c.id.clone(),
                name: c.name.clone(),
                client_id: c.id.clone(),
                enabled: c.enabled,
                strategy_id: c.strategy_id.clone(),
                context_management_enabled: c.context_management_enabled,
                catalog_compression_enabled: c.catalog_compression_enabled,
                created_at: c.created_at.to_rfc3339(),
                last_used: c.last_used.map(|t| t.to_rfc3339()),
                mcp_permissions: c.mcp_permissions.clone(),
                skills_permissions: c.skills_permissions.clone(),
                coding_agent_permission: c.coding_agent_permission.clone(),
                coding_agent_type: c.coding_agent_type,
                model_permissions: strategy_model_perms,
                marketplace_permission: c.marketplace_permission.clone(),
                mcp_sampling_permission: c.mcp_sampling_permission.clone(),
                mcp_elicitation_permission: c.mcp_elicitation_permission.clone(),
                llm_mode: c.llm_mode,
                mcp_mode: c.mcp_mode,
                template_id: c.template_id.clone(),
                sync_config: c.sync_config,
                reverse_proxy: c.reverse_proxy.clone(),
                guardrails_active: guardrails_active_for(&c, &config),
                json_repair_active: c.json_repair.enabled.unwrap_or(config.json_repair.enabled),
                push_permissions: c.push_permissions.clone(),
                push_webhook_urls: c.push_webhook_urls.clone(),
            }
        })
        .collect())
}

/// Default reverse-proxy binding for a template, resolved against the provider
/// instances this LocalRouter already has. Returns `None` for templates that
/// don't wrap a local provider.
fn default_reverse_binding(
    template_id: &str,
    config_manager: &ConfigManager,
) -> Option<lr_config::ClientReverseProxy> {
    use crate::launcher::reverse_setup;

    let key = reverse_setup::provider_key_for_template(template_id)?;
    let (listen_port, upstream_port) = reverse_setup::default_ports(key)?;
    let provider_instance = config_manager
        .get()
        .providers
        .iter()
        .find(|p| match reverse_setup::provider_type_id(key) {
            Some(id) => p.provider_type.factory_id() == id,
            // Any server may be wrapped: only what listens there is meant.
            None => reverse_setup::is_local_on(p, &[listen_port]),
        })
        .map(|p| p.name.clone());

    Some(lr_config::ClientReverseProxy {
        listen_host: "127.0.0.1".to_string(),
        listen_port,
        upstream_url: format!("http://127.0.0.1:{upstream_port}"),
        provider_instance,
        paused: false,
    })
}

/// Create a new client
///
/// Optionally accepts the modes, `template_id` and `reverse_proxy`, so the
/// wizard finishes a client in a single round-trip: either the whole client
/// exists afterwards, or none.
#[command]
pub async fn create_client(
    name: String,
    llm_mode: Option<LlmMode>,
    mcp_mode: Option<McpMode>,
    template_id: Option<String>,
    reverse_proxy: Option<lr_config::ClientReverseProxy>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(String, ClientInfo), String> {
    tracing::info!("Creating new client with name: {}", name);

    // A reverse-proxy client is invalid without its binding, so resolve the
    // template's defaults when the caller didn't supply one explicitly.
    let reverse_proxy = match (llm_mode, reverse_proxy, template_id.as_deref()) {
        (Some(LlmMode::ReverseProxy), None, Some(tid)) => {
            default_reverse_binding(tid, &config_manager)
        }
        (_, rp, _) => rp,
    };

    // One update adds the client with everything it was asked to have, so
    // settings that are refused leave nothing behind.
    let (client, _strategy) = config_manager
        .create_client_with(name, |client| {
            if let Some(mode) = llm_mode {
                client.llm_mode = mode;
            }
            if let Some(mode) = mcp_mode {
                client.mcp_mode = mode;
            }
            client.template_id = template_id;
            client.reverse_proxy = reverse_proxy;
        })
        .map_err(|e| e.to_string())?;

    tracing::info!("Client created: {} ({})", client.name, client.id);

    let secret = add_secret_or_remove_client(&client, &client_manager, &config_manager)?;

    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit events for UI updates
    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    // Get model_permissions from the client's strategy
    let strategy_model_perms = {
        let cfg = config_manager.get();
        cfg.strategies
            .iter()
            .find(|s| s.id == client.strategy_id)
            .map(|s| s.model_permissions.clone())
            .unwrap_or_default()
    };

    let client_info = ClientInfo {
        id: client.id.clone(),
        name: client.name.clone(),
        client_id: client.id.clone(),
        enabled: client.enabled,
        strategy_id: client.strategy_id.clone(),
        context_management_enabled: client.context_management_enabled,
        catalog_compression_enabled: client.catalog_compression_enabled,
        created_at: client.created_at.to_rfc3339(),
        last_used: client.last_used.map(|t| t.to_rfc3339()),
        mcp_permissions: client.mcp_permissions.clone(),
        skills_permissions: client.skills_permissions.clone(),
        coding_agent_permission: client.coding_agent_permission.clone(),
        coding_agent_type: client.coding_agent_type,
        model_permissions: strategy_model_perms,
        marketplace_permission: client.marketplace_permission.clone(),
        mcp_sampling_permission: client.mcp_sampling_permission.clone(),
        mcp_elicitation_permission: client.mcp_elicitation_permission.clone(),
        llm_mode: client.llm_mode,
        mcp_mode: client.mcp_mode,
        template_id: client.template_id.clone(),
        sync_config: client.sync_config,
        reverse_proxy: client.reverse_proxy.clone(),
        guardrails_active: guardrails_active_for(&client, &config_manager.get()),
        json_repair_active: {
            let cfg = config_manager.get();
            client
                .json_repair
                .enabled
                .unwrap_or(cfg.json_repair.enabled)
        },
        push_permissions: client.push_permissions.clone(),
        push_webhook_urls: client.push_webhook_urls.clone(),
    };

    Ok((secret, client_info))
}

/// Delete a client
#[command]
pub async fn delete_client(
    client_id: String,
    token_store: State<'_, Arc<lr_clients::TokenStore>>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<(), String> {
    token_store.revoke_client_tokens(&client_id);

    tracing::info!("Deleting client: {}", client_id);

    let synced_template = synced_template(&config_manager.get(), &client_id);

    // Delete from client manager (removes from keychain and in-memory)
    client_manager
        .delete_client(&client_id)
        .map_err(|e| e.to_string())?;

    // Delete from config (cascade deletes owned strategies)
    config_manager
        .delete_client(&client_id)
        .map_err(|e| e.to_string())?;

    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Some(template_id) = synced_template {
        release_synced_app(
            &template_id,
            &config_manager,
            &client_manager,
            &provider_registry,
        );
    }

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit events for UI updates
    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    Ok(())
}

/// Generate a clone name with dedup suffix
/// "Clone of Foo" -> if exists -> "Clone of Foo (2)" -> "Clone of Foo (3)" etc.
fn generate_clone_name(original_name: &str, existing_names: &[&str]) -> String {
    let base = format!("Clone of {}", original_name);
    if !existing_names.contains(&base.as_str()) {
        return base;
    }
    let mut n = 2;
    loop {
        let candidate = format!("{} ({})", base, n);
        if !existing_names.contains(&candidate.as_str()) {
            return candidate;
        }
        n += 1;
    }
}

/// A new client with the settings of `source`; see [`clone_client`] for what
/// is not taken over.
fn cloned_client(
    source: &lr_config::Client,
    id: String,
    name: String,
    strategy_id: String,
    memory_folder: String,
) -> lr_config::Client {
    lr_config::Client {
        id,
        name,
        enabled: source.enabled,
        strategy_id,
        security: lr_config::ClientSecurityConfig {
            privacy: source.security.privacy.clone(),
            upstream_tools: source.security.upstream_tools.clone(),
            ..Default::default()
        },
        allowed_llm_providers: Vec::new(),
        mcp_server_access: lr_config::McpServerAccess::None,
        context_management_enabled: source.context_management_enabled,
        catalog_compression_enabled: source.catalog_compression_enabled,
        client_tools_indexing: source.client_tools_indexing.clone(),
        skills_access: lr_config::SkillsAccess::None,
        created_at: chrono::Utc::now(),
        last_used: None,
        roots: source.roots.clone(),
        mcp_sampling_permission: source.mcp_sampling_permission.clone(),
        mcp_elicitation_permission: source.mcp_elicitation_permission.clone(),
        mcp_sampling_max_tokens: source.mcp_sampling_max_tokens,
        mcp_sampling_rate_limit: source.mcp_sampling_rate_limit,
        mcp_sampling_enabled: false,
        mcp_sampling_requires_approval: true,
        firewall: source.firewall.clone(),
        marketplace_enabled: false,
        mcp_permissions: source.mcp_permissions.clone(),
        skills_permissions: source.skills_permissions.clone(),
        model_permissions: lr_config::ModelPermissions::default(), // model_permissions now lives on strategy
        marketplace_permission: source.marketplace_permission.clone(),
        coding_agents_permissions: lr_config::CodingAgentsPermissions::default(),
        coding_agent_permission: source.coding_agent_permission.clone(),
        coding_agent_type: source.coding_agent_type,
        client_mode: source.client_mode,
        llm_mode: if source.llm_mode == lr_config::LlmMode::ReverseProxy {
            lr_config::LlmMode::Gateway
        } else {
            source.llm_mode
        },
        mcp_mode: source.mcp_mode,
        template_id: source.template_id.clone(),
        sync_config: false, // Disabled for clones to avoid conflicts
        // A reverse-proxy binding owns a specific local port, so it must not be
        // duplicated; the clone falls back to the native gateway instead.
        reverse_proxy: None,
        guardrails_enabled: None,
        guardrails: source.guardrails.clone(),
        prompt_compression: source.prompt_compression.clone(),
        json_repair: source.json_repair.clone(),
        secret_scanning: source.secret_scanning.clone(),
        memory_enabled: source.memory_enabled,
        memory_folder: Some(memory_folder),
        push_permissions: source.push_permissions.clone(),
        // Approved webhook URLs describe the original app's setup, not the
        // clone's.
        push_webhook_urls: Vec::new(),
    }
}

/// Clone an existing client (deep copy with new identity)
///
/// Creates a new client by cloning all settings from an existing client.
/// The clone gets:
/// - A new UUID
/// - A new name ("Clone of {name}", with "(N)" suffix if duplicates exist)
/// - Its own secret in the keychain (independent from source)
/// - Its own strategy (deep-cloned from source)
/// - sync_config = false (to avoid conflicts with source)
/// - No administration rights, credential expiry or idle review: these were
///   decided for the source and its credential
/// - Fresh created_at timestamp, last_used = None
#[command]
pub async fn clone_client(
    client_id: String,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(String, ClientInfo), String> {
    tracing::info!("Cloning client: {}", client_id);

    let config = config_manager.get();

    // Find the source client
    let source_client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?
        .clone();

    // Find the source strategy
    let source_strategy = config
        .strategies
        .iter()
        .find(|s| s.id == source_client.strategy_id)
        .cloned();

    // Generate clone name with dedup
    let existing_names: Vec<&str> = config.clients.iter().map(|c| c.name.as_str()).collect();
    let clone_name = generate_clone_name(&source_client.name, &existing_names);

    // Create new IDs
    let new_client_id = uuid::Uuid::new_v4().to_string();
    let new_strategy_id = uuid::Uuid::new_v4().to_string();

    // Clone the strategy
    let new_strategy = if let Some(src_strategy) = source_strategy {
        lr_config::Strategy {
            routing_profile: src_strategy.routing_profile.clone(),
            route_versions: Default::default(),
            response_cache: Default::default(),
            id: new_strategy_id.clone(),
            name: lr_config::client_strategy_name(&clone_name),
            parent: Some(new_client_id.clone()),
            model_permissions: src_strategy.model_permissions.clone(),
            allowed_models: src_strategy.allowed_models.clone(),
            auto_config: src_strategy.auto_config.clone(),
            rate_limits: src_strategy.rate_limits.clone(),
            free_tier_only: src_strategy.free_tier_only,
            free_tier_fallback: src_strategy.free_tier_fallback.clone(),
        }
    } else {
        lr_config::Strategy::new_for_client(new_client_id.clone(), clone_name.clone())
    };

    // Generate unique memory folder for the clone
    let new_memory_folder = {
        let existing_folders: Vec<String> = config
            .clients
            .iter()
            .filter_map(|c| c.memory_folder.clone())
            .collect();
        lr_config::unique_memory_folder(&clone_name, &existing_folders)
    };

    let new_client = cloned_client(
        &source_client,
        new_client_id,
        clone_name,
        new_strategy_id,
        new_memory_folder,
    );

    // Add to config
    config_manager
        .update(|cfg| {
            cfg.clients.push(new_client.clone());
            cfg.strategies.push(new_strategy);
            cfg.ui.tray_stats.on_client_created(&new_client.id);
        })
        .map_err(|e| e.to_string())?;

    let secret = add_secret_or_remove_client(&new_client, &client_manager, &config_manager)?;

    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit events
    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    // Get model_permissions from the cloned strategy
    let strategy_model_perms = {
        let cfg = config_manager.get();
        cfg.strategies
            .iter()
            .find(|s| s.id == new_client.strategy_id)
            .map(|s| s.model_permissions.clone())
            .unwrap_or_default()
    };

    let client_info = ClientInfo {
        id: new_client.id.clone(),
        name: new_client.name.clone(),
        client_id: new_client.id.clone(),
        enabled: new_client.enabled,
        strategy_id: new_client.strategy_id.clone(),
        context_management_enabled: new_client.context_management_enabled,
        catalog_compression_enabled: new_client.catalog_compression_enabled,
        created_at: new_client.created_at.to_rfc3339(),
        last_used: None,
        mcp_permissions: new_client.mcp_permissions.clone(),
        skills_permissions: new_client.skills_permissions.clone(),
        coding_agent_permission: new_client.coding_agent_permission.clone(),
        coding_agent_type: new_client.coding_agent_type,
        model_permissions: strategy_model_perms,
        marketplace_permission: new_client.marketplace_permission.clone(),
        mcp_sampling_permission: new_client.mcp_sampling_permission.clone(),
        mcp_elicitation_permission: new_client.mcp_elicitation_permission.clone(),
        llm_mode: new_client.llm_mode,
        mcp_mode: new_client.mcp_mode,
        template_id: new_client.template_id.clone(),
        sync_config: false,
        reverse_proxy: new_client.reverse_proxy.clone(),
        guardrails_active: guardrails_active_for(&new_client, &config_manager.get()),
        json_repair_active: {
            let cfg = config_manager.get();
            new_client
                .json_repair
                .enabled
                .unwrap_or(cfg.json_repair.enabled)
        },
        push_permissions: new_client.push_permissions.clone(),
        push_webhook_urls: new_client.push_webhook_urls.clone(),
    };

    Ok((secret, client_info))
}

/// Update client name
#[command]
pub async fn update_client_name(
    client_id: String,
    name: String,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!("Updating client {} name to: {}", client_id, name);

    // Update in config
    let mut strategies_renamed = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.name = name.clone();
            }

            // Also rename strategies that have this client as parent
            for strategy in cfg.strategies.iter_mut() {
                if strategy.parent.as_ref() == Some(&client_id) {
                    strategy.name = client_strategy_name(&name);
                    strategies_renamed = true;
                }
            }
        })
        .map_err(|e| e.to_string())?;

    // Update in client manager (in-memory)
    client_manager
        .update_client(&client_id, Some(name), None)
        .map_err(|e| e.to_string())?;

    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit events for UI updates
    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }
    if strategies_renamed {
        if let Err(e) = app.emit("strategies-changed", ()) {
            tracing::error!("Failed to emit strategies-changed event: {}", e);
        }
    }

    Ok(())
}

/// Enable or disable a client
#[command]
pub async fn toggle_client_enabled(
    client_id: String,
    token_store: State<'_, Arc<lr_clients::TokenStore>>,
    enabled: bool,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!("Setting client {} enabled: {}", client_id, enabled);

    apply_client_enabled(
        &client_id,
        enabled,
        &client_manager,
        &config_manager,
        &token_store,
    )?;

    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit clients-changed event for UI updates
    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Rotate a client's secret (API key)
///
/// Generates a new secret for the client and stores it in the keychain.
/// The old secret is immediately invalidated.
/// If the client has sync_config enabled, the external config is updated.
///
/// # Arguments
/// * `client_id` - The client ID whose secret should be rotated
///
/// # Returns
/// The new secret string (shown once to the user)
#[command]
pub async fn rotate_client_secret(
    client_id: String,
    token_store: State<'_, Arc<lr_clients::TokenStore>>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<String, String> {
    tracing::info!("Rotating secret for client: {}", client_id);

    let new_secret = client_manager
        .rotate_secret(&client_id)
        .map_err(|e| e.to_string())?;
    // Afterwards: until then the old secret still obtained tokens.
    token_store.revoke_client_tokens(&client_id);

    // A tool configured for the HTTPS proxy carries the secret in its proxy
    // URL; rewrite it, or the tool is locked out until reconfigured by hand.
    if let Some(sync) = app.try_state::<crate::launcher::proxy_sync::ProxyClientSync>() {
        sync.clients_changed();
    }

    // If sync_config is enabled, update external config with new secret
    let config = config_manager.get();
    if let Some(client) = config.clients.iter().find(|c| c.id == client_id) {
        if client.sync_config && client.template_id.is_some() {
            sync_client_config_in_background(
                client_id,
                &config_manager,
                &client_manager,
                &provider_registry,
            );
        }
    }

    Ok(new_secret)
}

/// Toggle context management for a specific client.
///
/// # Arguments
/// * `client_id` - Client ID
/// * `enabled` - None = inherit global setting, Some(false) = disabled for this client
#[command]
pub async fn toggle_client_context_management(
    client_id: String,
    enabled: Option<bool>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Setting client {} context management: {:?}",
        client_id,
        enabled
    );

    // Update in client manager (in-memory)
    client_manager
        .set_context_management_enabled(&client_id, enabled)
        .map_err(|e| e.to_string())?;

    // Update in config (for persistence)
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.context_management_enabled = enabled;
            }
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Toggle catalog compression for a specific client.
///
/// # Arguments
/// * `client_id` - Client ID
/// * `enabled` - None = inherit global setting, Some(false) = disabled for this client
#[command]
pub async fn toggle_client_catalog_compression(
    client_id: String,
    enabled: Option<bool>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Setting client {} catalog compression: {:?}",
        client_id,
        enabled
    );

    // Update in client manager (in-memory)
    client_manager
        .set_catalog_compression_enabled(&client_id, enabled)
        .map_err(|e| e.to_string())?;

    // Update in config (for persistence)
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.catalog_compression_enabled = enabled;
            }
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Get client tools indexing permissions for a client.
#[command]
pub async fn get_client_tools_indexing(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<Option<lr_config::ClientToolsIndexingPermissions>, String> {
    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;
    Ok(client.client_tools_indexing.clone())
}

/// Set client tools indexing permission at global or tool level.
/// Pass state=None to clear an override (revert to inherit).
#[command]
pub async fn set_client_tools_indexing(
    client_id: String,
    level: String,
    key: Option<String>,
    state: Option<String>,
    config_manager: State<'_, ConfigManager>,
    context_mode_vs: State<'_, Arc<lr_mcp::gateway::context_mode::ContextModeVirtualServer>>,
    mcp_via_llm_manager: State<'_, Arc<lr_mcp_via_llm::McpViaLlmManager>>,
    app: AppHandle,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                let perms = client
                    .client_tools_indexing
                    .get_or_insert_with(Default::default);

                match level.as_str() {
                    "global" => {
                        perms.global = state.as_ref().map(|s| match s.as_str() {
                            "disable" => lr_config::IndexingState::Disable,
                            _ => lr_config::IndexingState::Enable,
                        });
                    }
                    "global_clear" => {
                        perms.global = None;
                    }
                    "tool" => {
                        if let Some(ref k) = key {
                            if let Some(ref s) = state {
                                let indexing_state = match s.as_str() {
                                    "disable" => lr_config::IndexingState::Disable,
                                    _ => lr_config::IndexingState::Enable,
                                };
                                perms.tools.insert(k.clone(), indexing_state);
                            }
                        }
                    }
                    "tool_clear" => {
                        if let Some(ref k) = key {
                            perms.tools.remove(k);
                        }
                    }
                    "clear_all" => {
                        client.client_tools_indexing = None;
                    }
                    _ => {}
                }

                // Clean up: if perms are now empty, set to None
                if let Some(ref p) = client.client_tools_indexing {
                    if p.global.is_none() && p.tools.is_empty() {
                        client.client_tools_indexing = None;
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;

    // Propagate updated config to runtime state managers
    let new_config = config_manager.get().context_management.clone();
    context_mode_vs.update_config(new_config.clone());
    mcp_via_llm_manager.update_context_management_config(new_config);

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Get the client bearer token value (secret)
///
/// For clients, the secret is stored in the keychain, just like API keys.
/// This provides a consistent interface with get_api_key_value.
///
/// # Arguments
/// * `id` - The client_id
///
/// # Returns
/// * The client secret (which is used as the bearer token)
#[command]
pub async fn get_client_value(
    id: String,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
) -> Result<String, String> {
    // Get the client to verify it exists and get its internal ID
    let client = client_manager
        .get_client(&id)
        .ok_or_else(|| format!("Client not found: {}", id))?;

    // Retrieve the secret from the keychain using the internal ID
    client_manager
        .get_secret(&client.id)
        .map_err(|e| format!("Failed to retrieve client secret: {}", e))?
        .ok_or_else(|| format!("Client secret not found in keychain: {}", id))
}

/// Effective configuration for a client (with inheritance resolved)
#[derive(Debug, Clone, Serialize)]
pub struct ClientEffectiveConfig {
    pub strategy_name: String,
    /// Effective context management (resolved from client override or global)
    pub context_management_effective: bool,
    /// "client" if overridden, "global" if inherited
    pub context_management_source: String,
    /// Effective catalog compression (resolved from client override or global)
    pub catalog_compression_effective: bool,
    /// "client" if overridden, "global" if inherited
    pub catalog_compression_source: String,
    /// Effective JSON repair (resolved from client override or global)
    pub json_repair_effective: bool,
    /// "client" if overridden, "global" if inherited
    pub json_repair_source: String,
}

/// Get the effective (inheritance-resolved) configuration for a client.
#[command]
pub async fn get_client_effective_config(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<ClientEffectiveConfig, String> {
    let config = config_manager.get();

    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;

    let strategy_name = config
        .strategies
        .iter()
        .find(|s| s.id == client.strategy_id)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| "Unknown".to_string());

    let ctx = &config.context_management;

    Ok(ClientEffectiveConfig {
        strategy_name,
        context_management_effective: client.is_context_management_enabled(ctx),
        context_management_source: if client.context_management_enabled.is_some() {
            "client".to_string()
        } else {
            "global".to_string()
        },
        catalog_compression_effective: client.is_catalog_compression_enabled(ctx),
        catalog_compression_source: if client.catalog_compression_enabled.is_some() {
            "client".to_string()
        } else {
            "global".to_string()
        },
        json_repair_effective: client
            .json_repair
            .enabled
            .unwrap_or(config.json_repair.enabled),
        json_repair_source: if client.json_repair.enabled.is_some() {
            "client".to_string()
        } else {
            "global".to_string()
        },
    })
}

// ============================================================================
// Strategy Management Commands
// ============================================================================

/// List all routing strategies
#[command]
pub async fn list_strategies(
    config_manager: State<'_, ConfigManager>,
) -> Result<Vec<lr_config::Strategy>, String> {
    let config = config_manager.get();
    Ok(config.strategies)
}

/// Get a specific strategy by ID
#[command]
pub async fn get_strategy(
    strategy_id: String,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<lr_config::Strategy, String> {
    {
        let config = config_manager.get();
        if let Some(strategy) = config.strategies.iter().find(|s| s.id == strategy_id) {
            return Ok(strategy.clone());
        }
    }

    // Self-heal: a runtime call to `get_strategy` can land here if a
    // client's `strategy_id` got out of sync with `cfg.strategies` —
    // most commonly when an upstream config-load path was skipped (e.g.
    // a fresh ConfigManager without the strategy push), or a past
    // partial save left the client referencing a dropped strategy.
    // If a client is currently using this `strategy_id`, auto-create a
    // matching strategy so the LLM tab can render instead of dead-ending
    // with "Strategy not found".
    let healed = {
        let config = config_manager.get();
        config
            .clients
            .iter()
            .find(|c| c.strategy_id == strategy_id)
            .map(|c| (c.id.clone(), c.name.clone()))
    };
    if let Some((client_id, client_name)) = healed {
        let strategy = lr_config::Strategy::new_for_client_with_id(
            strategy_id.clone(),
            client_id,
            client_name,
        );
        let strategy_clone = strategy.clone();
        config_manager
            .update(|cfg| {
                cfg.strategies.push(strategy);
            })
            .map_err(|e| e.to_string())?;
        config_manager.save().await.map_err(|e| e.to_string())?;
        tracing::warn!(
            "Auto-created strategy '{}' for orphan client (self-heal).",
            strategy_id
        );
        if let Err(e) = app.emit("strategies-changed", ()) {
            tracing::error!("Failed to emit strategies-changed event: {}", e);
        }
        return Ok(strategy_clone);
    }

    Err(format!("Strategy not found: {}", strategy_id))
}

/// Recover a client's missing strategy by auto-creating one for it.
///
/// User-triggered escape hatch from the LLM tab when `get_strategy`
/// dead-ended with "Strategy not found" (e.g. after a manual config
/// edit, or a binary that pre-dated the heal-on-load pass). Reuses
/// the client's existing `strategy_id` so the link stays intact.
#[command]
pub async fn recover_client_strategy(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<lr_config::Strategy, String> {
    let (strategy_id, client_name) = {
        let config = config_manager.get();
        let client = config
            .clients
            .iter()
            .find(|c| c.id == client_id)
            .ok_or_else(|| format!("Client not found: {}", client_id))?;
        (client.strategy_id.clone(), client.name.clone())
    };

    // If the strategy already exists, just return it (idempotent).
    {
        let config = config_manager.get();
        if let Some(strategy) = config.strategies.iter().find(|s| s.id == strategy_id) {
            return Ok(strategy.clone());
        }
    }

    let strategy = lr_config::Strategy::new_for_client_with_id(
        strategy_id.clone(),
        client_id,
        client_name.clone(),
    );
    let strategy_clone = strategy.clone();
    config_manager
        .update(|cfg| {
            cfg.strategies.push(strategy);
        })
        .map_err(|e| e.to_string())?;
    config_manager.save().await.map_err(|e| e.to_string())?;
    tracing::warn!(
        "Recovered orphan strategy '{}' for client '{}' (user-triggered).",
        strategy_id,
        client_name
    );
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }
    Ok(strategy_clone)
}

/// Create a new routing strategy
#[command]
pub async fn create_strategy(
    name: String,
    parent: Option<String>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<lr_config::Strategy, String> {
    tracing::info!("Creating strategy: {}", name);

    let strategy = if let Some(parent_id) = parent {
        // Validate parent exists
        let config = config_manager.get();
        let client = config
            .clients
            .iter()
            .find(|c| c.id == parent_id)
            .ok_or_else(|| format!("Parent client not found: {}", parent_id))?;

        lr_config::Strategy::new_for_client(parent_id, client.name.clone())
    } else {
        lr_config::Strategy::new(name)
    };

    let strategy_clone = strategy.clone();

    config_manager
        .update(|cfg| {
            cfg.strategies.push(strategy);
        })
        .map_err(|e| e.to_string())?;

    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit event for UI updates
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    tracing::info!("Strategy created: {}", strategy_clone.id);

    Ok(strategy_clone)
}

/// Update a routing strategy
#[command]
pub async fn update_strategy(
    strategy_id: String,
    response_cache: Option<lr_config::ResponseCacheConfig>,
    router: State<'_, Arc<lr_router::Router>>,
    name: Option<String>,
    allowed_models: Option<lr_config::AvailableModelsSelection>,
    model_permissions: Option<lr_config::ModelPermissions>,
    auto_config: Option<lr_config::AutoModelConfig>,
    rate_limits: Option<Vec<lr_config::StrategyRateLimit>>,
    free_tier_only: Option<bool>,
    free_tier_fallback: Option<lr_config::FreeTierFallback>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!("Updating strategy: {}", strategy_id);
    if let Some(auto) = &auto_config {
        auto.adaptive_routing.validate()?;
        auto.session_routing.validate()?;
    }
    if let Some(policy) = auto_config.as_ref().and_then(|a| a.routing_policy.as_ref()) {
        policy.validate()?;
    }

    if let Some(settings) = &response_cache {
        settings.validate()?;
    }
    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(strategy) = cfg.strategies.iter_mut().find(|s| s.id == strategy_id) {
                if let Some(settings) = response_cache {
                    strategy.response_cache = settings;
                }
                if let Some(new_name) = name {
                    strategy.name = new_name;
                }
                if let Some(perms) = model_permissions {
                    strategy.model_permissions = perms;
                }
                // Legacy: allowed_models is still accepted for backward compat
                if let Some(models) = allowed_models {
                    strategy.allowed_models = models;
                }
                if let Some(config) = auto_config {
                    strategy.auto_config = Some(config);
                }
                if let Some(limits) = rate_limits {
                    strategy.rate_limits = limits;
                }
                if let Some(free_tier) = free_tier_only {
                    strategy.free_tier_only = free_tier;
                }
                if let Some(fallback) = free_tier_fallback {
                    strategy.free_tier_fallback = fallback;
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Strategy not found: {}", strategy_id));
    }

    // Invalidate retained payloads and in-flight insertions when client policy changes.
    for client in config_manager
        .get()
        .clients
        .iter()
        .filter(|c| c.strategy_id == strategy_id)
    {
        router.clear_response_cache(Some(&client.id));
    }
    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit event for UI updates
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    tracing::info!("Strategy updated: {}", strategy_id);

    Ok(())
}

/// Delete a routing strategy
#[command]
pub async fn delete_strategy(
    strategy_id: String,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!("Deleting strategy: {}", strategy_id);

    // Check if any clients are using this strategy
    let config = config_manager.get();
    let clients_using = config
        .clients
        .iter()
        .filter(|c| c.strategy_id == strategy_id)
        .count();

    if clients_using > 0 {
        return Err(format!(
            "Cannot delete strategy: {} client(s) are using it",
            clients_using
        ));
    }

    // Delete the strategy
    config_manager
        .update(|cfg| {
            cfg.strategies.retain(|s| s.id != strategy_id);
        })
        .map_err(|e| e.to_string())?;

    // Persist to disk
    config_manager.save().await.map_err(|e| e.to_string())?;

    // Rebuild tray menu
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::error!("Failed to rebuild tray menu: {}", e);
    }

    // Emit event for UI updates
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    tracing::info!("Strategy deleted: {}", strategy_id);

    Ok(())
}

// ============================================================================
// Feature Client Status Commands
// ============================================================================

/// Status of one client for a specific optimize feature
#[derive(Debug, Clone, Serialize)]
pub struct ClientFeatureStatus {
    pub client_id: String,
    pub client_name: String,
    /// Whether the feature is effectively active for this client
    pub active: bool,
    /// "override" if per-client setting exists, "global" if inherited
    pub source: String,
    /// Feature-specific effective value (e.g. "ask", "notify", "off" for secret_scanning)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_value: Option<String>,
}

/// `effective_value` of an enabled decision-routing policy: "routing" when it
/// can choose routes, otherwise the `RoutingPolicyIssue` code (requests then
/// all take the default route). `None` when no policy is enabled.
fn decision_routing_status(policy: Option<&lr_config::RoutingPolicy>) -> Option<&'static str> {
    let policy = policy.filter(|p| p.enabled)?;
    Some(policy.setup_issue().map_or("routing", |issue| issue.code()))
}

/// Get effective feature status for all clients
#[command]
pub async fn get_feature_clients_status(
    feature: String,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
) -> Result<Vec<ClientFeatureStatus>, String> {
    let config = config_manager.get();
    let clients = client_manager.list_clients();

    Ok(clients
        .into_iter()
        .filter(|c| !c.name.starts_with("_test_strategy_"))
        .map(|c| {
            let (active, source, effective_value) = match feature.as_str() {
                "json_repair" => (
                    c.json_repair.enabled.unwrap_or(config.json_repair.enabled),
                    if c.json_repair.enabled.is_some() {
                        "override"
                    } else {
                        "global"
                    },
                    None,
                ),
                "prompt_compression" => (
                    c.prompt_compression
                        .enabled
                        .unwrap_or(config.prompt_compression.enabled),
                    if c.prompt_compression.enabled.is_some() {
                        "override"
                    } else {
                        "global"
                    },
                    None,
                ),
                "guardrails" => {
                    let effective_actions = effective_guardrail_actions(&c, &config);
                    let active_count = effective_actions
                        .iter()
                        .filter(|a| a.action != "allow")
                        .count();
                    (
                        guardrails_active_for(&c, &config),
                        if c.guardrails.category_actions.is_some() {
                            "override"
                        } else {
                            "global"
                        },
                        Some(format!("{} active", active_count)),
                    )
                }
                "secret_scanning" => {
                    let effective_action = c
                        .secret_scanning
                        .action
                        .as_ref()
                        .unwrap_or(&config.secret_scanning.action);
                    let value = match effective_action {
                        lr_config::SecretScanAction::Redact => "redact",
                        lr_config::SecretScanAction::Ask => "ask",
                        lr_config::SecretScanAction::Notify => "notify",
                        lr_config::SecretScanAction::Off => "off",
                    };
                    (
                        *effective_action != lr_config::SecretScanAction::Off,
                        if c.secret_scanning.action.is_some() {
                            "override"
                        } else {
                            "global"
                        },
                        Some(value.to_string()),
                    )
                }
                "catalog_compression" => (
                    c.is_catalog_compression_enabled(&config.context_management),
                    if c.catalog_compression_enabled.is_some() {
                        "override"
                    } else {
                        "global"
                    },
                    None,
                ),
                "context_management" => (
                    c.is_context_management_enabled(&config.context_management),
                    if c.context_management_enabled.is_some() {
                        "override"
                    } else {
                        "global"
                    },
                    None,
                ),
                "memory" => (
                    c.memory_enabled.unwrap_or(false),
                    if c.memory_enabled.is_some() {
                        "override"
                    } else {
                        "global"
                    },
                    None,
                ),
                "coding_agents" => {
                    let value = match c.coding_agent_permission {
                        lr_config::PermissionState::Allow => "allow",
                        lr_config::PermissionState::Ask => "ask",
                        lr_config::PermissionState::Off => "off",
                    };
                    (
                        c.coding_agent_permission != lr_config::PermissionState::Off,
                        "global", // coding agent permission is always per-client (no global default to inherit)
                        Some(value.to_string()),
                    )
                }
                "decision_routing" | "strong_weak" => {
                    let policy = config
                        .strategies
                        .iter()
                        .find(|s| s.id == c.strategy_id)
                        .and_then(|s| s.auto_config.as_ref())
                        .and_then(|ac| ac.routing_policy.as_ref());
                    (
                        policy.is_some_and(|p| p.enabled),
                        "global",
                        decision_routing_status(policy).map(str::to_string),
                    )
                }
                "push_relay" => {
                    let effective = c
                        .push_permissions
                        .global
                        .unwrap_or(config.push_relay.default_permission);
                    let value = match effective {
                        lr_config::PushPermission::Allow => "allow",
                        lr_config::PushPermission::Ask => "ask",
                        lr_config::PushPermission::Off => "off",
                    };
                    (
                        c.may_receive_push(&config.push_relay),
                        if c.push_permissions.is_empty() {
                            "global"
                        } else {
                            "override"
                        },
                        Some(value.to_string()),
                    )
                }
                _ => (false, "global", None),
            };

            ClientFeatureStatus {
                client_id: c.id.clone(),
                client_name: c.name.clone(),
                active,
                source: source.to_string(),
                effective_value,
            }
        })
        .collect())
}

// ============================================================================
// Firewall Approval Commands
// ============================================================================

/// Config key for a flagged category from a guardrail approval request.
///
/// `SafetyCategory` serializes built-in variants as snake_case strings and
/// `Custom(name)` (for example the `guardrail_error` pseudo-category) as
/// `{"custom": name}`; the per-client `category_actions` list is keyed by the
/// bare name in both cases.
fn flagged_category_key(category: &serde_json::Value) -> Option<String> {
    match category {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Object(obj) => obj
            .get("custom")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        _ => None,
    }
}

/// Submit a response to a pending firewall approval request
#[command]
pub async fn submit_firewall_approval(
    app: AppHandle,
    request_id: String,
    action: lr_mcp::gateway::firewall::FirewallApprovalAction,
    edited_arguments: Option<String>,
    state: State<'_, Arc<lr_server::state::AppState>>,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    tray_graph_manager: State<'_, Arc<crate::control::tray::TrayGraphManager>>,
) -> Result<(), String> {
    answer_firewall_approval(
        app.clone(),
        request_id.clone(),
        action,
        edited_arguments,
        state,
        config_manager,
        client_manager,
        tray_graph_manager,
    )
    .await?;
    crate::control::approvals::closed(
        &app,
        crate::control::approvals::ApprovalKind::Firewall,
        &request_id,
    );
    Ok(())
}

async fn answer_firewall_approval(
    app: AppHandle,
    request_id: String,
    action: lr_mcp::gateway::firewall::FirewallApprovalAction,
    edited_arguments: Option<String>,
    state: State<'_, Arc<lr_server::state::AppState>>,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    tray_graph_manager: State<'_, Arc<crate::control::tray::TrayGraphManager>>,
) -> Result<(), String> {
    use lr_mcp::gateway::firewall::FirewallApprovalAction;

    tracing::info!(
        "Submitting firewall approval for request {}: {:?} (has_edits: {})",
        request_id,
        action,
        edited_arguments.is_some()
    );

    let pending = state.mcp_gateway.firewall_manager.list_pending();
    let one_shot = pending.iter().find(|pending| {
        pending.request_id == request_id
            && lr_mcp::gateway::firewall::is_one_shot(&pending.server_name)
    });
    if let Some(pending) = one_shot {
        // Whoever asked about a password remembers these for its item.
        let remembered = matches!(
            action,
            FirewallApprovalAction::Allow1Hour | FirewallApprovalAction::AllowSession
        ) && pending.password_use.is_some();
        let allowed = action == FirewallApprovalAction::AllowOnce || remembered;
        let action = if allowed && edited_arguments.is_none() {
            action
        } else {
            FirewallApprovalAction::Deny
        };
        return state
            .mcp_gateway
            .firewall_manager
            .submit_response(&request_id, action, None)
            .map_err(|error| error.to_string());
    }

    if matches!(
        action,
        FirewallApprovalAction::RedactOnce | FirewallApprovalAction::ReplaceSecrets
    ) && !state
        .mcp_gateway
        .firewall_manager
        .list_pending()
        .iter()
        .any(|p| p.request_id == request_id && p.is_secret_scan_request && !p.is_notify_only)
    {
        return Err("Redaction is only available for a pending blocking secret scan".into());
    }

    // Never silently approve the original payload when the user's edits are
    // malformed. Denial does not use edits and must always remain possible.
    let edited_args_value = if matches!(
        action,
        FirewallApprovalAction::AllowOnce
            | FirewallApprovalAction::AllowSession
            | FirewallApprovalAction::Allow1Minute
            | FirewallApprovalAction::Allow1Hour
            | FirewallApprovalAction::AllowPermanent
            | FirewallApprovalAction::AllowCategories
    ) {
        super::input_validation::parse_approval_arguments(edited_arguments.as_deref())?
    } else {
        None
    };

    // If a persistent action, get the pending session info before submitting
    // so we can update client permissions or add time-based approval/denial
    let pending_info = if matches!(
        action,
        FirewallApprovalAction::AllowPermanent
            | FirewallApprovalAction::Allow1Minute
            | FirewallApprovalAction::Allow1Hour
            | FirewallApprovalAction::DenyAlways
            | FirewallApprovalAction::BlockCategories
            | FirewallApprovalAction::AllowCategories
            | FirewallApprovalAction::Deny1Hour
            | FirewallApprovalAction::AllowSession
            | FirewallApprovalAction::DenySession
            | FirewallApprovalAction::DisableClient
    ) {
        state
            .mcp_gateway
            .firewall_manager
            .list_pending()
            .into_iter()
            .find(|p| p.request_id == request_id)
    } else {
        None
    };

    // Compute the submit action (some actions are remapped for the gateway)
    // BlockCategories and Deny1Hour are handled locally → submit as Deny
    // AllowCategories is handled locally → submit as AllowOnce
    let submit_action = match &action {
        FirewallApprovalAction::BlockCategories => FirewallApprovalAction::Deny,
        FirewallApprovalAction::Deny1Hour => FirewallApprovalAction::Deny,
        FirewallApprovalAction::DisableClient => FirewallApprovalAction::Deny,
        FirewallApprovalAction::AllowCategories => FirewallApprovalAction::AllowOnce,
        other => other.clone(),
    };

    // Phase 1: Update config/trackers BEFORE submitting response to the gateway.
    // This ensures that by the time the gateway unblocks and the client sends the
    // next request, the ClientManager already has the updated permissions
    // (config_manager.update() synchronously calls sync_clients()).
    // Wrapped in an async block so that errors don't prevent submit_response (Phase 2)
    // from being called — the current request must always get a response.
    // Push Relay applies its own decisions (session overrides, permanent
    // permissions and approved webhook URLs) when the response reaches it.
    let is_push_relay_request = pending_info
        .as_ref()
        .is_some_and(|info| info.is_push_event_request);
    let changes_settings = pending_info.is_some()
        && !is_push_relay_request
        && matches!(
            action,
            FirewallApprovalAction::AllowPermanent
                | FirewallApprovalAction::DenyAlways
                | FirewallApprovalAction::BlockCategories
                | FirewallApprovalAction::AllowCategories
                | FirewallApprovalAction::DisableClient
        );
    let phase1_err = async {
        if is_push_relay_request {
            return Ok::<(), String>(());
        }
        match action {
            FirewallApprovalAction::AllowPermanent => {
                if let Some(ref info) = pending_info {
                    if info.is_guardrail_request {
                        config_manager
                            .update(|cfg| {
                                let global = &cfg.guardrails.category_actions;
                                if let Some(client) =
                                    cfg.clients.iter_mut().find(|c| c.id == info.client_id)
                                {
                                    allow_all_guardrails(client, global);
                                }
                            })
                            .map_err(|e| e.to_string())?;
                        config_manager.save().await.map_err(|e| e.to_string())?;
                        tracing::info!(
                            "Guardrails allow everything for client {} from now on",
                            info.client_id
                        );
                    } else if info.is_auto_router_request {
                        // Set auto_config.permission to Allow permanently
                        update_auto_router_permission(
                            &config_manager,
                            &info.client_id,
                            lr_config::PermissionState::Allow,
                        )
                        .await?;
                    } else if info.is_free_tier_fallback {
                        // Set free_tier_fallback to Allow permanently
                        update_free_tier_fallback_config(
                            &config_manager,
                            &info.client_id,
                            lr_config::FreeTierFallback::Allow,
                        )
                        .await?;
                    } else if info.is_model_request {
                        // Update model permissions to Allow
                        update_model_permission_for_allow_permanent(&config_manager, info).await?;
                    } else {
                        // Update MCP/skill tool permissions to Allow
                        update_permission_for_allow_permanent(&config_manager, info).await?;
                    }
                } else {
                    tracing::warn!(
                        "AllowPermanent requested but couldn't find pending info for request {}",
                        request_id
                    );
                }
            }
            FirewallApprovalAction::Allow1Minute => {
                if let Some(ref info) = pending_info {
                    if info.is_guardrail_request {
                        state
                            .guardrail_approval_tracker
                            .add_1_minute_bypass(&info.client_id);
                        tracing::info!(
                            "Added 1-minute guardrail bypass for client {}",
                            info.client_id
                        );
                    } else if info.is_auto_router_request {
                        state
                            .auto_router_approval_tracker
                            .add_1_minute_approval(&info.client_id);
                        tracing::info!(
                            "Added 1-minute auto-router approval for client {}",
                            info.client_id
                        );
                    } else if info.is_free_tier_fallback {
                        state
                            .free_tier_approval_tracker
                            .add_1_minute_approval(&info.client_id);
                        tracing::info!(
                            "Added 1-minute free-tier fallback approval for client {}",
                            info.client_id
                        );
                    } else if info.is_model_request {
                        state.model_approval_tracker.add_1_minute_approval(
                            &info.client_id,
                            &info.server_name,
                            &info.tool_name,
                        );
                        tracing::info!(
                            "Added 1-minute model approval for client {} model {}__{}",
                            info.client_id,
                            info.server_name,
                            info.tool_name
                        );
                    }
                } else {
                    tracing::warn!(
                        "Allow1Minute requested but couldn't find pending info for request {}",
                        request_id
                    );
                }
            }
            FirewallApprovalAction::Allow1Hour => {
                if let Some(ref info) = pending_info {
                    if info.is_guardrail_request {
                        // Add time-based guardrail bypass (1 hour)
                        state
                            .guardrail_approval_tracker
                            .add_1_hour_bypass(&info.client_id);
                        tracing::info!(
                            "Added 1-hour guardrail bypass for client {}",
                            info.client_id
                        );
                    } else if info.is_auto_router_request {
                        // Add time-based auto-router approval (1 hour)
                        state
                            .auto_router_approval_tracker
                            .add_1_hour_approval(&info.client_id);
                        tracing::info!(
                            "Added 1-hour auto-router approval for client {}",
                            info.client_id
                        );
                    } else if info.is_free_tier_fallback {
                        // Add time-based free-tier fallback approval (1 hour)
                        state
                            .free_tier_approval_tracker
                            .add_1_hour_approval(&info.client_id);
                        tracing::info!(
                            "Added 1-hour free-tier fallback approval for client {}",
                            info.client_id
                        );
                    } else if info.is_model_request {
                        // Add time-based model approval (1 hour)
                        // server_name contains provider, tool_name contains model_id
                        state.model_approval_tracker.add_1_hour_approval(
                            &info.client_id,
                            &info.server_name,
                            &info.tool_name,
                        );
                        tracing::info!(
                            "Added 1-hour model approval for client {} model {}__{}",
                            info.client_id,
                            info.server_name,
                            info.tool_name
                        );
                    } else if info.is_secret_scan_request {
                        // Add time-based secret scan bypass (1 hour)
                        state
                            .secret_scan_approval_tracker
                            .add_1_hour_bypass(&info.client_id);
                        tracing::info!(
                            "Added 1-hour secret scan bypass for client {}",
                            info.client_id
                        );
                    }
                    // Note: Allow1Hour for MCP/skill tools is not applicable (they use AllowSession)
                } else {
                    tracing::warn!(
                        "Allow1Hour requested but couldn't find pending info for request {}",
                        request_id
                    );
                }
            }
            FirewallApprovalAction::DenyAlways => {
                if let Some(ref info) = pending_info {
                    if info.is_guardrail_request {
                        update_flagged_categories(&config_manager, info, "block").await?;
                    } else if info.is_auto_router_request {
                        // Set auto_config.permission to Off permanently
                        update_auto_router_permission(
                            &config_manager,
                            &info.client_id,
                            lr_config::PermissionState::Off,
                        )
                        .await?;
                    } else if info.is_free_tier_fallback {
                        // Set free_tier_fallback to Off permanently
                        update_free_tier_fallback_config(
                            &config_manager,
                            &info.client_id,
                            lr_config::FreeTierFallback::Off,
                        )
                        .await?;
                    } else if info.is_secret_scan_request {
                        // Disable secret scanning for this client
                        config_manager
                            .update(|cfg| {
                                if let Some(client) =
                                    cfg.clients.iter_mut().find(|c| c.id == info.client_id)
                                {
                                    client.secret_scanning.action =
                                        Some(lr_config::SecretScanAction::Off);
                                }
                            })
                            .map_err(|e| e.to_string())?;
                        config_manager.save().await.map_err(|e| e.to_string())?;
                        tracing::info!(
                        "Disabled secret scanning for client {} (DenyAlways → set action to Off)",
                        info.client_id
                    );
                    } else if info.is_model_request {
                        // Update model permissions to Off
                        update_model_permission_for_deny_permanent(&config_manager, info).await?;
                    } else {
                        // Update MCP/skill tool permissions to Off
                        update_permission_for_deny_permanent(&config_manager, info).await?;
                    }
                } else {
                    tracing::warn!(
                        "DenyAlways requested but couldn't find pending info for request {}",
                        request_id
                    );
                }
            }
            FirewallApprovalAction::BlockCategories => {
                if let Some(ref info) = pending_info {
                    update_flagged_categories(&config_manager, info, "block").await?;
                }
            }
            FirewallApprovalAction::AllowCategories => {
                if let Some(ref info) = pending_info {
                    update_flagged_categories(&config_manager, info, "allow").await?;
                }
            }
            FirewallApprovalAction::Deny1Hour => {
                if let Some(ref info) = pending_info {
                    if info.is_guardrail_request {
                        // Add time-based guardrail denial (1 hour auto-deny)
                        state
                            .guardrail_denial_tracker
                            .add_1_hour_denial(&info.client_id);
                        tracing::info!(
                            "Added 1-hour guardrail denial for client {}",
                            info.client_id
                        );
                    }
                }
            }
            FirewallApprovalAction::DisableClient => {
                if let Some(ref info) = pending_info {
                    apply_client_enabled(
                        &info.client_id,
                        false,
                        &client_manager,
                        &config_manager,
                        &state.token_store,
                    )?;
                    config_manager.save().await.map_err(|e| e.to_string())?;
                    tracing::info!(
                        "Disabled client {} via guardrail DisableClient action",
                        info.client_id
                    );
                }
            }
            _ => {}
        }
        Ok::<(), String>(())
    }
    .await
    .err();

    if let Some(ref e) = phase1_err {
        tracing::error!(
            "Pre-submit config/tracker update failed: {} — proceeding with submit anyway",
            e
        );
    }

    // Phase 2: Submit the response to the firewall manager (unblocks the gateway).
    // Config/trackers are already updated, so the next request will see the new permissions.
    let submitted = state
        .mcp_gateway
        .firewall_manager
        .submit_response(&request_id, submit_action, edited_args_value)
        .map_err(|e| e.to_string());

    // Announced only now: listeners re-evaluate every pending request, and
    // this one is answered by the user, not by the permission it changed.
    if changes_settings {
        for event in ["strategies-changed", "clients-changed"] {
            if let Err(e) = app.emit(event, ()) {
                tracing::error!("Failed to emit {event} event: {e}");
            }
        }
    }
    submitted?;

    // Phase 3: Re-evaluate remaining pending approvals that might now be auto-resolvable
    reevaluate_pending_approvals(
        &app,
        &state.mcp_gateway.firewall_manager,
        &config_manager,
        &state.model_approval_tracker,
        &state.guardrail_approval_tracker,
        &state.guardrail_denial_tracker,
        &state.free_tier_approval_tracker,
        &state.auto_router_approval_tracker,
    );

    // Rebuild tray menu to remove the pending approval item
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::warn!("Failed to rebuild tray menu after firewall approval: {}", e);
    }

    // Trigger immediate tray icon update to remove the question mark overlay
    tray_graph_manager.notify_activity();

    Ok(())
}

/// The tool's own name: the gateway shows it as `slug__name`. A slug has no
/// underscore, the name may have any number.
fn own_tool_name(info: &lr_mcp::gateway::firewall::PendingApprovalInfo) -> &str {
    info.tool_name
        .split_once("__")
        .map_or(info.tool_name.as_str(), |(_, name)| name)
}

/// The skill a pending call of the skill tool is about. The call names it in
/// its arguments; the tool is the same for all skills.
fn requested_skill(info: &lr_mcp::gateway::firewall::PendingApprovalInfo) -> Option<String> {
    let arguments: serde_json::Value =
        serde_json::from_str(info.full_arguments.as_deref()?).ok()?;
    let name = arguments.get("name").or_else(|| arguments.get("skill"))?;
    Some(name.as_str()?.to_string())
}

/// Re-evaluate all pending firewall approval sessions after a permission change.
///
/// Every request is judged by the setting it was held for, as at the place
/// that held it.
///
/// Uses the unified `check_needs_approval` for clients found in config.
/// If a client is not found in config or the check returns `Ask`, the popup stays open.
pub(crate) fn reevaluate_pending_approvals(
    app: &AppHandle,
    firewall_manager: &lr_mcp::gateway::firewall::FirewallManager,
    config_manager: &ConfigManager,
    model_approval_tracker: &lr_server::state::ModelApprovalTracker,
    guardrail_approval_tracker: &lr_server::state::GuardrailApprovalTracker,
    guardrail_denial_tracker: &lr_server::state::GuardrailDenialTracker,
    free_tier_approval_tracker: &lr_server::state::FreeTierApprovalTracker,
    auto_router_approval_tracker: &lr_server::state::AutoRouterApprovalTracker,
) {
    use lr_mcp::gateway::access_control::{
        check_coding_agent_access, check_marketplace_install, check_needs_approval, AccessDecision,
        FirewallCheckContext, FirewallCheckResult,
    };
    use lr_mcp::gateway::firewall::{FirewallApprovalAction, InterceptCategory};

    let pending = firewall_manager.list_pending();
    if pending.is_empty() {
        return;
    }
    let config = config_manager.get();

    for info in &pending {
        // Only resolve if client is found in config
        let Some(client) = config.clients.iter().find(|c| c.id == info.client_id) else {
            continue;
        };

        // Secret-scan sessions (Ask popups and notify-only notifications) are
        // not derived from client permissions — no config change can resolve
        // them, and their "Secret Scan" server name is no MCP server.
        // Push Relay re-evaluates its own held events against push permissions
        if info.is_secret_scan_request
            || info.is_notify_only
            || info.is_push_event_request
            || lr_mcp::gateway::firewall::is_one_shot(&info.server_name)
        {
            continue;
        }

        let strategy = config
            .strategies
            .iter()
            .find(|s| s.id == client.strategy_id);
        let decided = |decision| match decision {
            AccessDecision::Allow => FirewallCheckResult::Allow,
            AccessDecision::Deny => FirewallCheckResult::Deny,
            AccessDecision::Ask => FirewallCheckResult::Ask,
        };

        // The decision, and the Monitor intercept that holds such requests
        // even when they are allowed
        let (result, category) = if info.is_auto_router_request {
            let Some(auto_config) = strategy.and_then(|s| s.auto_config.as_ref()) else {
                continue;
            };
            let result = check_needs_approval(&FirewallCheckContext::AutoRouter {
                permission: &auto_config.permission,
                has_time_based_approval: auto_router_approval_tracker
                    .has_valid_approval(&info.client_id),
            });
            (result, Some(InterceptCategory::Llm))
        } else if info.is_free_tier_fallback {
            let Some(strategy) = strategy else {
                continue;
            };
            let result = check_needs_approval(&FirewallCheckContext::FreeTierFallback {
                fallback_mode: &strategy.free_tier_fallback,
                has_time_based_approval: free_tier_approval_tracker
                    .has_valid_approval(&info.client_id),
            });
            (result, None)
        } else if info.is_guardrail_request {
            // Like the request pipeline: a client without rules of its own has
            // the global ones
            let actions = effective_guardrail_actions(client, &config);
            let result = check_needs_approval(&FirewallCheckContext::Guardrail {
                has_time_based_bypass: guardrail_approval_tracker.has_valid_bypass(&info.client_id),
                has_time_based_denial: guardrail_denial_tracker.has_valid_denial(&info.client_id),
                category_actions_empty: actions.is_empty()
                    || lr_server::routes::pipeline::guardrails_allow_everything(&actions),
            });
            (result, Some(InterceptCategory::Guardrails))
        } else if info.is_model_request {
            let Some(strategy) = strategy else {
                continue;
            };
            let result = check_needs_approval(&FirewallCheckContext::Model {
                permissions: &strategy.model_permissions,
                provider: &info.server_name,
                model_id: &info.tool_name,
                has_time_based_approval: model_approval_tracker.has_valid_approval(
                    &info.client_id,
                    &info.server_name,
                    &info.tool_name,
                ),
            });
            (result, Some(InterceptCategory::Llm))
        } else if let Some(item) = &info.mcp_item {
            // The Monitor never holds the reading of a resource or prompt
            let result = check_needs_approval(&FirewallCheckContext::McpItem {
                permissions: &client.mcp_permissions,
                server_id: &info.server_name,
                item,
                session_approved: false,
                session_denied: false,
            });
            (result, None)
        } else {
            // Tools. LocalRouter's own servers have permissions of their own
            match info.server_name.as_str() {
                "_coding_agents" => (
                    decided(check_coding_agent_access(&client.coding_agent_permission)),
                    Some(InterceptCategory::CodingAgent),
                ),
                "_marketplace" => {
                    let permission = &client.marketplace_permission;
                    // A search is only ever held by the Monitor
                    let search = info.tool_name == config.marketplace.search_tool_name;
                    let result = if search && permission.is_enabled() {
                        FirewallCheckResult::Allow
                    } else {
                        check_marketplace_install(permission, false)
                    };
                    (result, Some(InterceptCategory::Marketplace))
                }
                "_skills" => {
                    let Some(skill_name) = requested_skill(info) else {
                        continue;
                    };
                    let skill_source = app
                        .try_state::<Arc<lr_skills::SkillManager>>()
                        .and_then(|skills| skills.get(&skill_name))
                        .map(|skill| skill.source_path)
                        .unwrap_or_default();
                    let result = check_needs_approval(&FirewallCheckContext::SkillTool {
                        permissions: &client.skills_permissions,
                        skill_source: &skill_source,
                        skill_name: &skill_name,
                        tool_name: &info.tool_name,
                        session_approved: false,
                        session_denied: false,
                    });
                    (result, Some(InterceptCategory::Skill))
                }
                // No MCP server has such an id, so no permission is known
                own if own.starts_with('_') => continue,
                manager if config.password_manager(manager).is_some() => {
                    let tool = own_tool_name(info);
                    let reveals = crate::passwords::reveals(tool);
                    let permission = client
                        .mcp_permissions
                        .resolve_password_tool(manager, tool, reveals);
                    let result = match permission {
                        PermissionState::Allow => FirewallCheckResult::Allow,
                        PermissionState::Ask => FirewallCheckResult::Ask,
                        PermissionState::Off => FirewallCheckResult::Deny,
                    };
                    (result, Some(InterceptCategory::Mcp))
                }
                server_id => {
                    let result = check_needs_approval(&FirewallCheckContext::McpTool {
                        permissions: &client.mcp_permissions,
                        server_id,
                        original_tool_name: own_tool_name(info),
                        session_approved: false,
                        session_denied: false,
                    });
                    (result, Some(InterceptCategory::Mcp))
                }
            }
        };

        let auto_action = match result {
            // Keep the popup open while the Monitor holds such requests
            FirewallCheckResult::Allow
                if category.is_some_and(|category| {
                    firewall_manager.should_intercept(&info.client_id, category)
                }) =>
            {
                None
            }
            FirewallCheckResult::Allow => Some(FirewallApprovalAction::AllowOnce),
            FirewallCheckResult::Deny => Some(FirewallApprovalAction::Deny),
            FirewallCheckResult::Ask => None,
        };

        if let Some(action) = auto_action {
            tracing::info!(
                "Re-evaluation: auto-resolving pending firewall request {} ({}) → {:?}",
                info.request_id,
                info.tool_name,
                action
            );
            let _ = firewall_manager.submit_response(&info.request_id, action, None);
            crate::control::approvals::closed(
                app,
                crate::control::approvals::ApprovalKind::Firewall,
                &info.request_id,
            );
        }
    }
}

/// Set what happens to the categories a guardrail request was held for.
async fn update_flagged_categories(
    config_manager: &ConfigManager,
    info: &lr_mcp::gateway::firewall::PendingApprovalInfo,
    action: &str,
) -> Result<(), String> {
    let Some(details) = &info.guardrail_details else {
        return Ok(());
    };
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == info.client_id) {
                set_flagged_categories(client, details, action);
            }
        })
        .map_err(|e| e.to_string())?;
    config_manager.save().await.map_err(|e| e.to_string())?;
    tracing::info!(
        "Set flagged categories to '{action}' for client {}",
        info.client_id
    );
    Ok(())
}

/// Helper to update model permissions when AllowPermanent is selected for a model request
async fn update_model_permission_for_allow_permanent(
    config_manager: &ConfigManager,
    info: &lr_mcp::gateway::firewall::PendingApprovalInfo,
) -> Result<(), String> {
    use lr_config::PermissionState;

    tracing::info!(
        "Updating model permissions for AllowPermanent: client={}, provider={}, model={}",
        info.client_id,
        info.server_name, // provider
        info.tool_name    // model_id
    );

    // Find the client's strategy and update model_permissions there
    let strategy_id = {
        let cfg = config_manager.get();
        cfg.clients
            .iter()
            .find(|c| c.id == info.client_id)
            .map(|c| c.strategy_id.clone())
    };

    config_manager
        .update(|cfg| {
            if let Some(sid) = &strategy_id {
                if let Some(strategy) = cfg.strategies.iter_mut().find(|s| s.id == *sid) {
                    // For model requests: server_name = provider, tool_name = model_id
                    let model_key = format!("{}__{}", info.server_name, info.tool_name);
                    strategy
                        .model_permissions
                        .models
                        .insert(model_key.clone(), PermissionState::Allow);
                    tracing::info!("Set model permission to Allow on strategy: {}", model_key);
                } else {
                    tracing::warn!("Strategy {} not found for AllowPermanent model update", sid);
                }
            } else {
                tracing::warn!(
                    "Client {} not found for AllowPermanent model update",
                    info.client_id
                );
            }
        })
        .map_err(|e: lr_types::AppError| e.to_string())?;

    // Save config to disk
    config_manager
        .save()
        .await
        .map_err(|e: lr_types::AppError| e.to_string())?;

    Ok(())
}

/// Helper to update the free_tier_fallback setting on a client's strategy
async fn update_free_tier_fallback_config(
    config_manager: &ConfigManager,
    client_id: &str,
    fallback: lr_config::FreeTierFallback,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            // Find the client to get its strategy_id
            if let Some(client) = cfg.clients.iter().find(|c| c.id == client_id) {
                let strategy_id = client.strategy_id.clone();
                if let Some(strategy) = cfg.strategies.iter_mut().find(|s| s.id == strategy_id) {
                    strategy.free_tier_fallback = fallback.clone();
                    tracing::info!(
                        "Updated free_tier_fallback to {:?} for strategy {}",
                        fallback,
                        strategy_id
                    );
                }
            }
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    Ok(())
}

/// Helper to update auto-router permission on a client's strategy
async fn update_auto_router_permission(
    config_manager: &ConfigManager,
    client_id: &str,
    permission: lr_config::PermissionState,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter().find(|c| c.id == client_id) {
                let strategy_id = client.strategy_id.clone();
                if let Some(strategy) = cfg.strategies.iter_mut().find(|s| s.id == strategy_id) {
                    if let Some(ref mut auto_config) = strategy.auto_config {
                        auto_config.permission = permission.clone();
                        tracing::info!(
                            "Updated auto_config.permission to {:?} for strategy {}",
                            permission,
                            strategy_id
                        );
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    Ok(())
}

/// Apply a permanent permission update to a client for an MCP/skill tool.
///
/// A resource or prompt is set as such. Otherwise dispatches based on virtual server ID:
/// - `_skills`: extracts skill name from arguments, updates `skills_permissions.tools`
/// - `_marketplace`: updates `marketplace_permission` directly
/// - `_coding_agents`: updates `coding_agent_permission` directly
/// - other: treats as MCP tool, updates `mcp_permissions.tools`
fn apply_tool_permission_to_client(
    client: &mut lr_config::Client,
    info: &lr_mcp::gateway::firewall::PendingApprovalInfo,
    permission: PermissionState,
) {
    if let Some(item) = &info.mcp_item {
        tracing::info!(
            "Set permission to {:?}: {:?} of {}",
            permission,
            item,
            info.server_name
        );
        item.set_permission(&mut client.mcp_permissions, &info.server_name, permission);
    } else if info.server_name == "_skills" {
        if let Some(skill_name) = requested_skill(info) {
            let key = format!("{}__{}", skill_name, info.tool_name);
            client
                .skills_permissions
                .tools
                .insert(key, permission.clone());
            tracing::info!(
                "Set skill tool permission to {:?}: skill={}, tool={}",
                permission,
                skill_name,
                info.tool_name
            );
        } else {
            tracing::warn!(
                "Could not extract skill name from arguments: tool={}, args={:?}",
                info.tool_name,
                info.full_arguments
            );
        }
    } else if info.server_name == "_marketplace" {
        // Marketplace uses a single PermissionState field, not per-tool
        client.marketplace_permission = permission.clone();
        tracing::info!(
            "Set marketplace permission to {:?} for client {}",
            permission,
            info.client_id
        );
    } else if info.server_name == "_coding_agents" {
        // Coding agents uses a single PermissionState field, not per-tool
        client.coding_agent_permission = permission.clone();
        tracing::info!(
            "Set coding agent permission to {:?} for client {}",
            permission,
            info.client_id
        );
    } else {
        // MCP tool — info.server_name is the server UUID,
        // info.tool_name is the namespaced name (slug__original_name).
        // Permission key must be UUID__original_name to match resolve_tool() and UI.
        let key = format!("{}__{}", info.server_name, own_tool_name(info));
        client
            .mcp_permissions
            .tools
            .insert(key.clone(), permission.clone());
        tracing::info!("Set MCP tool permission to {:?}: {}", permission, key);
    }
}

/// Helper to update client permissions when AllowPermanent is selected for MCP/skill tools
async fn update_permission_for_allow_permanent(
    config_manager: &ConfigManager,
    info: &lr_mcp::gateway::firewall::PendingApprovalInfo,
) -> Result<(), String> {
    tracing::info!(
        "Updating permissions for AllowPermanent: client={}, tool={}, server={}",
        info.client_id,
        info.tool_name,
        info.server_name
    );

    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == info.client_id) {
                apply_tool_permission_to_client(client, info, PermissionState::Allow);
            } else {
                tracing::warn!(
                    "Client {} not found for AllowPermanent update",
                    info.client_id
                );
            }
        })
        .map_err(|e: lr_types::AppError| e.to_string())?;

    // Save config to disk
    config_manager
        .save()
        .await
        .map_err(|e: lr_types::AppError| e.to_string())?;

    Ok(())
}

/// Helper to update model permissions when DenyAlways is selected for a model request
async fn update_model_permission_for_deny_permanent(
    config_manager: &ConfigManager,
    info: &lr_mcp::gateway::firewall::PendingApprovalInfo,
) -> Result<(), String> {
    use lr_config::PermissionState;

    tracing::info!(
        "Updating model permissions for DenyAlways: client={}, provider={}, model={}",
        info.client_id,
        info.server_name, // provider
        info.tool_name    // model_id
    );

    // Find the client's strategy and update model_permissions there
    let strategy_id = {
        let cfg = config_manager.get();
        cfg.clients
            .iter()
            .find(|c| c.id == info.client_id)
            .map(|c| c.strategy_id.clone())
    };

    config_manager
        .update(|cfg| {
            if let Some(sid) = &strategy_id {
                if let Some(strategy) = cfg.strategies.iter_mut().find(|s| s.id == *sid) {
                    let model_key = format!("{}__{}", info.server_name, info.tool_name);
                    strategy
                        .model_permissions
                        .models
                        .insert(model_key.clone(), PermissionState::Off);
                    tracing::info!("Set model permission to Off on strategy: {}", model_key);
                } else {
                    tracing::warn!("Strategy {} not found for DenyAlways model update", sid);
                }
            } else {
                tracing::warn!(
                    "Client {} not found for DenyAlways model update",
                    info.client_id
                );
            }
        })
        .map_err(|e: lr_types::AppError| e.to_string())?;

    // Save config to disk
    config_manager
        .save()
        .await
        .map_err(|e: lr_types::AppError| e.to_string())?;

    Ok(())
}

/// Helper to update client permissions when DenyAlways is selected for MCP/skill tools
async fn update_permission_for_deny_permanent(
    config_manager: &ConfigManager,
    info: &lr_mcp::gateway::firewall::PendingApprovalInfo,
) -> Result<(), String> {
    tracing::info!(
        "Updating permissions for DenyAlways: client={}, tool={}, server={}",
        info.client_id,
        info.tool_name,
        info.server_name
    );

    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == info.client_id) {
                apply_tool_permission_to_client(client, info, PermissionState::Off);
            } else {
                tracing::warn!("Client {} not found for DenyAlways update", info.client_id);
            }
        })
        .map_err(|e: lr_types::AppError| e.to_string())?;

    // Save config to disk
    config_manager
        .save()
        .await
        .map_err(|e: lr_types::AppError| e.to_string())?;

    Ok(())
}

/// Get details for a specific pending firewall approval request
#[command]
pub async fn get_firewall_approval_details(
    request_id: String,
    state: State<'_, Arc<lr_server::state::AppState>>,
    config_manager: State<'_, ConfigManager>,
) -> Result<Option<lr_mcp::gateway::firewall::PendingApprovalInfo>, String> {
    let pending = state.mcp_gateway.firewall_manager.list_pending();
    let found = pending.into_iter().find(|p| p.request_id == request_id);
    Ok(found.map(|mut info| {
        let config = config_manager.get();
        let manager = config.password_manager(&info.server_name);
        info.server_label = manager.map(|manager| manager.name.clone());
        info
    }))
}

/// Reveal the unmasked secret behind one finding of a pending secret-scan
/// popup, in response to an explicit click on that finding's reveal button.
///
/// The plaintext exists only in the in-memory approval session — it is never
/// serialized into the approval details the popup loads, the monitor events,
/// or the logs — so this command is the sole path from that session to the UI,
/// and it stops working the moment the popup is answered or dismissed.
#[command]
pub async fn reveal_secret_scan_match(
    request_id: String,
    finding_index: usize,
    state: State<'_, Arc<lr_server::state::AppState>>,
) -> Result<String, String> {
    state
        .mcp_gateway
        .firewall_manager
        .reveal_secret_match(&request_id, finding_index)
        .ok_or_else(|| "This secret is no longer available".to_string())
}

/// Display-only JWT data. The signature and original token never enter this response.
#[derive(serde::Serialize)]
pub struct DecodedSecretJwt {
    pub header: serde_json::Value,
    pub payload: serde_json::Value,
}

fn decode_jwt_display(token: &str) -> Result<DecodedSecretJwt, String> {
    use base64::Engine;
    let parts = token.split('.').collect::<Vec<_>>();
    if parts.len() != 3 {
        return Err("Could not decode JWT header and payload".into());
    }
    let decode = |part: &str| -> Result<serde_json::Value, String> {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(part.trim_end_matches('='))
            .map_err(|_| "Could not decode JWT header and payload".to_string())?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| "Could not decode JWT header and payload".to_string())?;
        if !value.is_object() {
            return Err("Could not decode JWT header and payload".into());
        }
        Ok(value)
    };
    Ok(DecodedSecretJwt {
        header: decode(parts[0])?,
        payload: decode(parts[1])?,
    })
}

/// Open decoded JWT data independently of revealing its signed token.
#[command]
pub async fn decode_secret_scan_jwt(
    request_id: String,
    finding_index: usize,
    state: State<'_, Arc<lr_server::state::AppState>>,
) -> Result<DecodedSecretJwt, String> {
    let (_, finding) = state
        .mcp_gateway
        .firewall_manager
        .secret_finding_at(&request_id, finding_index)
        .ok_or_else(|| "This secret is no longer available".to_string())?;
    if finding.rule_id != "jwt-token" {
        return Err("This finding is not a JWT".into());
    }
    decode_jwt_display(&finding.raw_text)
}

/// Permanently stop flagging one specific value for the client that sent it.
///
/// The secret is read from the live approval session, hashed, and only the
/// salted digest is written to config — the value itself never lands on disk.
/// Because the digest is salted per client, the same value stays flagged for
/// every other client.
#[command]
pub async fn ignore_secret_permanently(
    request_id: String,
    finding_index: usize,
    state: State<'_, Arc<lr_server::state::AppState>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    store_secret_policy(
        request_id,
        finding_index,
        false,
        &state,
        &config_manager,
        &app,
    )
    .await
}

/// Remember a salted digest of this specific value and redact it for this client.
#[command]
pub async fn redact_secret_permanently(
    request_id: String,
    finding_index: usize,
    state: State<'_, Arc<lr_server::state::AppState>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    store_secret_policy(
        request_id,
        finding_index,
        true,
        &state,
        &config_manager,
        &app,
    )
    .await
}

async fn store_secret_policy(
    request_id: String,
    finding_index: usize,
    redact: bool,
    state: &lr_server::state::AppState,
    config_manager: &ConfigManager,
    app: &AppHandle,
) -> Result<(), String> {
    let (client_id, finding) = state
        .mcp_gateway
        .firewall_manager
        .secret_finding_at(&request_id, finding_index)
        .ok_or_else(|| "This secret is no longer available".to_string())?;

    let value = zeroize::Zeroizing::new(finding.raw_text.clone());
    let decision = lr_server::secret_policies::remember(
        config_manager,
        &state.secret_dismissal_cache,
        &client_id,
        lr_server::secret_policies::RememberedValue::new(
            finding.raw_text,
            finding.rule_id,
            finding.rule_description,
            finding.matched_text,
        ),
        redact,
    )
    .await?;
    if redact {
        // The decision is saved and applies either way.
        if let Err(error) = lr_server::secret_policies::add_known(state, decision, value).await {
            tracing::warn!("A marked secret is only recognised by the rules: {error}");
        }
    }
    lr_server::secret_policies::forget_removed_decisions(state).await;
    let _ = app.emit("clients-changed", ());
    let _ = app.emit("secret-store-changed", ());
    Ok(())
}

/// List the secrets permanently ignored for a client (digests, never values).
#[command]
pub async fn list_client_dismissed_secrets(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<Vec<lr_config::DismissedSecret>, String> {
    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;
    Ok(client.secret_scanning.dismissed_secrets.clone())
}

/// Remove one dismissed-secret exception, or all of them when `entry_id` is
/// None. The value starts being flagged again on the next request.
#[command]
pub async fn remove_client_dismissed_secret(
    client_id: String,
    entry_id: Option<String>,
    state: State<'_, Arc<lr_server::state::AppState>>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                found = true;
                match &entry_id {
                    Some(id) => client
                        .secret_scanning
                        .dismissed_secrets
                        .retain(|d| &d.id != id),
                    None => client.secret_scanning.dismissed_secrets.clear(),
                }
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }
    config_manager.save().await.map_err(|e| e.to_string())?;
    state.secret_dismissal_cache.invalidate(&client_id);
    state
        .secret_dismissal_cache
        .invalidate(&format!("redact:{client_id}"));
    lr_server::secret_policies::forget_removed_decisions(&state).await;
    let _ = app.emit("secret-store-changed", ());
    let _ = app.emit("clients-changed", ());
    Ok(())
}

/// Dismiss a notify-only firewall notification popup.
///
/// Removes the pending session without submitting an approval response —
/// notify-only sessions have no waiting request. Idempotent: dismissing an
/// already-removed or expired session is not an error.
#[command]
pub async fn dismiss_firewall_notification(
    app: AppHandle,
    request_id: String,
    state: State<'_, Arc<lr_server::state::AppState>>,
) -> Result<(), String> {
    if state
        .mcp_gateway
        .firewall_manager
        .cancel_request(&request_id)
        .is_ok()
    {
        tracing::info!("Dismissed firewall notification {}", request_id);
    }
    crate::control::approvals::closed(
        &app,
        crate::control::approvals::ApprovalKind::Firewall,
        &request_id,
    );
    if let Err(e) = crate::control::tray::rebuild_tray_menu(&app) {
        tracing::warn!("Failed to rebuild tray menu after dismiss: {}", e);
    }
    Ok(())
}

/// Get full arguments for a pending firewall approval request (for edit mode)
#[command]
pub async fn get_firewall_full_arguments(
    request_id: String,
    state: State<'_, Arc<lr_server::state::AppState>>,
) -> Result<Option<String>, String> {
    let pending = state.mcp_gateway.firewall_manager.list_pending();
    Ok(pending
        .into_iter()
        .find(|p| p.request_id == request_id)
        .and_then(|p| p.full_arguments))
}

// ============================================================================
// Unified Permission Commands
// ============================================================================

/// Permission level for MCP permissions
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum McpPermissionLevel {
    Global,
    Server,
    Tool,
    Resource,
    Prompt,
}

/// Permission level for Skills permissions
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkillsPermissionLevel {
    Global,
    /// A configured skill source path
    Source,
    Skill,
    Tool,
}

/// Permission level for Model permissions
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelPermissionLevel {
    Global,
    Provider,
    Model,
}

/// Set MCP permission for a client
///
/// # Arguments
/// * `client_id` - The client ID
/// * `level` - Permission level: global, server, tool, resource, prompt
/// * `key` - The key for the permission (e.g., server_id, tool_name)
/// * `state` - The permission state to set
/// * `clear` - If true, removes the override (inherits from parent). If false/None, sets the state.
#[command]
pub async fn set_client_mcp_permission(
    client_id: String,
    level: McpPermissionLevel,
    key: Option<String>,
    state: PermissionState,
    clear: Option<bool>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Setting MCP permission for client {}: level={:?}, key={:?}, state={:?}, clear={:?}",
        client_id,
        level,
        key,
        state,
        clear
    );

    let should_clear = clear.unwrap_or(false);

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                match level {
                    McpPermissionLevel::Global => {
                        client.mcp_permissions.global = state.clone();
                    }
                    McpPermissionLevel::Server => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                client.mcp_permissions.servers.remove(&k);
                            } else {
                                client.mcp_permissions.servers.insert(k, state.clone());
                            }
                        }
                    }
                    McpPermissionLevel::Tool => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                client.mcp_permissions.tools.remove(&k);
                            } else {
                                client.mcp_permissions.tools.insert(k, state.clone());
                            }
                        }
                    }
                    McpPermissionLevel::Resource => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                client.mcp_permissions.resources.remove(&k);
                            } else {
                                client.mcp_permissions.resources.insert(k, state.clone());
                            }
                        }
                    }
                    McpPermissionLevel::Prompt => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                client.mcp_permissions.prompts.remove(&k);
                            } else {
                                client.mcp_permissions.prompts.insert(k, state.clone());
                            }
                        }
                    }
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Read the desktop-owned grant for the built-in LocalRouter Admin server.
#[command]
pub async fn get_client_admin_mcp_access(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<lr_config::AdminMcpAccess, String> {
    config_manager
        .get()
        .clients
        .into_iter()
        .find(|client| client.id == client_id)
        .map(|client| client.security.admin_mcp)
        .ok_or_else(|| "Client not found".into())
}

/// Set the desktop-owned grant for the built-in LocalRouter Admin server.
#[command]
pub async fn set_client_admin_mcp_access(
    client_id: String,
    access: lr_config::AdminMcpAccess,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<lr_config::AdminMcpAccess, String> {
    config_manager
        .try_update(|config| {
            let client = config
                .clients
                .iter_mut()
                .find(|client| client.id == client_id)
                .ok_or_else(|| lr_types::AppError::Config("Client not found".into()))?;
            client.security.admin_mcp = access.clone();
            Ok(())
        })
        .map_err(|error| error.to_string())?;
    config_manager
        .save()
        .await
        .map_err(|error| error.to_string())?;
    if !access.intercept {
        if let Some(state) = app.try_state::<Arc<lr_server::state::AppState>>() {
            state
                .mcp_gateway
                .firewall_manager
                .clear_client_intercept(&client_id);
            let _ = app.emit(super::commands_monitor::INTERCEPT_CHANGED, ());
        }
    }
    let _ = app.emit("clients-changed", ());
    Ok(access)
}

/// Set Skills permission for a client
///
/// # Arguments
/// * `client_id` - The client ID
/// * `level` - Permission level: global, source, skill, tool
/// * `key` - The key for the permission (source path, skill_name, or skill_name__tool_name)
/// * `state` - The permission state to set
/// * `clear` - If true, removes the override (inherits from parent). If false/None, sets the state.
#[command]
pub async fn set_client_skills_permission(
    client_id: String,
    level: SkillsPermissionLevel,
    key: Option<String>,
    state: PermissionState,
    clear: Option<bool>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Setting Skills permission for client {}: level={:?}, key={:?}, state={:?}, clear={:?}",
        client_id,
        level,
        key,
        state,
        clear
    );

    let should_clear = clear.unwrap_or(false);

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                match level {
                    SkillsPermissionLevel::Global => {
                        client.skills_permissions.global = state.clone();
                    }
                    SkillsPermissionLevel::Source => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                client.skills_permissions.sources.remove(&k);
                            } else {
                                client.skills_permissions.sources.insert(k, state.clone());
                            }
                        }
                    }
                    SkillsPermissionLevel::Skill => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                client.skills_permissions.skills.remove(&k);
                            } else {
                                client.skills_permissions.skills.insert(k, state.clone());
                            }
                        }
                    }
                    SkillsPermissionLevel::Tool => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                client.skills_permissions.tools.remove(&k);
                            } else {
                                client.skills_permissions.tools.insert(k, state.clone());
                            }
                        }
                    }
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Set Model permission for a client's strategy
///
/// Model permissions now live on the strategy, not the client.
/// This command finds the client's strategy and updates it.
///
/// # Arguments
/// * `client_id` - The client ID (used to find the owning strategy)
/// * `level` - Permission level: global, provider, model
/// * `key` - The key for the permission (e.g., provider_name, model_id)
/// * `state` - The permission state to set
/// * `clear` - If true, removes the override (inherits from parent). If false/None, sets the state.
#[command]
pub async fn set_client_model_permission(
    client_id: String,
    level: ModelPermissionLevel,
    key: Option<String>,
    state: PermissionState,
    clear: Option<bool>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Setting Model permission for client {}'s strategy: level={:?}, key={:?}, state={:?}, clear={:?}",
        client_id,
        level,
        key,
        state,
        clear
    );

    let should_clear = clear.unwrap_or(false);

    // Find the client's strategy_id
    let strategy_id = {
        let config = config_manager.get();
        config
            .clients
            .iter()
            .find(|c| c.id == client_id)
            .map(|c| c.strategy_id.clone())
            .ok_or_else(|| format!("Client not found: {}", client_id))?
    };

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(strategy) = cfg.strategies.iter_mut().find(|s| s.id == strategy_id) {
                match level {
                    ModelPermissionLevel::Global => {
                        strategy.model_permissions.global = state.clone();
                    }
                    ModelPermissionLevel::Provider => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                strategy.model_permissions.providers.remove(&k);
                            } else {
                                strategy
                                    .model_permissions
                                    .providers
                                    .insert(k, state.clone());
                            }
                        }
                    }
                    ModelPermissionLevel::Model => {
                        if let Some(k) = key.clone() {
                            if should_clear {
                                strategy.model_permissions.models.remove(&k);
                            } else {
                                strategy.model_permissions.models.insert(k, state.clone());
                            }
                        }
                    }
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Strategy not found for client: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    Ok(())
}

/// Clear child MCP permissions for a client
/// If server_id is provided, only clears children of that server (tools, resources, prompts)
/// If server_id is None, clears all children (servers, tools, resources, prompts).
/// Access to a password manager does not follow from that to all servers, so it stays.
#[command]
pub async fn clear_client_mcp_child_permissions(
    client_id: String,
    server_id: Option<String>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Clearing MCP child permissions for client {}, server_id: {:?}",
        client_id,
        server_id
    );

    let mut found = false;
    config_manager
        .update(|cfg| {
            let managers: std::collections::HashSet<_> = cfg
                .password_managers
                .iter()
                .map(|m| m.id.as_str())
                .collect();
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                if let Some(ref sid) = server_id {
                    // Only clear children of the specific server
                    let prefix = format!("{sid}__");
                    client
                        .mcp_permissions
                        .tools
                        .retain(|k, _| !k.starts_with(&prefix));
                    client
                        .mcp_permissions
                        .resources
                        .retain(|k, _| !k.starts_with(&prefix));
                    client
                        .mcp_permissions
                        .prompts
                        .retain(|k, _| !k.starts_with(&prefix));
                } else {
                    // Clear all children
                    let of_manager = |key: &str| {
                        managers.contains(key.split_once("__").map_or(key, |(id, _)| id))
                    };
                    client.mcp_permissions.servers.retain(|k, _| of_manager(k));
                    client.mcp_permissions.tools.retain(|k, _| of_manager(k));
                    client.mcp_permissions.resources.clear();
                    client.mcp_permissions.prompts.clear();
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Remove the overrides below one node of a client's skills permission tree.
///
/// With `skill_name`, clears that skill's tool overrides. Otherwise, with
/// `source_skills` (the skills loaded from a source), clears those skills and
/// their tools. With neither, clears every source, skill and tool override.
fn clear_skills_child_permissions(
    perms: &mut lr_config::SkillsPermissions,
    skill_name: Option<&str>,
    source_skills: Option<&[String]>,
) {
    let clear_skill_tools = |perms: &mut lr_config::SkillsPermissions, skill: &str| {
        let prefix = format!("{skill}__");
        perms.tools.retain(|k, _| !k.starts_with(&prefix));
    };
    match (skill_name, source_skills) {
        (Some(skill), _) => clear_skill_tools(perms, skill),
        (None, Some(skills)) => {
            for skill in skills {
                perms.skills.remove(skill);
                clear_skill_tools(perms, skill);
            }
        }
        (None, None) => {
            perms.sources.clear();
            perms.skills.clear();
            perms.tools.clear();
        }
    }
}

/// Clear child Skills permissions for a client
/// If skill_name is provided, only clears children of that skill (tools)
/// If source_path is provided, clears the skills of that source and their tools
/// If neither is provided, clears all children (sources, skills, tools)
#[command]
pub async fn clear_client_skills_child_permissions(
    client_id: String,
    skill_name: Option<String>,
    source_path: Option<String>,
    config_manager: State<'_, ConfigManager>,
    skill_manager: State<'_, Arc<lr_skills::SkillManager>>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Clearing Skills child permissions for client {}, skill_name: {:?}, source_path: {:?}",
        client_id,
        skill_name,
        source_path
    );

    let source_skills: Vec<String> = match (&skill_name, &source_path) {
        (None, Some(source)) => skill_manager
            .list()
            .into_iter()
            .filter(|s| &s.source_path == source)
            .map(|s| s.name)
            .collect(),
        _ => Vec::new(),
    };

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                clear_skills_child_permissions(
                    &mut client.skills_permissions,
                    skill_name.as_deref(),
                    source_path.as_deref().map(|_| source_skills.as_slice()),
                );
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Clear child Model permissions for a client's strategy
/// If provider is provided, only clears children of that provider (models)
/// If provider is None, clears all children (providers, models)
#[command]
pub async fn clear_client_model_child_permissions(
    client_id: String,
    provider: Option<String>,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Clearing Model child permissions for client {}'s strategy, provider: {:?}",
        client_id,
        provider
    );

    // Find the client's strategy_id
    let strategy_id = {
        let config = config_manager.get();
        config
            .clients
            .iter()
            .find(|c| c.id == client_id)
            .map(|c| c.strategy_id.clone())
            .ok_or_else(|| format!("Client not found: {}", client_id))?
    };

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(strategy) = cfg.strategies.iter_mut().find(|s| s.id == strategy_id) {
                if let Some(ref prov) = provider {
                    // Only clear children of the specific provider
                    let prefix = format!("{prov}__");
                    strategy
                        .model_permissions
                        .models
                        .retain(|k, _| !k.starts_with(&prefix));
                } else {
                    // Clear all children
                    strategy.model_permissions.providers.clear();
                    strategy.model_permissions.models.clear();
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Strategy not found for client: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }
    if let Err(e) = app.emit("strategies-changed", ()) {
        tracing::error!("Failed to emit strategies-changed event: {}", e);
    }

    Ok(())
}

/// Set Marketplace permission for a client
///
/// # Arguments
/// * `client_id` - The client ID
/// * `state` - The permission state to set
#[command]
pub async fn set_client_marketplace_permission(
    client_id: String,
    state: PermissionState,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Setting Marketplace permission for client {}: state={:?}",
        client_id,
        state
    );

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.marketplace_permission = state.clone();
                // Also update the old marketplace_enabled field for compatibility
                client.marketplace_enabled = state.is_enabled();
                // If enabling marketplace, also enable global marketplace
                if state.is_enabled() {
                    cfg.marketplace.mcp_enabled = true;
                    cfg.marketplace.skills_enabled = true;
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

// ============================================================================
// Client Template & Mode Commands
// ============================================================================

/// Set the client's LLM access mode (off, gateway, proxy_inspect, proxy_rewrite)
#[command]
pub async fn set_client_llm_mode(
    client_id: String,
    mode: LlmMode,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!("Setting client {} LLM mode to: {:?}", client_id, mode);
    apply_client_mode_change(
        &client_id,
        |c| c.llm_mode = mode,
        config_manager,
        client_manager,
        provider_registry,
        app,
    )
    .await
}

/// Set the client's MCP access mode (off, gateway, via_llm)
#[command]
pub async fn set_client_mcp_mode(
    client_id: String,
    mode: McpMode,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!("Setting client {} MCP mode to: {:?}", client_id, mode);
    apply_client_mode_change(
        &client_id,
        |c| c.mcp_mode = mode,
        config_manager,
        client_manager,
        provider_registry,
        app,
    )
    .await
}

/// Shared implementation for the two mode-setter commands: mutate the client,
/// persist, notify the UI, and resync any external app config to the new mode.
async fn apply_client_mode_change(
    client_id: &str,
    mutate: impl FnOnce(&mut lr_config::Client),
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<(), String> {
    let mut found = false;
    let mut mutate = Some(mutate);
    // Switching an existing client into reverse-proxy mode needs a binding, or
    // config validation rejects the change. Resolve the template's defaults up
    // front so picking the mode in the UI just works, the same way creating a
    // client with it does. (Computed here because the update closure can't
    // borrow the config manager it is mutating.)
    let fallback_binding = {
        let cfg = config_manager.get();
        cfg.clients
            .iter()
            .find(|c| c.id == client_id)
            .filter(|c| c.reverse_proxy.is_none())
            .and_then(|c| c.template_id.as_deref())
            .and_then(|tid| default_reverse_binding(tid, &config_manager))
    };

    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                let was_wrapper = client.llm_reverse_proxy_enabled();
                if let Some(f) = mutate.take() {
                    f(client);
                }
                if client.llm_reverse_proxy_enabled() && !was_wrapper {
                    if let Some(binding) = &mut client.reverse_proxy {
                        binding.paused = false;
                    }
                }
                if client.llm_mode == LlmMode::ReverseProxy && client.reverse_proxy.is_none() {
                    client.reverse_proxy = fallback_binding.clone();
                }
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    // Resync external config to match the new mode
    if let Err(e) = sync_client_config_inner(
        client_id,
        config_manager.inner(),
        client_manager.inner(),
        provider_registry.inner(),
    )
    .await
    {
        tracing::warn!(
            "Failed to resync config after mode change for {}: {}",
            client_id,
            e
        );
    }

    Ok(())
}

/// HTTPS inspection-proxy connection details for a client, for the setup UI.
#[derive(Serialize)]
pub struct ProxySetupInfo {
    /// Whether the proxy listener is currently running.
    pub running: bool,
    /// `HTTPS_PROXY` URL with embedded Basic auth (None if not running).
    pub proxy_url: Option<String>,
    /// Path to the root CA the client must trust.
    pub ca_cert_path: String,
    /// What to assign to `ca_env_var`: the combined CA bundle (OS roots plus
    /// ours) for variables that replace the trust store, such as
    /// `SSL_CERT_FILE`; otherwise `ca_cert_path`.
    pub ca_env_path: String,
    /// The env var this client's tool reads for a custom root CA
    /// (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, …). `None` for tools that have
    /// no such variable and validate against the OS trust store instead — do
    /// not build a shell assignment out of this.
    pub ca_env_var: Option<String>,
    /// One-off terminal command to launch the tool through the proxy
    /// (template-specific; None if the proxy isn't running or the tool has no
    /// launch-time configuration).
    pub oneoff_command: Option<String>,
    /// Config-file fragment for permanent setup, in that file's own format
    /// (JSON, dotenv lines, YAML, or a generated plugin source).
    pub settings_json: Option<String>,
    /// Display path of the file automatic/permanent setup writes
    /// (None for templates without automatic setup).
    pub settings_file: Option<String>,
    /// Whether LocalRouter can write that file itself for this template.
    pub supports_auto: bool,
    /// Whether LocalRouter can remove the configuration it wrote.
    pub supports_undo: bool,
    /// The root CA must also be trusted in the OS store (tools whose TLS stack
    /// exposes no CA setting).
    pub requires_system_ca: bool,
    /// Caveats the user should read before applying this setup.
    pub notes: Vec<String>,
    /// What to do for the change to take effect.
    pub restart_hint: Option<String>,
}

/// Return the proxy setup instructions for a client: connection details plus
/// the template-specific plan (launch command, config fragment, caveats).
#[command]
pub async fn get_client_proxy_setup(
    client_id: String,
    app: AppHandle,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
) -> Result<ProxySetupInfo, String> {
    use crate::launcher::proxy_setup;

    let secret = client_manager
        .get_secret(&client_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Client secret not found".to_string())?;
    let template_id = config_manager
        .get()
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .and_then(|c| c.template_id.clone());

    match app.try_state::<Arc<crate::launcher::proxy::ProxyService>>() {
        Some(proxy) => {
            let ca_cert_path = proxy.ca_cert_path().display().to_string();
            let proxy_url = proxy.client_proxy_url(&client_id, &secret);
            let plan =
                proxy_setup::plan_for(template_id.as_deref(), proxy_url.as_deref(), &ca_cert_path);
            // The instructions may reference the combined CA bundle by path,
            // so materialize it before rendering them — otherwise someone
            // following the manual steps would point the tool at a file that
            // does not exist yet. Cheap once it's been built; a failure here
            // only means the instructions render without the bundle in place.
            if plan.ca_bundle.is_some() {
                if let Err(e) = crate::launcher::ca_bundle::ensure_combined_bundle(
                    std::path::Path::new(&ca_cert_path),
                ) {
                    tracing::warn!("Could not prepare the combined CA bundle: {e}");
                }
            }
            Ok(ProxySetupInfo {
                running: proxy.is_running(),
                proxy_url,
                ca_env_path: plan
                    .ca_env_value
                    .clone()
                    .unwrap_or_else(|| ca_cert_path.clone()),
                ca_cert_path,
                ca_env_var: plan.ca_env_var.map(|v| v.to_string()),
                oneoff_command: plan.oneoff_command.clone(),
                settings_json: plan.fragment.clone(),
                settings_file: plan.file.as_ref().map(|p| p.display().to_string()),
                supports_auto: plan.supports_auto(),
                supports_undo: plan.supports_undo(),
                requires_system_ca: plan.requires_system_ca,
                notes: plan.notes.clone(),
                restart_hint: plan.restart_hint.clone(),
            })
        }
        None => Ok(ProxySetupInfo {
            running: false,
            proxy_url: None,
            ca_cert_path: String::new(),
            ca_env_path: String::new(),
            ca_env_var: Some("SSL_CERT_FILE".to_string()),
            oneoff_command: None,
            settings_json: None,
            settings_file: None,
            supports_auto: false,
            supports_undo: false,
            requires_system_ca: false,
            notes: vec![],
            restart_hint: None,
        }),
    }
}

/// Auto-configure a client's tool for the inspection proxy by writing its
/// settings file. Supports Claude Code (`~/.claude/settings.json`) and
/// Codex (`~/.codex/.env`).
#[command]
pub async fn configure_client_proxy(
    client_id: String,
    app: AppHandle,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    config_manager: State<'_, ConfigManager>,
) -> Result<LaunchResult, String> {
    use crate::launcher::{proxy_setup, proxy_sync};

    let clients = config_manager.get().clients;
    let template_id = clients
        .iter()
        .find(|c| c.id == client_id)
        .and_then(|c| c.template_id.clone());

    let secret = client_manager
        .get_secret(&client_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Client secret not found".to_string())?;

    let proxy = app
        .try_state::<Arc<crate::launcher::proxy::ProxyService>>()
        .ok_or_else(|| "Proxy is not available".to_string())?;
    let ca_cert_path = proxy.ca_cert_path().display().to_string();
    let proxy_url = proxy
        .client_proxy_url(&client_id, &secret)
        .ok_or_else(|| "Proxy is not running".to_string())?;

    let plan = proxy_setup::plan_for(template_id.as_deref(), Some(&proxy_url), &ca_cert_path);
    // A plan that points SSL_CERT_FILE-style variables at the combined bundle
    // needs it on disk before the config names it. Doing this here (rather
    // than in the plan) keeps plan building pure.
    if plan.ca_bundle.is_some() {
        crate::launcher::ca_bundle::ensure_combined_bundle(std::path::Path::new(&ca_cert_path))?;
    }
    proxy_sync::configure(
        &proxy_sync::Places::default(),
        &plan,
        &clients,
        &ca_cert_path,
        &client_id,
        template_id.as_deref().unwrap_or_default(),
        &proxy_url,
    )
}

/// Remove the proxy configuration LocalRouter wrote for a client's tool.
#[command]
pub async fn unconfigure_client_proxy(
    client_id: String,
    app: AppHandle,
    config_manager: State<'_, ConfigManager>,
) -> Result<LaunchResult, String> {
    use crate::launcher::{proxy_setup, proxy_sync};

    let clients = config_manager.get().clients;
    let template_id = clients
        .iter()
        .find(|c| c.id == client_id)
        .and_then(|c| c.template_id.clone());

    // Without the proxy its CA is still at the usual place, and has to be
    // known to tell our setting from the user's.
    let ca_cert_path = match app.try_state::<Arc<crate::launcher::proxy::ProxyService>>() {
        Some(proxy) => proxy.ca_cert_path(),
        None => crate::launcher::proxy::default_ca_cert_path().map_err(|e| e.to_string())?,
    };
    let ca_cert_path = ca_cert_path.display().to_string();

    // Undo does not need a running proxy — the config may well be why the
    // user's tool is broken.
    let plan = proxy_setup::plan_for(template_id.as_deref(), None, &ca_cert_path);
    proxy_sync::unconfigure(
        &proxy_sync::Places::default(),
        &plan,
        &clients,
        &ca_cert_path,
    )
}

/// Current trust state of the proxy's root CA in the OS trust store.
#[command]
pub async fn get_proxy_ca_trust_status(
    app: AppHandle,
) -> Result<crate::launcher::ca_trust::CaTrustStatus, String> {
    let proxy = app
        .try_state::<Arc<crate::launcher::proxy::ProxyService>>()
        .ok_or_else(|| "Proxy is not available".to_string())?;
    Ok(crate::launcher::ca_trust::status(&proxy.ca_cert_path()))
}

/// Trust the proxy's root CA in the current user's trust store.
///
/// Only ever called from an explicit, separately-confirmed user action — a
/// trusted root CA can vouch for any host, so this is never bundled into
/// applying a client's proxy config.
#[command]
pub async fn trust_proxy_ca(app: AppHandle) -> Result<String, String> {
    let proxy = app
        .try_state::<Arc<crate::launcher::proxy::ProxyService>>()
        .ok_or_else(|| "Proxy is not available".to_string())?;
    let path = proxy.ca_cert_path();
    tracing::info!(
        "Trusting proxy root CA at {} (user keychain)",
        path.display()
    );
    crate::launcher::ca_trust::trust(&path)
}

/// Remove the proxy root CA from the current user's trust store.
#[command]
pub async fn untrust_proxy_ca(app: AppHandle) -> Result<String, String> {
    let proxy = app
        .try_state::<Arc<crate::launcher::proxy::ProxyService>>()
        .ok_or_else(|| "Proxy is not available".to_string())?;
    let path = proxy.ca_cert_path();
    tracing::info!("Removing trust for proxy root CA at {}", path.display());
    crate::launcher::ca_trust::untrust(&path)
}

/// Set the template ID for a client
#[command]
pub async fn set_client_template(
    client_id: String,
    template_id: Option<String>,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "Setting client {} template_id to: {:?}",
        client_id,
        template_id
    );

    let previous = synced_template(&config_manager.get(), &client_id);
    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.template_id = template_id.clone();
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if previous != template_id {
        if let Some(previous) = previous {
            release_synced_app(
                &previous,
                &config_manager,
                &client_manager,
                &provider_registry,
            );
        }
        // Does nothing unless the client keeps its app configured
        sync_client_config_in_background(
            client_id,
            &config_manager,
            &client_manager,
            &provider_registry,
        );
    }

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

/// Get the guardrails configuration for a specific client
#[command]
pub async fn get_client_guardrails_config(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<serde_json::Value, String> {
    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;

    serde_json::to_value(&client.guardrails).map_err(|e| e.to_string())
}

/// Update the guardrails configuration for a specific client
#[command]
pub async fn update_client_guardrails_config(
    client_id: String,
    config_json: String,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    let new_config: lr_config::ClientGuardrailsConfig =
        serde_json::from_str(&config_json).map_err(|e| format!("Invalid config JSON: {}", e))?;

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.guardrails = new_config.clone();
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

// ============================================================================
// Per-Client Prompt Compression Commands
// ============================================================================

/// Get the prompt compression configuration for a specific client
#[command]
pub async fn get_client_compression_config(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<serde_json::Value, String> {
    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;

    serde_json::to_value(&client.prompt_compression).map_err(|e| e.to_string())
}

/// Update the prompt compression configuration for a specific client
#[command]
pub async fn update_client_compression_config(
    client_id: String,
    config_json: String,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    let new_config: lr_config::ClientPromptCompressionConfig =
        serde_json::from_str(&config_json).map_err(|e| format!("Invalid config JSON: {}", e))?;

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.prompt_compression = new_config.clone();
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

// ============================================================================
// App Launcher Commands
// ============================================================================

/// App capabilities: installation status and supported modes
#[derive(Debug, Serialize)]
pub struct AppCapabilities {
    pub installed: bool,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub supports_try_it_out: bool,
    pub supports_permanent_config: bool,
}

/// Result of a configure or launch operation
#[derive(Debug, Serialize)]
pub struct LaunchResult {
    pub success: bool,
    pub message: String,
    pub modified_files: Vec<String>,
    pub backup_files: Vec<String>,
    /// For CLI apps: the command the user should run in their terminal.
    /// When set, the app was NOT spawned — the user needs to run it themselves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_command: Option<String>,
}

/// Get app capabilities for a given template (installation status + supported modes)
#[command]
pub async fn get_app_capabilities(template_id: String) -> Result<AppCapabilities, String> {
    use crate::launcher;

    match launcher::get_integration(&template_id) {
        Some(integration) => Ok(integration.check_installed()),
        None => Ok(AppCapabilities {
            installed: false,
            binary_path: None,
            version: None,
            supports_try_it_out: false,
            supports_permanent_config: false,
        }),
    }
}

/// Try it out: one-time terminal command, no permanent file changes
#[command]
pub async fn try_it_out_app(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
) -> Result<LaunchResult, String> {
    use crate::launcher;

    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;

    let template_id = client
        .template_id
        .as_deref()
        .ok_or("Client has no template_id set")?;

    let integration = launcher::get_integration(template_id)
        .ok_or_else(|| format!("No integration found for template: {}", template_id))?;

    let base_url = format!("http://{}:{}", config.server.host, config.server.port);

    let client_secret = client_manager
        .get_secret(&client_id)
        .map_err(|e| format!("Failed to get client secret: {}", e))?
        .ok_or("Client secret not found in keychain")?;

    let models = if integration.needs_model_list() && client.llm_mode == LlmMode::Gateway {
        let strategy = config
            .strategies
            .iter()
            .find(|s| s.id == client.strategy_id);
        build_integration_model_list(strategy, provider_registry.inner()).await?
    } else {
        vec![]
    };

    integration.try_it_out_with_context(&launcher::ConfigSyncContext {
        base_url,
        client_secret,
        client_id,
        models,
        llm_mode: client.llm_mode,
        mcp_mode: client.mcp_mode,
    })
}

// ============================================================================
// Config Sync Commands
// ============================================================================

fn require_integration_models(models: Vec<String>) -> Result<Vec<String>, String> {
    if models.is_empty() {
        Err(
            "No usable models are configured for this client. Configure a provider model or add \
             prioritized models to auto routing, then try again."
                .to_string(),
        )
    } else {
        Ok(models)
    }
}

/// Models advertised for a strategy whose auto router is enabled: the auto
/// model first (only when it has a chat route to take), then the prioritized,
/// available and routing-policy models. `None` when the auto config names no
/// model at all, so the caller lists the strategy's allowed models instead.
fn configured_auto_models(auto_config: &lr_config::AutoModelConfig) -> Option<Vec<String>> {
    let mut models = Vec::new();
    if auto_config.has_chat_candidates() {
        models.push(auto_config.model_name.clone());
    }
    let policy_models = auto_config
        .routing_policy
        .iter()
        .flat_map(|policy| policy.options.iter())
        .flat_map(|option| &option.models);
    for (provider, model) in auto_config
        .prioritized_models
        .iter()
        .chain(&auto_config.available_models)
        .chain(policy_models)
    {
        let name = format!("{provider}/{model}");
        if !models.contains(&name) {
            models.push(name);
        }
    }
    (!models.is_empty()).then_some(models)
}

/// Build the model catalog written into integrations that need explicit model
/// entries. The auto model is only advertised when it has a usable chat route;
/// with no auto-routing models at all, expose concrete allowed models instead.
async fn build_integration_model_list(
    strategy: Option<&lr_config::Strategy>,
    provider_registry: &Arc<lr_providers::registry::ProviderRegistry>,
) -> Result<Vec<String>, String> {
    if strategy
        .and_then(|s| s.auto_config.as_ref())
        .is_some_and(|config| !config.permission.is_enabled())
    {
        return Err("LLM access is disabled for this client. Enable model access before configuring the app."
            .to_string());
    }
    let auto_config_active = strategy
        .and_then(|s| s.auto_config.as_ref())
        .filter(|ac| ac.permission != lr_config::PermissionState::Off);

    if let Some(auto_config) = auto_config_active {
        if let Some(models) = configured_auto_models(auto_config) {
            return require_integration_models(models);
        }
    }

    let all_models = provider_registry
        .list_all_models()
        .await
        .map_err(|e| format!("Failed to list models: {}", e))?;

    require_integration_models(integration_chat_models(&all_models, strategy))
}

/// Coding assistants need a chat model, including when access is granted to a
/// whole provider with no individually prioritized models. Sorted, because the
/// registry lists providers in no fixed order and the same models must give
/// the same file.
fn integration_chat_models(
    all_models: &[lr_providers::ModelInfo],
    strategy: Option<&lr_config::Strategy>,
) -> Vec<String> {
    let mut models: Vec<String> = all_models
        .iter()
        .filter(|m| {
            lr_providers::EndpointType::Chat.is_compatible_with(&m.capabilities)
                && strategy
                    .map(|s| s.is_model_allowed(&m.provider, &m.id))
                    .unwrap_or(true)
        })
        .map(|m| format!("{}/{}", m.provider, m.id))
        .collect();
    models.sort();
    models
}

/// Inner helper to sync a single client's external config.
/// Returns Ok(Some(result)) if sync was performed, Ok(None) if skipped.
pub async fn sync_client_config_inner(
    client_id: &str,
    config_manager: &ConfigManager,
    client_manager: &Arc<lr_clients::ClientManager>,
    provider_registry: &Arc<lr_providers::registry::ProviderRegistry>,
) -> Result<Option<LaunchResult>, String> {
    use crate::launcher;

    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;

    // Skip if sync is not enabled or no template
    if !client.sync_config {
        return Ok(None);
    }
    let template_id = match client.template_id.as_deref() {
        Some(id) => id,
        None => return Ok(None),
    };

    let integration = launcher::get_integration(template_id)
        .ok_or_else(|| format!("No integration found for template: {}", template_id))?;

    let base_url = format!("http://{}:{}", config.server.host, config.server.port);

    let client_secret = client_manager
        .get_secret(client_id)
        .map_err(|e| format!("Failed to get client secret: {}", e))?
        .ok_or("Client secret not found in keychain")?;

    // Build model list if needed
    let models = if integration.needs_model_list() && client.llm_mode == LlmMode::Gateway {
        let strategy = config
            .strategies
            .iter()
            .find(|s| s.id == client.strategy_id);
        build_integration_model_list(strategy, provider_registry).await?
    } else {
        vec![]
    };

    let ctx = launcher::ConfigSyncContext {
        base_url,
        client_secret,
        client_id: client_id.to_string(),
        models,
        llm_mode: client.llm_mode,
        mcp_mode: client.mcp_mode,
    };

    // HTTPS-proxy config is not written here: it is applied explicitly
    // (`configure_client_proxy`) and kept current by `launcher::proxy_sync`.
    let _guard = launcher::EXTERNAL_CONFIG_LOCK.lock();
    // The client may have been deleted or given another app since.
    if synced_template(&config_manager.get(), client_id).as_deref() != Some(template_id) {
        return Ok(None);
    }
    integration.sync_config(&ctx).map(Some)
}

/// The template of a client whose app is kept configured for it.
fn synced_template(config: &lr_config::AppConfig, client_id: &str) -> Option<String> {
    let client = config.clients.iter().find(|c| c.id == client_id)?;
    client.template_id.clone().filter(|_| client.sync_config)
}

/// The app of `template_id` lost the client it was configured for: remove
/// LocalRouter's entries, whose key no longer works, or write those of
/// another client that keeps this app configured.
fn release_synced_app(
    template_id: &str,
    config_manager: &ConfigManager,
    client_manager: &Arc<lr_clients::ClientManager>,
    provider_registry: &Arc<lr_providers::registry::ProviderRegistry>,
) {
    use crate::launcher;

    let guard = launcher::EXTERNAL_CONFIG_LOCK.lock();
    let config = config_manager.get();
    let next = config
        .clients
        .iter()
        .find(|c| c.sync_config && c.template_id.as_deref() == Some(template_id));
    if let Some(next) = next {
        drop(guard);
        sync_client_config_in_background(
            next.id.clone(),
            config_manager,
            client_manager,
            provider_registry,
        );
        return;
    }
    let Some(integration) = launcher::get_integration(template_id) else {
        return;
    };
    let nothing = launcher::ConfigSyncContext {
        base_url: String::new(),
        client_secret: String::new(),
        client_id: String::new(),
        models: vec![],
        llm_mode: LlmMode::Off,
        mcp_mode: McpMode::Off,
    };
    if let Err(e) = integration.sync_config(&nothing) {
        tracing::warn!("Failed to remove LocalRouter from the config of {template_id}: {e}");
    }
}

/// [`sync_client_config_inner`] for callers whose own result does not depend
/// on it.
fn sync_client_config_in_background(
    client_id: String,
    config_manager: &ConfigManager,
    client_manager: &Arc<lr_clients::ClientManager>,
    provider_registry: &Arc<lr_providers::registry::ProviderRegistry>,
) {
    let config_manager = config_manager.clone();
    let client_manager = client_manager.clone();
    let provider_registry = provider_registry.clone();
    tokio::spawn(async move {
        let synced = sync_client_config_inner(
            &client_id,
            &config_manager,
            &client_manager,
            &provider_registry,
        );
        if let Err(e) = synced.await {
            tracing::warn!("Failed to sync the app config of client {client_id}: {e}");
        }
    });
}

/// Sync all clients that have sync_config enabled.
pub async fn sync_all_clients(
    config_manager: &ConfigManager,
    client_manager: &Arc<lr_clients::ClientManager>,
    provider_registry: &Arc<lr_providers::registry::ProviderRegistry>,
) {
    let config = config_manager.get();
    let sync_clients: Vec<String> = config
        .clients
        .iter()
        .filter(|c| c.sync_config && c.template_id.is_some())
        .map(|c| c.id.clone())
        .collect();

    for client_id in sync_clients {
        match sync_client_config_inner(
            &client_id,
            config_manager,
            client_manager,
            provider_registry,
        )
        .await
        {
            Ok(Some(result)) => {
                tracing::info!("Synced config for client {}: {}", client_id, result.message);
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("Failed to sync config for client {}: {}", client_id, e);
            }
        }
    }
}

/// Toggle auto-sync of external app config for a client
#[command]
pub async fn toggle_client_sync_config(
    client_id: String,
    enabled: bool,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
    app: AppHandle,
) -> Result<Option<LaunchResult>, String> {
    tracing::info!("Setting client {} sync_config: {}", client_id, enabled);

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.sync_config = enabled;
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    // If enabling, immediately sync
    if enabled {
        sync_client_config_inner(
            &client_id,
            config_manager.inner(),
            client_manager.inner(),
            provider_registry.inner(),
        )
        .await
    } else {
        Ok(None)
    }
}

/// Manually trigger a config sync for a client
#[command]
pub async fn sync_client_config(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
    client_manager: State<'_, Arc<lr_clients::ClientManager>>,
    provider_registry: State<'_, Arc<lr_providers::registry::ProviderRegistry>>,
) -> Result<Option<LaunchResult>, String> {
    sync_client_config_inner(
        &client_id,
        config_manager.inner(),
        client_manager.inner(),
        provider_registry.inner(),
    )
    .await
}

// ============================================================================
// Per-Client Secret Scanning Commands
// ============================================================================

/// Get the secret scanning configuration for a specific client
#[command]
pub async fn get_client_secret_scanning_config(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<serde_json::Value, String> {
    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;

    serde_json::to_value(&client.secret_scanning).map_err(|e| e.to_string())
}

/// Update the secret scanning configuration for a specific client
#[command]
pub async fn update_client_secret_scanning_config(
    client_id: String,
    config_json: String,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
    state: State<'_, Arc<lr_server::state::AppState>>,
) -> Result<(), String> {
    let new_config: lr_config::ClientSecretScanningConfig =
        serde_json::from_str(&config_json).map_err(|e| format!("Invalid config JSON: {}", e))?;

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                // Dismissed secrets are managed by their own commands. This
                // one replaces the struct wholesale from a UI payload that
                // only carries `action`, so carry them over explicitly —
                // otherwise flipping the action would silently drop every
                // exception the user has accumulated.
                let salt = client.secret_scanning.dismiss_salt.clone();
                let dismissed = std::mem::take(&mut client.secret_scanning.dismissed_secrets);
                client.secret_scanning = new_config.clone();
                client.secret_scanning.dismiss_salt = salt;
                client.secret_scanning.dismissed_secrets = dismissed;
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;
    state.rebuild_secret_scanner()?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

// ============================================================================
// Per-Client JSON Repair Commands
// ============================================================================

/// Get the JSON repair configuration for a specific client
#[command]
pub async fn get_client_json_repair_config(
    client_id: String,
    config_manager: State<'_, ConfigManager>,
) -> Result<serde_json::Value, String> {
    let config = config_manager.get();
    let client = config
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| format!("Client not found: {}", client_id))?;

    serde_json::to_value(&client.json_repair).map_err(|e| e.to_string())
}

/// Update the JSON repair configuration for a specific client
#[command]
pub async fn update_client_json_repair_config(
    client_id: String,
    config_json: String,
    config_manager: State<'_, ConfigManager>,
    app: AppHandle,
) -> Result<(), String> {
    let new_config: lr_config::ClientJsonRepairConfig =
        serde_json::from_str(&config_json).map_err(|e| format!("Invalid config JSON: {}", e))?;

    let mut found = false;
    config_manager
        .update(|cfg| {
            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id) {
                client.json_repair = new_config.clone();
                found = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if !found {
        return Err(format!("Client not found: {}", client_id));
    }

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Err(e) = app.emit("clients-changed", ()) {
        tracing::error!("Failed to emit clients-changed event: {}", e);
    }

    Ok(())
}

#[cfg(test)]
mod state_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use lr_mcp::gateway::firewall::PendingApprovalInfo;

    /// Create a test client with a known ID
    fn test_client(id: &str) -> lr_config::Client {
        let mut client =
            lr_config::Client::new_with_strategy("test".to_string(), "strat".to_string());
        client.id = id.to_string();
        client
    }

    /// Build a PendingApprovalInfo for testing
    fn make_info(
        client_id: &str,
        tool_name: &str,
        server_name: &str,
        full_arguments: Option<&str>,
    ) -> PendingApprovalInfo {
        PendingApprovalInfo {
            request_id: "req-1".to_string(),
            client_id: client_id.to_string(),
            client_name: "test-client".to_string(),
            tool_name: tool_name.to_string(),
            server_name: server_name.to_string(),
            arguments_preview: "{}".to_string(),
            full_arguments: full_arguments.map(|s| s.to_string()),
            created_at_secs_ago: 0,
            timeout_seconds: 30,
            is_model_request: false,
            is_guardrail_request: false,
            is_free_tier_fallback: false,
            is_auto_router_request: false,
            is_mcp_via_llm_request: false,
            is_secret_scan_request: false,
            is_notify_only: false,
            guardrail_details: None,
            secret_scan_details: None,
            is_push_event_request: false,
            push_event_details: None,
            request_preview: None,
            mcp_item: None,
            password_unlock: None,
            password_use: None,
            password_write: None,
            server_label: None,
        }
    }

    #[test]
    fn empty_auto_config_does_not_advertise_unusable_auto_model() {
        assert_eq!(
            configured_auto_models(&lr_config::AutoModelConfig::default()),
            None
        );
    }

    #[test]
    fn configured_auto_models_puts_working_auto_route_first() {
        let auto = lr_config::AutoModelConfig {
            prioritized_models: vec![("anthropic".into(), "claude-sonnet".into())],
            available_models: vec![("openai".into(), "gpt-5".into())],
            ..Default::default()
        };

        assert_eq!(
            configured_auto_models(&auto),
            Some(vec![
                "auto".to_string(),
                "anthropic/claude-sonnet".to_string(),
                "openai/gpt-5".to_string(),
            ])
        );
    }

    #[test]
    fn configured_auto_models_without_a_chat_route_omit_the_auto_model() {
        let auto = lr_config::AutoModelConfig {
            available_models: vec![("openai".into(), "gpt-5".into())],
            ..Default::default()
        };

        assert_eq!(
            configured_auto_models(&auto),
            Some(vec!["openai/gpt-5".to_string()])
        );
    }

    #[test]
    fn configured_auto_models_include_routing_policy_destinations_once() {
        let policy = lr_config::RoutingPolicy {
            enabled: true,
            options: vec![
                lr_config::RoutingOption {
                    id: "code".into(),
                    description: "Coding work".into(),
                    models: vec![
                        ("anthropic".into(), "claude-sonnet".into()),
                        ("openai".into(), "gpt-5".into()),
                    ],
                },
                lr_config::RoutingOption {
                    id: "general".into(),
                    description: "Everything else".into(),
                    models: vec![("openai".into(), "gpt-5".into())],
                },
            ],
            ..Default::default()
        };
        let mut auto = lr_config::AutoModelConfig {
            prioritized_models: vec![],
            available_models: vec![("openai".into(), "gpt-5".into())],
            routing_policy: Some(policy),
            ..Default::default()
        };

        // An enabled policy whose default route has models serves every
        // request, so auto is offered even without a prioritized list;
        // duplicates are listed once.
        assert_eq!(
            configured_auto_models(&auto),
            Some(vec![
                "auto".to_string(),
                "openai/gpt-5".to_string(),
                "anthropic/claude-sonnet".to_string(),
            ])
        );

        // With an empty default route, fallback requests would have no model.
        auto.routing_policy.as_mut().unwrap().options[1]
            .models
            .clear();
        assert_eq!(
            configured_auto_models(&auto),
            Some(vec![
                "openai/gpt-5".to_string(),
                "anthropic/claude-sonnet".to_string(),
            ])
        );
    }

    #[test]
    fn decision_routing_status_flags_enabled_policies_that_cannot_route() {
        let mut policy: lr_config::RoutingPolicy = serde_json::from_value(serde_json::json!({
            "enabled": true, "weak_models": [["local", "small"]]
        }))
        .unwrap();
        assert_eq!(
            decision_routing_status(Some(&policy)),
            Some("needs_decision_model")
        );
        policy.decision_model = Some(("decider".into(), "m".into()));
        assert_eq!(decision_routing_status(Some(&policy)), Some("routing"));
        policy.enabled = false;
        assert_eq!(decision_routing_status(Some(&policy)), None);
        assert_eq!(decision_routing_status(None), None);
    }

    #[test]
    fn empty_integration_model_list_returns_actionable_error() {
        let error = require_integration_models(vec![]).unwrap_err();
        assert!(error.contains("No usable models"));
        assert!(error.contains("prioritized models"));
    }

    #[test]
    fn whole_provider_access_offers_only_permitted_chat_models_to_integrations() {
        use lr_providers::{Capability, ModelInfo};

        let mut strategy = lr_config::Strategy::new("Goose".into());
        strategy.model_permissions.global = PermissionState::Off;
        strategy
            .model_permissions
            .providers
            .insert("ChatGPT Plus".into(), PermissionState::Allow);
        let model = |provider: &str, id: &str, capabilities| ModelInfo {
            id: id.into(),
            name: id.into(),
            provider: provider.into(),
            parameter_count: None,
            context_window: 0,
            supports_streaming: true,
            capabilities,
            detailed_capabilities: None,
        };
        let mut models = vec![
            model("Ollama", "llama3.2:1b", vec![Capability::Chat]),
            model("ChatGPT Plus", "gpt-5.6-sol", vec![Capability::Chat]),
            model("ChatGPT Plus", "embedding", vec![Capability::Embedding]),
            model("ChatGPT Plus", "decision", vec![Capability::Decision]),
            model("ChatGPT Plus", "unknown", vec![]),
        ];
        assert_eq!(
            integration_chat_models(&models, Some(&strategy)),
            vec!["ChatGPT Plus/gpt-5.6-sol", "ChatGPT Plus/unknown"]
        );
        // Whatever order the registry lists them in.
        models.reverse();
        assert_eq!(
            integration_chat_models(&models, Some(&strategy)),
            vec!["ChatGPT Plus/gpt-5.6-sol", "ChatGPT Plus/unknown"]
        );
        assert!(strategy.model_permissions.models.is_empty());
        assert!(strategy.auto_config.unwrap().prioritized_models.is_empty());
    }

    #[tokio::test]
    async fn disabled_model_access_cannot_configure_an_integration() {
        let mut strategy = lr_config::Strategy::new("Goose".into());
        strategy.auto_config.as_mut().unwrap().permission = PermissionState::Off;
        let registry = Arc::new(lr_providers::registry::ProviderRegistry::new());
        let error = build_integration_model_list(Some(&strategy), &registry)
            .await
            .unwrap_err();
        assert!(error.contains("LLM access is disabled"));
    }

    // =========================================================================
    // Skill tool permission tests
    // =========================================================================

    #[test]
    fn test_skill_allow_permanent_stores_correct_key() {
        let mut client = test_client("c1");
        let info = make_info("c1", "SkillRead", "_skills", Some(r#"{"name": "weather"}"#));

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert_eq!(
            client.skills_permissions.tools.get("weather__SkillRead"),
            Some(&PermissionState::Allow),
            "Should store permission under 'weather__SkillRead' in skills_permissions.tools"
        );
        assert!(
            client.mcp_permissions.tools.is_empty(),
            "Should NOT write to mcp_permissions"
        );
    }

    #[test]
    fn test_skill_deny_permanent_stores_correct_key() {
        let mut client = test_client("c1");
        let info = make_info("c1", "SkillRead", "_skills", Some(r#"{"name": "weather"}"#));

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Off);

        assert_eq!(
            client.skills_permissions.tools.get("weather__SkillRead"),
            Some(&PermissionState::Off),
        );
    }

    #[test]
    fn test_skill_uses_skill_argument_key() {
        let mut client = test_client("c1");
        let info = make_info(
            "c1",
            "SkillRead",
            "_skills",
            Some(r#"{"skill": "sysinfo"}"#),
        );

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert_eq!(
            client.skills_permissions.tools.get("sysinfo__SkillRead"),
            Some(&PermissionState::Allow),
            "Should fall back to 'skill' argument when 'name' is absent"
        );
    }

    #[test]
    fn test_skill_no_arguments_does_not_crash() {
        let mut client = test_client("c1");
        let info = make_info("c1", "SkillRead", "_skills", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert!(
            client.skills_permissions.tools.is_empty(),
            "Should not insert anything when skill name cannot be extracted"
        );
    }

    #[test]
    fn test_skill_empty_arguments_does_not_crash() {
        let mut client = test_client("c1");
        let info = make_info("c1", "SkillRead", "_skills", Some(r#"{}"#));

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert!(
            client.skills_permissions.tools.is_empty(),
            "Should not insert anything when skill name is missing from arguments"
        );
    }

    #[test]
    fn test_skill_permission_resolves_correctly() {
        let mut client = test_client("c1");
        client.skills_permissions.global = PermissionState::Ask;
        let info = make_info("c1", "SkillRead", "_skills", Some(r#"{"name": "weather"}"#));

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        // Verify the stored permission is found by the same resolution logic
        // used during access control checks
        assert_eq!(
            client
                .skills_permissions
                .resolve_tool("", "weather", "SkillRead"),
            PermissionState::Allow,
            "resolve_tool should find the permission set by apply_tool_permission_to_client"
        );
        // Other skills should still fall through to global
        assert_eq!(
            client
                .skills_permissions
                .resolve_tool("", "sysinfo", "SkillRead"),
            PermissionState::Ask,
        );
    }

    // =========================================================================
    // Marketplace permission tests
    // =========================================================================

    #[test]
    fn test_marketplace_allow_permanent() {
        let mut client = test_client("c1");
        assert_eq!(client.marketplace_permission, PermissionState::Off);

        let info = make_info("c1", "marketplace_search", "_marketplace", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert_eq!(client.marketplace_permission, PermissionState::Allow);
        assert!(
            client.mcp_permissions.tools.is_empty(),
            "Should NOT write to mcp_permissions"
        );
    }

    #[test]
    fn test_marketplace_deny_permanent() {
        let mut client = test_client("c1");
        client.marketplace_permission = PermissionState::Allow;

        let info = make_info("c1", "marketplace_search", "_marketplace", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Off);

        assert_eq!(client.marketplace_permission, PermissionState::Off);
    }

    // =========================================================================
    // Coding agent permission tests
    // =========================================================================

    #[test]
    fn test_coding_agent_allow_permanent() {
        let mut client = test_client("c1");
        assert_eq!(client.coding_agent_permission, PermissionState::Off);

        let info = make_info("c1", "claude_code__start", "_coding_agents", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert_eq!(client.coding_agent_permission, PermissionState::Allow);
        assert!(
            client.mcp_permissions.tools.is_empty(),
            "Should NOT write to mcp_permissions"
        );
    }

    #[test]
    fn test_coding_agent_deny_permanent() {
        let mut client = test_client("c1");
        client.coding_agent_permission = PermissionState::Allow;

        let info = make_info("c1", "claude_code__start", "_coding_agents", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Off);

        assert_eq!(client.coding_agent_permission, PermissionState::Off);
    }

    // =========================================================================
    // MCP tool permission tests
    // =========================================================================

    #[test]
    fn test_mcp_tool_allow_permanent() {
        let mut client = test_client("c1");
        let info = make_info("c1", "fs-slug__read_file", "srv-uuid-123", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert_eq!(
            client.mcp_permissions.tools.get("srv-uuid-123__read_file"),
            Some(&PermissionState::Allow),
            "Should use server UUID and original tool name (after __) as key"
        );
    }

    #[test]
    fn test_mcp_tool_deny_permanent() {
        let mut client = test_client("c1");
        let info = make_info("c1", "fs-slug__write_file", "srv-uuid-123", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Off);

        assert_eq!(
            client.mcp_permissions.tools.get("srv-uuid-123__write_file"),
            Some(&PermissionState::Off),
        );
    }

    #[test]
    fn test_mcp_tool_no_namespace_uses_full_name() {
        let mut client = test_client("c1");
        let info = make_info("c1", "simple_tool", "srv-uuid", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert_eq!(
            client.mcp_permissions.tools.get("srv-uuid__simple_tool"),
            Some(&PermissionState::Allow),
            "When tool_name has no __, should use the full name as the original"
        );
    }

    /// "Allow always" for a resource sets that resource, not a tool of its
    /// name, and answers the other popups about it.
    #[tokio::test]
    async fn answers_about_resources_apply_to_the_resource() {
        use lr_mcp::gateway::firewall::{FirewallApprovalAction, FirewallManager, McpItem};
        use lr_server::state::*;
        let item = McpItem::Resource {
            uri: "file:///skill__a".to_string(),
        };
        let mut client = test_client("c1");
        client.mcp_permissions.global = PermissionState::Ask;
        let mut info = make_info("c1", "file:///skill__a", "srv-uuid", None);
        info.mcp_item = Some(item.clone());
        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);
        assert!(client.mcp_permissions.tools.is_empty());
        assert_eq!(
            client
                .mcp_permissions
                .resolve_resource("srv-uuid", "file:///skill__a"),
            PermissionState::Allow
        );

        let firewall = Arc::new(FirewallManager::new(30));
        let ask = |item: McpItem| {
            let firewall = firewall.clone();
            tokio::spawn(async move {
                firewall
                    .request_mcp_item_approval(
                        "c1".into(),
                        "test".into(),
                        "file:///skill__a".into(),
                        "srv-uuid".into(),
                        item,
                        "{}".into(),
                        None,
                    )
                    .await
                    .unwrap()
                    .action
            })
        };
        let allowed = ask(item);
        ask(McpItem::Resource {
            uri: "file:///other".to_string(),
        });
        while firewall.list_pending().len() < 2 {
            tokio::task::yield_now().await;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = ConfigManager::new(
            lr_config::AppConfig {
                clients: vec![client],
                ..Default::default()
            },
            dir.path().join("settings.yaml"),
        );
        reevaluate_pending_approvals(
            &AppHandle::new(tokio::runtime::Handle::current()),
            &firewall,
            &config,
            &ModelApprovalTracker::default(),
            &GuardrailApprovalTracker::default(),
            &GuardrailDenialTracker::default(),
            &FreeTierApprovalTracker::default(),
            &AutoRouterApprovalTracker::default(),
        );
        assert_eq!(allowed.await.unwrap(), FirewallApprovalAction::AllowOnce);
        let left = firewall.list_pending();
        assert_eq!(left.len(), 1, "the other resource still asks");
    }

    #[test]
    fn test_mcp_tool_permission_resolves_correctly() {
        let mut client = test_client("c1");
        client.mcp_permissions.global = PermissionState::Ask;
        let info = make_info("c1", "fs__read_file", "srv-uuid", None);

        apply_tool_permission_to_client(&mut client, &info, PermissionState::Allow);

        assert_eq!(
            client.mcp_permissions.resolve_tool("srv-uuid", "read_file"),
            PermissionState::Allow,
            "resolve_tool should find the permission set by apply_tool_permission_to_client"
        );
        // Other tools on same server should fall through to global
        assert_eq!(
            client
                .mcp_permissions
                .resolve_tool("srv-uuid", "write_file"),
            PermissionState::Ask,
        );
    }

    /// The popup's "allow/block these categories" must persist custom
    /// categories (serialized as `{"custom": name}`), not only built-in ones,
    /// so a user can turn the fail-closed `guardrail_error` flag into a
    /// per-client policy from the UI.
    #[test]
    fn flagged_category_key_handles_builtin_and_custom_categories() {
        use serde_json::json;
        assert_eq!(
            flagged_category_key(&json!("violent_crimes")).as_deref(),
            Some("violent_crimes")
        );
        assert_eq!(
            flagged_category_key(&json!({"custom": "guardrail_error"})).as_deref(),
            Some("guardrail_error")
        );
        assert_eq!(flagged_category_key(&json!({"other": "x"})), None);
        assert_eq!(flagged_category_key(&json!(42)), None);
    }

    #[test]
    fn clearing_skill_source_children_keeps_other_sources() {
        use lr_config::{PermissionState, SkillsPermissions};
        let mut perms = SkillsPermissions::default();
        perms.sources.insert("/team".into(), PermissionState::Allow);
        perms.skills.insert("deploy".into(), PermissionState::Off);
        perms.skills.insert("secret".into(), PermissionState::Allow);
        perms
            .tools
            .insert("deploy__SkillRead".into(), PermissionState::Ask);
        perms
            .tools
            .insert("secret__SkillRead".into(), PermissionState::Ask);

        // Source: clears the overrides of its skills, keeps the source itself
        let mut cleared = perms.clone();
        clear_skills_child_permissions(&mut cleared, None, Some(&["deploy".to_string()]));
        assert_eq!(cleared.sources.len(), 1);
        assert!(!cleared.skills.contains_key("deploy"));
        assert!(!cleared.tools.contains_key("deploy__SkillRead"));
        assert!(cleared.skills.contains_key("secret"));
        assert!(cleared.tools.contains_key("secret__SkillRead"));

        // Skill: clears only its tools
        let mut cleared = perms.clone();
        clear_skills_child_permissions(&mut cleared, Some("deploy"), None);
        assert!(cleared.skills.contains_key("deploy"));
        assert!(!cleared.tools.contains_key("deploy__SkillRead"));
        assert!(cleared.tools.contains_key("secret__SkillRead"));

        // Global: clears everything below it
        let mut cleared = perms;
        clear_skills_child_permissions(&mut cleared, None, None);
        assert!(
            cleared.sources.is_empty() && cleared.skills.is_empty() && cleared.tools.is_empty()
        );
    }
}

#[cfg(test)]
mod decoded_jwt_tests {
    use super::*;
    use base64::Engine;
    #[test]
    fn display_decode_returns_unicode_claims_without_signature_or_token() {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode("{\"sub\":\"user-123\",\"name\":\"Mátúš\"}");
        let token = format!("{header}.{payload}.synthetic-signature");
        let decoded = decode_jwt_display(&token).unwrap();
        assert_eq!(decoded.payload["name"], "Mátúš");
        let json = serde_json::to_string(&decoded).unwrap();
        assert!(!json.contains("synthetic-signature"));
        assert!(!json.contains(&token));
    }
    #[test]
    fn malformed_claims_fail_without_echoing_token_data() {
        for token in [
            "not-a-token",
            "e30.bm90LWpzb24.signature",
            "W10.e30.signature",
            "e30.W10.signature",
        ] {
            let error = decode_jwt_display(token).err().unwrap();
            assert_eq!(error, "Could not decode JWT header and payload");
        }
    }
}
