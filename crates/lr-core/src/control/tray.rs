//! The tray, as served to the UI that shows it.
//!
//! The core knows what the menu says, what its items do and what the icon
//! shows. The UI draws both, refreshes them on [`TRAY_MENU_CHANGED`] and
//! [`TRAY_PRESENTATION_CHANGED`], and reports clicks to
//! [`tray_menu_action`].

use std::sync::Arc;

use lr_control::Grant;
use lr_core_macros::command;
use lr_server::{ServerManager, ServerStatus};
use serde::{Deserialize, Serialize};
use tracing::info;

pub use super::tray_graph_manager::{
    TrayGraphManager, TrayOverlayKind, TrayPlatformInfo, TrayPresentation, TrayRenderOptions,
    TRAY_PRESENTATION_CHANGED,
};
use super::tray_menu::*;
pub use super::tray_model::{NavigateTo, TrayActionResult, TrayMenuEntry, TrayMenuIcon};
use crate::host::{AppHandle, State, TrayWatch};

/// Emitted when [`get_tray_menu`] would return something new.
pub const TRAY_MENU_CHANGED: &str = "tray-menu-changed";

/// Announce that the tray menu's content changed.
pub fn rebuild_tray_menu(app: &AppHandle) -> Result<(), String> {
    app.emit(TRAY_MENU_CHANGED, ()).map_err(|e| e.to_string())
}

/// Keep the tray data current while the returned guard lives.
pub fn watch_tray(app: &AppHandle) -> TrayWatch {
    let watch = app.watch_tray();
    if let Some(manager) = app.try_state::<Arc<TrayGraphManager>>() {
        manager.notify_activity();
    }
    watch
}

/// The tray menu's current content.
#[command]
pub async fn get_tray_menu(
    update_available: bool,
    app: AppHandle,
) -> Result<Vec<TrayMenuEntry>, String> {
    Ok(build_tray_menu(&app, update_available))
}

/// [`TrayPresentation`] with the image as base64.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrayPresentationResponse {
    pub icon_png_base64: String,
    pub template: bool,
    pub tooltip: String,
}

/// The tray icon and tooltip, drawn for the UI described by `options`.
#[command]
pub fn get_tray_presentation(
    options: TrayRenderOptions,
    manager: State<'_, Arc<TrayGraphManager>>,
) -> Result<TrayPresentationResponse, String> {
    use base64::Engine;
    let presentation = manager.presentation(&options).map_err(|e| e.to_string())?;
    Ok(TrayPresentationResponse {
        icon_png_base64: base64::engine::general_purpose::STANDARD.encode(presentation.icon_png),
        template: presentation.template,
        tooltip: presentation.tooltip,
    })
}

/// A menu item's id, parsed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TrayAction<'a> {
    CreateAndCopyApiKey,
    ToggleServer,
    CopyMcpUrl {
        server_id: &'a str,
    },
    CopyClientSecret {
        client_id: &'a str,
    },
    CopyClientId {
        client_id: &'a str,
    },
    CopyProxyUrl {
        client_id: &'a str,
    },
    CopyProxyCaPath {
        client_id: &'a str,
    },
    CopyProxyCommand {
        client_id: &'a str,
    },
    AddMcp {
        client_id: &'a str,
        server_id: &'a str,
    },
    ToggleMcp {
        client_id: &'a str,
        server_id: &'a str,
    },
    ToggleSkill {
        client_id: &'a str,
        skill: &'a str,
    },
    ToggleRateLimit {
        client_id: &'a str,
        index: usize,
    },
    ToggleFreeTier {
        client_id: &'a str,
    },
    ToggleDecisionRouting {
        client_id: &'a str,
    },
    ToggleCodingAgent {
        client_id: &'a str,
    },
    ToggleCatalogCompression {
        client_id: &'a str,
    },
    ToggleClientEnabled {
        client_id: &'a str,
    },
    UseReset {
        account_id: &'a str,
        offer_id: Option<&'a str>,
    },
    ToggleAutoReset {
        account_id: &'a str,
    },
    Navigate {
        event: &'static str,
        payload: serde_json::Value,
    },
    ShowWindow,
}

impl<'a> TrayAction<'a> {
    /// What a remote caller must hold to do this.
    pub(crate) fn grants(&self) -> &'static [Grant] {
        match self {
            Self::Navigate { .. } | Self::ShowWindow | Self::CopyClientId { .. } => &[],
            Self::CreateAndCopyApiKey
            | Self::CopyClientSecret { .. }
            | Self::CopyMcpUrl { .. }
            | Self::CopyProxyUrl { .. }
            | Self::CopyProxyCaPath { .. }
            | Self::CopyProxyCommand { .. } => &[Grant::Configuration, Grant::Secrets],
            Self::AddMcp { .. }
            | Self::ToggleMcp { .. }
            | Self::ToggleSkill { .. }
            | Self::ToggleRateLimit { .. }
            | Self::ToggleFreeTier { .. }
            | Self::ToggleDecisionRouting { .. }
            | Self::ToggleCatalogCompression { .. }
            | Self::ToggleClientEnabled { .. } => &[Grant::Configuration],
            Self::ToggleServer | Self::ToggleCodingAgent { .. } => &[Grant::Manage],
            Self::UseReset { .. } | Self::ToggleAutoReset { .. } => &[Grant::Providers],
        }
    }

    pub(crate) fn parse(id: &'a str) -> Option<Self> {
        let navigate = |event, payload: serde_json::Value| Self::Navigate { event, payload };
        let none = serde_json::Value::Null;
        Some(match id {
            "create_and_copy_api_key" => Self::CreateAndCopyApiKey,
            "toggle_server" => Self::ToggleServer,
            "open_mcp_servers_page" => navigate("open-mcp-servers-page", none),
            "open_skills_page" => navigate("open-skills-page", none),
            _ => {
                let rest = |prefix| id.strip_prefix(prefix);
                // Client ids are UUIDs, so the first `_` ends them.
                let pair = |prefix| rest(prefix)?.split_once('_');
                if let Some((_, server_id)) = pair("copy_mcp_url_") {
                    Self::CopyMcpUrl { server_id }
                } else if let Some((client_id, _)) = pair("copy_mcp_bearer_") {
                    Self::CopyClientSecret { client_id }
                } else if let Some((client_id, server_id)) = pair("add_mcp_") {
                    Self::AddMcp {
                        client_id,
                        server_id,
                    }
                } else if rest("health_issue_provider_").is_some() {
                    navigate("open-resources-tab", none)
                } else if let Some(server_id) = rest("health_issue_mcp_") {
                    navigate("open-mcp-server", server_id.into())
                } else if rest("usage_window_open__").is_some() {
                    navigate("open-usage-limits", none)
                } else if let Some(target) = rest("usage_reset_use__") {
                    // No offer when the provider gave a count only.
                    let (account_id, offer) = target.split_once('|').unwrap_or((target, ""));
                    Self::UseReset {
                        account_id,
                        offer_id: (!offer.is_empty()).then_some(offer),
                    }
                } else if let Some(account_id) = rest("usage_auto_reset__") {
                    Self::ToggleAutoReset { account_id }
                } else if let Some(key) = rest("tray_stats_open__") {
                    use lr_config::TraySource;
                    match TraySource::from_key(key) {
                        Some(TraySource::Client { id }) => navigate("open-client-tab", id.into()),
                        // Usage windows are shown on the Dashboard.
                        Some(TraySource::Usage { .. }) => navigate("open-usage-limits", none),
                        Some(TraySource::Provider { .. } | TraySource::Model { .. }) => {
                            navigate("open-resources-tab", none)
                        }
                        // The window already opens on the dashboard.
                        _ => Self::ShowWindow,
                    }
                } else if let Some(client_id) =
                    rest("open_client_models_").or(rest("prioritized_list_"))
                {
                    navigate("open-client-tab", format!("{client_id}|models").into())
                } else if let Some(client_id) = rest("open_client_settings_") {
                    navigate("open-client-tab", client_id.into())
                } else if let Some(target) = rest("toggle_rate_limit_") {
                    let (client_id, index) = target.split_once("__")?;
                    Self::ToggleRateLimit {
                        client_id,
                        index: index.parse().ok()?,
                    }
                } else if let Some(client_id) = rest("toggle_free_tier_") {
                    Self::ToggleFreeTier { client_id }
                } else if let Some(client_id) = rest("toggle_decision_routing_") {
                    Self::ToggleDecisionRouting { client_id }
                } else if let Some((client_id, server_id)) = pair("toggle_mcp_") {
                    Self::ToggleMcp {
                        client_id,
                        server_id,
                    }
                } else if let Some((client_id, skill)) = pair("toggle_skill_") {
                    Self::ToggleSkill { client_id, skill }
                } else if let Some(client_id) = rest("toggle_coding_agent_") {
                    Self::ToggleCodingAgent { client_id }
                } else if let Some(client_id) = rest("toggle_catalog_compression_") {
                    Self::ToggleCatalogCompression { client_id }
                } else if let Some(client_id) = rest("toggle_client_enabled_") {
                    Self::ToggleClientEnabled { client_id }
                } else if let Some(client_id) = rest("copy_client_id_") {
                    Self::CopyClientId { client_id }
                } else if let Some(client_id) = rest("copy_client_secret_") {
                    Self::CopyClientSecret { client_id }
                } else if let Some(client_id) = rest("copy_proxy_url_") {
                    Self::CopyProxyUrl { client_id }
                } else if let Some(client_id) = rest("copy_proxy_ca_") {
                    Self::CopyProxyCaPath { client_id }
                } else {
                    let client_id = rest("copy_proxy_cmd_")?;
                    Self::CopyProxyCommand { client_id }
                }
            }
        })
    }
}

/// Carry out a click on the tray menu item `id`. What the result asks for
/// (copying text, showing a page) is up to the UI that was clicked.
#[command]
pub async fn tray_menu_action(id: String, app: AppHandle) -> Result<TrayActionResult, String> {
    info!("Tray menu event: {id}");
    let Some(action) = TrayAction::parse(&id) else {
        return Err(format!("Unknown tray menu item: {id}"));
    };
    let app = &app;
    let done = TrayActionResult::default();
    Ok(match action {
        TrayAction::CreateAndCopyApiKey => {
            TrayActionResult::copy(handle_create_and_copy_api_key(app).await?)
        }
        TrayAction::CopyMcpUrl { server_id } => {
            TrayActionResult::copy(handle_copy_mcp_url(app, server_id).await?)
        }
        TrayAction::CopyClientSecret { client_id } => {
            TrayActionResult::copy(handle_copy_mcp_bearer(app, client_id).await?)
        }
        TrayAction::CopyClientId { client_id } => TrayActionResult::copy(client_id),
        TrayAction::CopyProxyUrl { client_id } => {
            TrayActionResult::copy(handle_copy_proxy_url(app, client_id).await?)
        }
        TrayAction::CopyProxyCaPath { client_id } => {
            TrayActionResult::copy(handle_copy_proxy_ca_path(app, client_id).await?)
        }
        TrayAction::CopyProxyCommand { client_id } => {
            TrayActionResult::copy(handle_copy_proxy_command(app, client_id).await?)
        }
        TrayAction::Navigate { event, payload } => TrayActionResult::navigate(event, payload),
        TrayAction::ShowWindow => TrayActionResult::show_window(),
        TrayAction::ToggleServer => {
            toggle_server(app).await?;
            done
        }
        TrayAction::AddMcp {
            client_id,
            server_id,
        } => {
            handle_add_mcp_to_client(app, client_id, server_id).await?;
            done
        }
        TrayAction::ToggleMcp {
            client_id,
            server_id,
        } => {
            handle_toggle_mcp_access(app, client_id, server_id).await?;
            done
        }
        TrayAction::ToggleSkill { client_id, skill } => {
            handle_toggle_skill_access(app, client_id, skill).await?;
            done
        }
        TrayAction::ToggleRateLimit { client_id, index } => {
            handle_toggle_rate_limit(app, client_id, index).await?;
            done
        }
        TrayAction::ToggleFreeTier { client_id } => {
            handle_toggle_free_tier(app, client_id).await?;
            done
        }
        TrayAction::ToggleDecisionRouting { client_id } => {
            handle_toggle_decision_routing(app, client_id).await?;
            done
        }
        TrayAction::ToggleCodingAgent { client_id } => {
            handle_toggle_coding_agent_access(app, client_id).await?;
            done
        }
        TrayAction::ToggleCatalogCompression { client_id } => {
            handle_toggle_catalog_compression(app, client_id).await?;
            done
        }
        TrayAction::ToggleClientEnabled { client_id } => {
            handle_toggle_client_enabled(app, client_id).await?;
            done
        }
        TrayAction::UseReset {
            account_id,
            offer_id,
        } => {
            let tracker = app
                .try_state::<Arc<lr_usage::UsageTracker>>()
                .ok_or("Usage tracking is not available")?;
            let redeemed = tracker.redeem_now(account_id, offer_id).await;
            rebuild_tray_menu(app)?;
            let event = redeemed.map_err(|e| format!("Usage reset failed: {e}"))?;
            info!("Usage reset for {account_id}: {}", event.outcome);
            done
        }
        TrayAction::ToggleAutoReset { account_id } => {
            let enabled = !app
                .state::<lr_config::ConfigManager>()
                .get()
                .usage_tracking
                .auto_reset_accounts
                .iter()
                .any(|a| a == account_id);
            let set = super::commands_usage::set_auto_reset(app, account_id, enabled).await;
            rebuild_tray_menu(app)?;
            set?;
            done
        }
    })
}

async fn toggle_server(app: &AppHandle) -> Result<(), String> {
    let manager = app.try_state::<Arc<ServerManager>>();
    match manager {
        // Stopping kills in-flight requests via the kill-switch.
        Some(manager) if matches!(manager.get_status(), ServerStatus::Running) => {
            manager.stop().await;
            Ok(())
        }
        // Startup owns what building the server takes; ask it to.
        _ => app
            .emit("server-restart-requested", ())
            .map_err(|e| e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: &str = "0a1b2c3d-0000-4000-8000-000000000000";

    #[test]
    fn ids_with_two_parts_split_after_the_client_id() {
        let id = format!("toggle_mcp_{CLIENT}_server_with_underscores");
        assert_eq!(
            TrayAction::parse(&id),
            Some(TrayAction::ToggleMcp {
                client_id: CLIENT,
                server_id: "server_with_underscores"
            })
        );
        let id = format!("toggle_rate_limit_{CLIENT}__2");
        assert_eq!(
            TrayAction::parse(&id),
            Some(TrayAction::ToggleRateLimit {
                client_id: CLIENT,
                index: 2
            })
        );
        assert_eq!(
            TrayAction::parse("usage_reset_use__openai:codex|offer"),
            Some(TrayAction::UseReset {
                account_id: "openai:codex",
                offer_id: Some("offer")
            })
        );
        assert_eq!(
            TrayAction::parse("usage_reset_use__openai:codex"),
            Some(TrayAction::UseReset {
                account_id: "openai:codex",
                offer_id: None
            })
        );
    }

    #[test]
    fn clicks_that_open_a_page_name_its_event() {
        let page = |id: &str| match TrayAction::parse(id) {
            Some(TrayAction::Navigate { event, payload }) => (event, payload),
            other => panic!("{id}: {other:?}"),
        };
        assert_eq!(
            page("prioritized_list_c1"),
            ("open-client-tab", "c1|models".into())
        );
        assert_eq!(
            page("open_client_settings_c1"),
            ("open-client-tab", "c1".into())
        );
        assert_eq!(
            page("health_issue_mcp_s1"),
            ("open-mcp-server", "s1".into())
        );
        assert_eq!(
            page("tray_stats_open__client:c1"),
            ("open-client-tab", "c1".into())
        );
        assert_eq!(
            TrayAction::parse("tray_stats_open__all"),
            Some(TrayAction::ShowWindow)
        );
    }

    #[test]
    fn ids_the_ui_handles_itself_are_unknown() {
        for id in [
            "quit",
            "open_dashboard",
            "update_and_restart",
            "firewall_open_1",
        ] {
            assert_eq!(TrayAction::parse(id), None, "{id}");
        }
    }
}
