//! Decides which clients may use the references to passwords that others got.

use std::sync::Arc;

use lr_config::{ConfigManager, McpMode};
use lr_secret_scanner::known::KnownSecrets;
use lr_secret_scanner::placeholders::Sharing;

use super::server::GET_ITEM;

pub(super) struct ByPermission {
    pub config: ConfigManager,
    pub known: Arc<KnownSecrets>,
}

impl Sharing for ByPermission {
    fn shares(&self, client: &str, secret: &str) -> bool {
        let config = self.config.get();
        let Some(client) = config.clients.iter().find(|c| c.id == client) else {
            return false;
        };
        let sources = match self.known.sources_of(secret) {
            Ok(sources) => sources,
            Err(error) => {
                tracing::warn!("It is not known whose password this is: {error}");
                return false;
            }
        };
        sources.iter().any(|source| {
            let manager = config.password_manager(source);
            // Permissions are about MCP. A client without it has none to set.
            manager.is_some_and(|manager| manager.enabled)
                && (client.mcp_mode == McpMode::Off
                    || client
                        .mcp_permissions
                        .resolve_tool(source, GET_ITEM)
                        .is_enabled())
        })
    }
}
