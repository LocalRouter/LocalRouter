//! Marketplace-related Tauri command handlers
//!
//! Commands for searching, browsing, and installing MCP servers and skills
//! from the marketplace.

use std::sync::Arc;

use crate::host::{AppHandle, State};
use lr_config::ConfigManager;
use lr_core_macros::command;
use lr_marketplace::{
    install_popup::{InstallAction, PendingInstallInfo},
    types::{
        InstalledServer, InstalledSkill, McpInstallConfig, McpServerListing, SkillFilePreview,
        SkillListing, MCP_REGISTRY_SOURCE_ID,
    },
    MarketplaceService,
};
use serde_json::Value;

use lr_config::MCP_KEYRING_SERVICE;

// ============================================================================
// Marketplace Config Commands
// ============================================================================

/// Update marketplace tool names
#[command]
pub async fn update_marketplace_tool_names(
    search_tool_name: Option<String>,
    install_tool_name: Option<String>,
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            if let Some(ref v) = search_tool_name {
                if !v.trim().is_empty() {
                    cfg.marketplace.search_tool_name = v.trim().to_string();
                }
            }
            if let Some(ref v) = install_tool_name {
                if !v.trim().is_empty() {
                    cfg.marketplace.install_tool_name = v.trim().to_string();
                }
            }
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    // Propagate to marketplace service if available
    if let Some(ref service) = *marketplace_service.inner() {
        let config = config_manager.get();
        service.update_config(config.marketplace);
    }

    Ok(())
}

/// Get marketplace configuration
#[command]
pub async fn marketplace_get_config(
    config_manager: State<'_, ConfigManager>,
) -> Result<lr_config::MarketplaceConfig, String> {
    let config = config_manager.get();
    Ok(config.marketplace)
}

/// Set MCP marketplace enabled state
#[command]
pub async fn marketplace_set_mcp_enabled(
    enabled: bool,
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            cfg.marketplace.mcp_enabled = enabled;
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Some(ref service) = *marketplace_service.inner() {
        let config = config_manager.get();
        service.update_config(config.marketplace);
    }

    Ok(())
}

/// Set Skills marketplace enabled state
#[command]
pub async fn marketplace_set_skills_enabled(
    enabled: bool,
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            cfg.marketplace.skills_enabled = enabled;
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    if let Some(ref service) = *marketplace_service.inner() {
        let config = config_manager.get();
        service.update_config(config.marketplace);
    }

    Ok(())
}

/// Set registry URL
#[command]
pub async fn marketplace_set_registry_url(
    url: String,
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            cfg.marketplace.registry_url = url;
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    // Update the service config if available
    if let Some(ref service) = *marketplace_service.inner() {
        let config = config_manager.get();
        service.update_config(config.marketplace);
    }

    Ok(())
}

/// Reset registry URL to default
#[command]
pub async fn marketplace_reset_registry_url(
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<String, String> {
    let default_url = lr_config::MarketplaceConfig::default().registry_url;

    config_manager
        .update(|cfg| {
            cfg.marketplace.registry_url = default_url.clone();
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    // Update the service config if available
    if let Some(ref service) = *marketplace_service.inner() {
        let config = config_manager.get();
        service.update_config(config.marketplace);
    }

    Ok(default_url)
}

/// Add a skill source
#[command]
pub async fn marketplace_add_skill_source(
    source: lr_config::MarketplaceSkillSource,
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            cfg.marketplace.skill_sources.push(source);
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    // Update the service config if available
    if let Some(ref service) = *marketplace_service.inner() {
        let config = config_manager.get();
        service.update_config(config.marketplace);
    }

    Ok(())
}

/// Remove a skill source
#[command]
pub async fn marketplace_remove_skill_source(
    repo_url: String,
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    config_manager
        .update(|cfg| {
            cfg.marketplace
                .skill_sources
                .retain(|s| s.repo_url != repo_url);
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    // Update the service config if available
    if let Some(ref service) = *marketplace_service.inner() {
        let config = config_manager.get();
        service.update_config(config.marketplace);
    }

    Ok(())
}

/// Add default skill sources (if not already present)
#[command]
pub async fn marketplace_add_default_skill_sources(
    config_manager: State<'_, ConfigManager>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<u32, String> {
    let defaults = lr_config::MarketplaceConfig::default().skill_sources;
    let mut added_count = 0u32;

    config_manager
        .update(|cfg| {
            for default_source in &defaults {
                // Check if this source is already present (by repo_url)
                let already_exists = cfg
                    .marketplace
                    .skill_sources
                    .iter()
                    .any(|s| s.repo_url == default_source.repo_url);

                if !already_exists {
                    cfg.marketplace.skill_sources.push(default_source.clone());
                    added_count += 1;
                }
            }
        })
        .map_err(|e| e.to_string())?;

    if added_count > 0 {
        config_manager.save().await.map_err(|e| e.to_string())?;

        // Update the service config if available
        if let Some(ref service) = *marketplace_service.inner() {
            let config = config_manager.get();
            service.update_config(config.marketplace);
        }
    }

    Ok(added_count)
}

// ============================================================================
// Cache Commands
// ============================================================================

/// Get cache status
#[command]
pub async fn marketplace_get_cache_status(
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<lr_marketplace::CacheStatus, String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    Ok(service.get_cache_status())
}

/// Refresh all caches
#[command]
pub async fn marketplace_refresh_cache(
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    service.refresh_all().await.map_err(|e| e.to_string())
}

/// Clear MCP cache only
#[command]
pub async fn marketplace_clear_mcp_cache(
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    service.clear_mcp_cache();
    Ok(())
}

/// Clear skills cache only
#[command]
pub async fn marketplace_clear_skills_cache(
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    service.clear_skills_cache();
    Ok(())
}

// ============================================================================
// Search Commands
// ============================================================================

/// Search MCP servers in the registry
#[command]
pub async fn marketplace_search_mcp_servers(
    query: String,
    limit: Option<u32>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<Vec<McpServerListing>, String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    if !service.is_mcp_enabled() {
        return Err("MCP marketplace is not enabled".to_string());
    }

    service
        .search_mcp_servers(&query, limit)
        .await
        .map_err(|e| e.to_string())
}

/// Search skills from configured sources
#[command]
pub async fn marketplace_search_skills(
    query: Option<String>,
    source: Option<String>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<Vec<SkillListing>, String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    if !service.is_skills_enabled() {
        return Err("Skills marketplace is not enabled".to_string());
    }

    service
        .search_skills(query.as_deref(), source.as_deref())
        .await
        .map_err(|e| e.to_string())
}

/// Read one file of a listed skill before installing it
#[command]
pub async fn marketplace_preview_skill_file(
    source_url: String,
    skill_name: String,
    path: String,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<SkillFilePreview, String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    if !service.is_skills_enabled() {
        return Err("Skills marketplace is not enabled".to_string());
    }

    service
        .preview_skill_file(&skill_name, &source_url, &path)
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// Install Commands (Direct - for UI, not AI)
// ============================================================================

/// Install an MCP server directly (from UI)
#[command]
pub async fn marketplace_install_mcp_server_direct(
    config: McpInstallConfig,
    config_manager: State<'_, ConfigManager>,
    mcp_server_manager: State<'_, Arc<lr_mcp::McpServerManager>>,
    app_handle: AppHandle,
) -> Result<InstalledServer, String> {
    use lr_marketplace::install::create_mcp_server_config;

    // Create a dummy listing (we only need the config)
    let listing = McpServerListing {
        name: config.name.clone(),
        description: String::new(),
        source_id: MCP_REGISTRY_SOURCE_ID.to_string(),
        homepage: None,
        vendor: None,
        packages: vec![],
        remotes: vec![],
        available_transports: vec![],
        install_hint: None,
    };

    // Create the server config
    let server_config = create_mcp_server_config(&listing, &config).map_err(|e| e.to_string())?;
    let server_id = server_config.id.clone();
    let server_name = server_config.name.clone();

    // Handle bearer token - store in keychain if present
    if config.auth_type == "bearer" {
        if let Some(token) = &config.bearer_token {
            // Store the token in the keychain
            use lr_api_keys::KeychainStorage;
            lr_api_keys::CachedKeychain::auto()
                .map_err(|e| format!("Failed to access keychain: {}", e))?
                .store(
                    MCP_KEYRING_SERVICE,
                    &lr_config::mcp_bearer_token_account(&server_id),
                    token,
                )
                .map_err(|e| format!("Failed to store token in keychain: {}", e))?;
        }
    }

    // Add to config
    config_manager
        .update(|cfg| {
            cfg.mcp_servers.push(server_config.clone());
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    // Add to MCP server manager and start it
    mcp_server_manager.add_config(server_config);
    if let Err(e) = mcp_server_manager.start_server(&server_id).await {
        tracing::warn!(
            "Failed to start newly installed server {}: {}",
            server_id,
            e
        );
        // Don't fail the install - server is added, just not started
    }

    // Emit event
    let _ = app_handle.emit("mcp-servers-changed", ());

    Ok(InstalledServer {
        server_id,
        name: server_name,
    })
}

/// Install a skill directly (from UI)
#[command]
pub async fn marketplace_install_skill_direct(
    source_url: String,
    skill_name: String,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
    config_manager: State<'_, ConfigManager>,
    skill_manager: State<'_, Arc<lr_skills::SkillManager>>,
    app_handle: AppHandle,
) -> Result<InstalledSkill, String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    let listing = service
        .find_skill(&skill_name, &source_url)
        .await
        .map_err(|e| e.to_string())?;

    // Reuse the same confinement, HTTP status checks, and download limits as
    // AI-triggered installs instead of writing untrusted listing paths here.
    let skill_target_dir = service
        .download_skill(&listing)
        .await
        .map_err(|e| e.to_string())?;

    // Add path to config if not already present
    let skill_path = skill_target_dir.to_string_lossy().to_string();
    let mut path_added = false;

    config_manager
        .update(|cfg| {
            if !cfg.skills.paths.contains(&skill_path) {
                cfg.skills.paths.push(skill_path.clone());
                path_added = true;
            }
        })
        .map_err(|e| e.to_string())?;

    if path_added {
        config_manager.save().await.map_err(|e| e.to_string())?;
    }

    // Trigger skill rescan
    let config = config_manager.get();
    skill_manager.rescan(&config.skills.paths, &config.skills.disabled_skills);

    // Emit event
    let _ = app_handle.emit("skills-changed", ());

    Ok(InstalledSkill {
        name: listing.name,
        path: skill_path,
    })
}

/// Delete a marketplace-installed skill
#[command]
pub async fn marketplace_delete_skill(
    skill_name: String,
    skill_path: String,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
    config_manager: State<'_, ConfigManager>,
    skill_manager: State<'_, Arc<lr_skills::SkillManager>>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    // Verify the skill is from the marketplace directory
    let skills_dir = service.skills_data_dir();
    let skill_path_buf =
        super::skill_paths::managed_skill_directory(&skills_dir, std::path::Path::new(&skill_path))
            .map_err(|e| format!("Cannot delete skill '{skill_name}': {e}"))?;

    // Delete the skill directory, never in the middle of an install of it
    service.remove_installed_skill(&skill_path_buf).await?;

    // Remove path from config
    config_manager
        .update(|cfg| {
            cfg.skills.paths.retain(|p| p != &skill_path);
        })
        .map_err(|e| e.to_string())?;

    config_manager.save().await.map_err(|e| e.to_string())?;

    // Trigger skill rescan
    let config = config_manager.get();
    skill_manager.rescan(&config.skills.paths, &config.skills.disabled_skills);

    // Emit event
    let _ = app_handle.emit("skills-changed", ());

    Ok(())
}

/// Check if a skill path is from the marketplace
#[command]
pub async fn marketplace_is_skill_from_marketplace(
    skill_path: String,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<bool, String> {
    let service = match marketplace_service.inner().as_ref() {
        Some(s) => s,
        None => return Ok(false),
    };

    let skills_dir = service.skills_data_dir();
    let skill_path_buf = std::path::PathBuf::from(&skill_path);

    Ok(super::skill_paths::managed_skill_directory(&skills_dir, &skill_path_buf).is_ok())
}

// ============================================================================
// Install Popup Commands (for AI-triggered installs)
// ============================================================================

/// Get details of a pending install request
#[command]
pub async fn marketplace_get_pending_install(
    request_id: String,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<Option<PendingInstallInfo>, String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    Ok(service.install_manager().get_pending(&request_id))
}

/// List all pending install requests
#[command]
pub async fn marketplace_list_pending_installs(
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<Vec<PendingInstallInfo>, String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    Ok(service.install_manager().list_pending())
}

/// Respond to a pending install request
#[command]
pub async fn marketplace_install_respond(
    request_id: String,
    action: String,
    config: Option<Value>,
    marketplace_service: State<'_, Option<Arc<MarketplaceService>>>,
) -> Result<(), String> {
    let service = marketplace_service
        .inner()
        .as_ref()
        .ok_or_else(|| "Marketplace service not initialized".to_string())?;

    let install_action = match action.as_str() {
        "install" => InstallAction::Install,
        "cancel" => InstallAction::Cancel,
        other => return Err(format!("Invalid action: {}", other)),
    };

    service
        .install_manager()
        .submit_response(&request_id, install_action, config)
        .map_err(|e| e.to_string())
}

// ============================================================================
// Client Marketplace Access Commands
// ============================================================================

/// Get marketplace tool definitions for display in the UI.
///
/// Tool descriptions adapt based on which marketplace features are enabled.
#[command]
pub async fn get_marketplace_tool_definitions(
    config_manager: State<'_, ConfigManager>,
) -> Result<Vec<crate::control::commands_coding_agents::ToolDefinition>, String> {
    let cfg = config_manager.get();
    Ok(lr_marketplace::tools::list_tools(
        &cfg.marketplace.search_tool_name,
        &cfg.marketplace.install_tool_name,
        cfg.marketplace.mcp_enabled,
        cfg.marketplace.skills_enabled,
    )
    .into_iter()
    .map(|v| crate::control::commands_coding_agents::ToolDefinition {
        name: v
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string(),
        description: v
            .get("description")
            .and_then(|d| d.as_str())
            .map(|s| s.to_string()),
        input_schema: v
            .get("inputSchema")
            .cloned()
            .unwrap_or(serde_json::json!({})),
    })
    .collect())
}
