//! What installing a marketplace listing does to this app: the server or
//! skill is added to the config and brought up.

use std::sync::Arc;

use lr_config::ConfigManager;
use lr_marketplace::MarketplaceService;
use lr_mcp::McpServerManager;
use lr_skills::SkillManager;

use crate::host::AppHandle;

pub fn wire(
    service: &Arc<MarketplaceService>,
    config_manager: &ConfigManager,
    mcp_server_manager: &Arc<McpServerManager>,
    skill_manager: &Arc<SkillManager>,
    app: &AppHandle,
) {
    // MCP server install callback
    {
        let config_mgr = config_manager.clone();
        let mcp_mgr = mcp_server_manager.clone();
        let app_handle = app.clone();

        service.set_mcp_install_callback(Arc::new(
            move |listing, user_config, client_id, _client_name| {
                let config_mgr = config_mgr.clone();
                let mcp_mgr = mcp_mgr.clone();
                let app_handle = app_handle.clone();
                Box::pin(async move {
                    use lr_marketplace::install::create_mcp_server_config;
                    use lr_marketplace::McpInstallConfig;

                    // Parse user config into McpInstallConfig
                    let install_config: McpInstallConfig = serde_json::from_value(user_config)
                        .map_err(|e| format!("Invalid install config: {}", e))?;

                    // Create server config
                    let mut server_config = create_mcp_server_config(&listing, &install_config)
                        .map_err(|e| e.to_string())?;
                    server_config.name = lr_config::unique_mcp_server_name(
                        &server_config.name,
                        config_mgr.get().mcp_servers.iter().map(|s| s.name.as_str()),
                    );
                    let server_id = server_config.id.clone();
                    let server_name = server_config.name.clone();

                    // Handle bearer token — store in keychain if present
                    if install_config.auth_type == "bearer" {
                        if let Some(token) = &install_config.bearer_token {
                            use lr_api_keys::KeychainStorage;
                            lr_api_keys::CachedKeychain::auto()
                                .map_err(|e| format!("Failed to access keychain: {}", e))?
                                .store(
                                    lr_config::MCP_KEYRING_SERVICE,
                                    &lr_config::mcp_bearer_token_account(&server_id),
                                    token,
                                )
                                .map_err(|e| format!("Failed to store token: {}", e))?;
                        }
                    }

                    // Add to config and save
                    config_mgr
                        .update(|cfg| {
                            cfg.mcp_servers.push(server_config.clone());

                            // Auto-grant Ask permission to the requesting client
                            if let Some(client) = cfg.clients.iter_mut().find(|c| c.id == client_id)
                            {
                                if !client.mcp_permissions.global.is_enabled() {
                                    client
                                        .mcp_permissions
                                        .servers
                                        .insert(server_id.clone(), lr_config::PermissionState::Ask);
                                }
                            }
                        })
                        .map_err(|e| e.to_string())?;
                    config_mgr.save().await.map_err(|e| e.to_string())?;

                    // Add to MCP server manager and start
                    mcp_mgr.add_config(server_config);
                    if let Err(e) = mcp_mgr.start_server(&server_id).await {
                        tracing::warn!(
                            "Marketplace: server '{}' installed but failed to start: {}",
                            server_id,
                            e
                        );
                        // Don't fail — server is configured, just not running yet
                    }

                    // Wait for server to become healthy (up to 30s)
                    let mut tools = Vec::new();
                    let mut instructions = None;
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                    loop {
                        let health = mcp_mgr.get_server_health(&server_id).await;
                        if matches!(health.status, lr_mcp::manager::HealthStatus::Unhealthy)
                            && health.error.is_some()
                        {
                            // Server started but crashed — don't wait further
                            tracing::warn!(
                                "Marketplace: server '{}' failed after start: {:?}",
                                server_id,
                                health.error
                            );
                            break;
                        }
                        if matches!(health.status, lr_mcp::manager::HealthStatus::Healthy) {
                            // Server is ready — fetch its tools
                            let tools_request = lr_mcp::protocol::JsonRpcRequest {
                                jsonrpc: "2.0".to_string(),
                                id: Some(serde_json::json!(1)),
                                method: "tools/list".to_string(),
                                params: Some(serde_json::json!({})),
                            };
                            if let Ok(resp) = mcp_mgr.send_request(&server_id, tools_request).await
                            {
                                if let Some(result) = &resp.result {
                                    if let Some(tool_list) =
                                        result.get("tools").and_then(|t| t.as_array())
                                    {
                                        tools = tool_list
                                            .iter()
                                            .filter_map(|t| {
                                                Some(lr_marketplace::InstalledToolInfo {
                                                    name: t.get("name")?.as_str()?.to_string(),
                                                    description: t
                                                        .get("description")
                                                        .and_then(|d| d.as_str())
                                                        .map(|s| s.to_string()),
                                                })
                                            })
                                            .collect();
                                    }
                                }
                            }

                            // Fetch server info for instructions
                            let init_request = lr_mcp::protocol::JsonRpcRequest {
                                jsonrpc: "2.0".to_string(),
                                id: Some(serde_json::json!(2)),
                                method: "initialize".to_string(),
                                params: Some(serde_json::json!({
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": {},
                                    "clientInfo": { "name": "LocalRouter", "version": "1.0.0" }
                                })),
                            };
                            // Try to get instructions but don't fail if it doesn't work
                            // (server was already initialized by start_server)
                            if let Ok(resp) = mcp_mgr.send_request(&server_id, init_request).await {
                                instructions = resp
                                    .result
                                    .as_ref()
                                    .and_then(|r| r.get("instructions"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                            }

                            break;
                        }
                        if std::time::Instant::now() >= deadline {
                            tracing::warn!(
                                "Marketplace: timed out waiting for server '{}' to become healthy",
                                server_id
                            );
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    }

                    // Emit events
                    let _ = app_handle.emit("mcp-servers-changed", ());
                    let _ = app_handle.emit("clients-changed", ());

                    Ok(lr_marketplace::McpInstallResult {
                        server_id,
                        server_name,
                        tools,
                        instructions,
                    })
                })
            },
        ));
    }

    // Skill install callback
    {
        let config_mgr = config_manager.clone();
        let skill_mgr = skill_manager.clone();
        let service_clone = service.clone();
        let app_handle = app.clone();

        service.set_skill_install_callback(Arc::new(move |listing, _client_id, _client_name| {
            let config_mgr = config_mgr.clone();
            let skill_mgr = skill_mgr.clone();
            let service_clone = service_clone.clone();
            let app_handle = app_handle.clone();
            Box::pin(async move {
                let skill_name = listing.name.clone();
                let skill_target_dir = service_clone
                    .download_skill(&listing)
                    .await
                    .map_err(|e| e.to_string())?;

                // Add path to config
                let skill_path = skill_target_dir.to_string_lossy().to_string();
                let mut path_added = false;
                config_mgr
                    .update(|cfg| {
                        if !cfg.skills.paths.contains(&skill_path) {
                            cfg.skills.paths.push(skill_path.clone());
                            path_added = true;
                        }
                    })
                    .map_err(|e| e.to_string())?;
                if path_added {
                    config_mgr.save().await.map_err(|e| e.to_string())?;
                }

                // Trigger skill rescan
                let config = config_mgr.get();
                skill_mgr.rescan(&config.skills.paths, &config.skills.disabled_skills);

                // Extract description from SKILL.md as instructions
                let instructions = listing.description.clone();

                // Emit events
                let _ = app_handle.emit("skills-changed", ());

                Ok(lr_marketplace::SkillInstallResult {
                    skill_name,
                    tools: Vec::new(), // Skills expose tools through the virtual server
                    instructions,
                })
            })
        }));
    }
}
