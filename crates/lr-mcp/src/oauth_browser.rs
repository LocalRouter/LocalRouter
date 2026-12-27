//! Browser-based OAuth 2.0 authorization code flow for MCP servers
//!
//! Manages user-interactive OAuth flows (GitHub, GitLab, etc.) where the user
//! completes authentication in their browser. Uses PKCE for security and integrates
//! with the existing McpOAuthManager for token storage and refresh.
//!
//! This module now uses the unified oauth_browser module for the core OAuth flow,
//! while maintaining backward compatibility with the original MCP OAuth API.

use crate::oauth::McpOAuthManager;
use lr_api_keys::{CachedKeychain, KeychainStorage};
use lr_config::McpAuthConfig;
use lr_oauth::browser::{FlowId, OAuthFlowConfig, OAuthFlowManager, OAuthFlowResult};
use lr_types::{AppError, AppResult};
use parking_lot::RwLock;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{error, info};

/// Manager for browser-based OAuth flows
pub struct McpOAuthBrowserManager {
    /// Unified OAuth flow manager
    flow_manager: Arc<OAuthFlowManager>,

    /// OAuth manager for token storage/refresh
    oauth_manager: Arc<McpOAuthManager>,

    /// Where the client secrets of servers are stored
    keychain: CachedKeychain,

    /// Map server_id -> flow_id for tracking active flows
    server_flows: Arc<RwLock<HashMap<String, FlowId>>>,
}

/// Result of starting a browser OAuth flow
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthBrowserFlowResult {
    /// URL to open in browser
    pub auth_url: String,

    /// Expected callback URI
    pub redirect_uri: String,

    /// CSRF state parameter (for debug/verification)
    pub state: String,
}

/// Status of an OAuth browser flow
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum OAuthBrowserFlowStatus {
    /// Still waiting for user to complete authorization
    Pending,

    /// Successfully completed
    Success {
        /// Seconds until token expires
        expires_in: i64,
    },

    /// Failed with error
    Error {
        /// Error message
        message: String,
    },

    /// Timed out after 5 minutes
    Timeout,
}

impl McpOAuthBrowserManager {
    /// Create a new OAuth browser manager
    pub fn new(keychain: CachedKeychain, oauth_manager: Arc<McpOAuthManager>) -> Self {
        Self {
            flow_manager: Arc::new(OAuthFlowManager::new(keychain.clone())),
            keychain,
            oauth_manager,
            server_flows: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Start a browser-based OAuth flow
    ///
    /// # Arguments
    /// * `server_id` - MCP server ID
    /// * `auth_config` - OAuth browser authentication configuration
    ///
    /// # Returns
    /// * Flow result with authorization URL to open in browser
    pub async fn start_browser_flow(
        &self,
        server_id: &str,
        auth_config: &McpAuthConfig,
        resource_url: Option<&str>,
    ) -> AppResult<OAuthBrowserFlowResult> {
        // Extract OAuth browser config
        let (client_id, auth_url, token_url, scopes, redirect_uri, issuer) = match auth_config {
            McpAuthConfig::OAuthBrowser {
                client_id,
                auth_url,
                token_url,
                scopes,
                redirect_uri,
                issuer,
                ..
            } => (
                client_id.clone(),
                auth_url.clone(),
                token_url.clone(),
                scopes.clone(),
                redirect_uri.clone(),
                issuer.clone(),
            ),
            _ => {
                return Err(AppError::Mcp(
                    "Invalid auth config type, expected OAuthBrowser".to_string(),
                ))
            }
        };

        // Only a flow the user can still complete stands in the way. One that
        // ended without its UI asking again (closed, or it gave up) does not.
        let existing = self.server_flows.read().get(server_id).copied();
        if let Some(flow_id) = existing {
            if matches!(
                self.flow_manager.poll_status(flow_id),
                Ok(OAuthFlowResult::Pending { .. } | OAuthFlowResult::ExchangingToken)
            ) {
                return Err(AppError::Mcp(format!(
                    "OAuth flow already in progress for server: {}",
                    server_id
                )));
            }
            self.forget_flow(server_id, flow_id);
        }

        // Parse port from redirect URI
        let callback_port = Self::parse_port(&redirect_uri)?;

        // Bind credentials to the authorization server (SEP-2352): if this
        // server's auth server changed since tokens were last cached, the
        // stale credentials are dropped before the new flow starts.
        let issuer_identity = issuer.clone().unwrap_or_else(|| token_url.clone());
        self.oauth_manager
            .enforce_issuer_binding(server_id, &issuer_identity);

        info!(
            "Starting browser OAuth flow for server {}: {}",
            server_id, redirect_uri
        );

        let mut resource_params = HashMap::new();
        if let Some(resource) = resource_url {
            let mut resource = Url::parse(resource)
                .map_err(|e| AppError::Mcp(format!("Invalid MCP resource URL: {e}")))?;
            resource.set_query(None);
            resource.set_fragment(None);
            resource_params.insert("resource".to_string(), resource.to_string());
        }
        let client_secret = if let McpAuthConfig::OAuthBrowser {
            client_secret_ref, ..
        } = auth_config
        {
            self.keychain
                .get(lr_config::MCP_KEYRING_SERVICE, client_secret_ref)?
                .filter(|secret| !secret.is_empty())
        } else {
            None
        };

        // Create unified OAuth flow config
        let config = OAuthFlowConfig {
            client_id,
            client_secret,
            auth_url,
            token_url,
            scopes,
            redirect_uri: redirect_uri.clone(),
            callback_port,
            keychain_service: "LocalRouter-McpServerTokens".to_string(),
            account_id: server_id.to_string(),
            extra_auth_params: resource_params.clone(),
            extra_token_params: resource_params,
            expected_issuer: issuer,
        };

        // Start flow via unified manager
        let start_result = self.flow_manager.start_flow(config).await?;
        // Explicit reauthentication invalidates the previous grant before the
        // new browser flow can commit. An old in-flight refresh cannot replace
        // the new login or restore revoked credentials afterwards.
        self.oauth_manager.clear_token(server_id);

        // Track flow_id for this server
        self.server_flows
            .write()
            .insert(server_id.to_string(), start_result.flow_id);

        // Return in MCP format (unchanged public API)
        Ok(OAuthBrowserFlowResult {
            auth_url: start_result.auth_url,
            redirect_uri,
            state: start_result.state,
        })
    }

    /// Stop tracking `flow_id`, unless a newer flow of the server took its
    /// place.
    fn forget_flow(&self, server_id: &str, flow_id: FlowId) {
        let mut server_flows = self.server_flows.write();
        if server_flows.get(server_id) == Some(&flow_id) {
            server_flows.remove(server_id);
        }
    }

    /// Parse port from redirect URI
    fn parse_port(redirect_uri: &str) -> AppResult<u16> {
        let url = Url::parse(redirect_uri)
            .map_err(|e| AppError::Mcp(format!("Invalid redirect URI: {}", e)))?;

        url.port()
            .or_else(|| {
                // Default ports
                match url.scheme() {
                    "http" => Some(80),
                    "https" => Some(443),
                    _ => None,
                }
            })
            .ok_or_else(|| AppError::Mcp("Could not determine port from redirect URI".to_string()))
    }

    /// Poll the status of an OAuth browser flow
    ///
    /// # Arguments
    /// * `server_id` - MCP server ID
    ///
    /// # Returns
    /// * Current flow status
    pub fn poll_flow_status(&self, server_id: &str) -> AppResult<OAuthBrowserFlowStatus> {
        let flow_id = self
            .server_flows
            .read()
            .get(server_id)
            .copied()
            .ok_or_else(|| AppError::Mcp(format!("No active flow for server: {}", server_id)))?;

        // The flow manager decides when a flow timed out
        let status = match self.flow_manager.poll_status(flow_id)? {
            OAuthFlowResult::Pending { .. } | OAuthFlowResult::ExchangingToken => {
                return Ok(OAuthBrowserFlowStatus::Pending);
            }
            OAuthFlowResult::Success { tokens } => {
                // Update OAuth manager's token cache
                if let Err(e) = self.oauth_manager.update_token_cache(
                    server_id,
                    &tokens.access_token,
                    tokens.expires_at,
                ) {
                    error!("Failed to update token cache: {}", e);
                }
                OAuthBrowserFlowStatus::Success {
                    expires_in: tokens.expires_in.unwrap_or(3600),
                }
            }
            OAuthFlowResult::Error { message } => OAuthBrowserFlowStatus::Error { message },
            OAuthFlowResult::Timeout => OAuthBrowserFlowStatus::Timeout,
            OAuthFlowResult::Cancelled => OAuthBrowserFlowStatus::Error {
                message: "Flow cancelled".to_string(),
            },
        };
        self.forget_flow(server_id, flow_id);
        Ok(status)
    }

    /// Cancel an active OAuth browser flow
    ///
    /// # Arguments
    /// * `server_id` - MCP server ID
    pub fn cancel_flow(&self, server_id: &str) -> AppResult<()> {
        let mut server_flows = self.server_flows.write();

        if let Some(flow_id) = server_flows.remove(server_id) {
            self.flow_manager.cancel_flow(flow_id)?;
            info!("Cancelled OAuth flow for server: {}", server_id);
            Ok(())
        } else {
            Err(AppError::Mcp(format!(
                "No active flow to cancel for server: {}",
                server_id
            )))
        }
    }

    /// Revoke OAuth tokens for a server
    ///
    /// # Arguments
    /// * `server_id` - MCP server ID
    pub fn revoke_tokens(&self, server_id: &str) -> AppResult<()> {
        // Clear from OAuth manager cache
        self.oauth_manager.clear_token(server_id);

        info!("Revoked OAuth tokens for server: {}", server_id);

        Ok(())
    }

    /// Check if a server has valid authentication
    ///
    /// # Arguments
    /// * `server_id` - MCP server ID
    ///
    /// # Returns
    /// * `true` if server has valid token
    pub async fn has_valid_auth(&self, server_id: &str) -> bool {
        self.oauth_manager
            .get_cached_token(server_id)
            .await
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A manager whose sign-ins time out after `timeout`, without network or
    /// system keychain, and the config of a server that signs in with it.
    fn manager_with_timeout(timeout: Duration) -> (McpOAuthBrowserManager, McpAuthConfig) {
        let keychain = CachedKeychain::new(Arc::new(lr_api_keys::MockKeychain::new()));
        let manager = McpOAuthBrowserManager {
            flow_manager: Arc::new(OAuthFlowManager::with_timeout(keychain.clone(), timeout)),
            oauth_manager: Arc::new(McpOAuthManager::new_with_keychain(keychain.clone())),
            keychain,
            server_flows: Arc::default(),
        };
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let auth = McpAuthConfig::OAuthBrowser {
            client_id: "client".into(),
            client_secret_ref: "secret".into(),
            auth_url: "https://auth.invalid/authorize".into(),
            token_url: "https://auth.invalid/token".into(),
            scopes: vec![],
            redirect_uri: format!("http://localhost:{port}/callback"),
            issuer: None,
        };
        (manager, auth)
    }

    /// Start a sign-in, waiting for the callback port if the previous one is
    /// only just closing it.
    async fn start(manager: &McpOAuthBrowserManager, auth: &McpAuthConfig) {
        for _ in 0..100 {
            match manager.start_browser_flow("srv", auth, None).await {
                Ok(_) => return,
                Err(e) => assert!(!e.to_string().contains("already in progress"), "{e}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the callback port was never released");
    }

    #[tokio::test]
    async fn a_sign_in_can_be_started_again_after_it_timed_out() {
        let (manager, auth) = manager_with_timeout(Duration::from_millis(100));
        start(&manager, &auth).await;
        let again = manager.start_browser_flow("srv", &auth, None).await;
        assert!(
            again
                .unwrap_err()
                .to_string()
                .contains("already in progress"),
            "a live sign-in is not replaced"
        );

        // The dialog polls until it hears of the timeout, and stops
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(
                manager.poll_flow_status("srv").unwrap(),
                OAuthBrowserFlowStatus::Timeout
            ) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the flow times out");
        start(&manager, &auth).await;

        // Nobody polls this one: the UI is gone
        tokio::time::sleep(Duration::from_millis(300)).await;
        start(&manager, &auth).await;
    }

    #[test]
    fn a_late_poll_does_not_drop_a_newer_flow() {
        let (manager, _) = manager_with_timeout(Duration::from_secs(300));
        let newer = FlowId::new();
        manager.server_flows.write().insert("srv".into(), newer);
        manager.forget_flow("srv", FlowId::new());
        assert_eq!(manager.server_flows.read().get("srv"), Some(&newer));
        manager.forget_flow("srv", newer);
        assert!(manager.server_flows.read().is_empty());
    }

    #[test]
    fn test_parse_port() {
        assert_eq!(
            McpOAuthBrowserManager::parse_port("http://localhost:8080/callback").unwrap(),
            8080
        );
        assert_eq!(
            McpOAuthBrowserManager::parse_port("http://127.0.0.1:1455/callback").unwrap(),
            1455
        );
        assert_eq!(
            McpOAuthBrowserManager::parse_port("http://localhost/callback").unwrap(),
            80
        );
        assert_eq!(
            McpOAuthBrowserManager::parse_port("https://localhost/callback").unwrap(),
            443
        );
    }

    #[test]
    fn test_flow_status_serialization() {
        let status = OAuthBrowserFlowStatus::Success { expires_in: 3600 };
        let json = serde_json::to_string(&status).unwrap();
        assert!(json.contains("Success"));
        assert!(json.contains("3600"));

        let error_status = OAuthBrowserFlowStatus::Error {
            message: "Test error".to_string(),
        };
        let json = serde_json::to_string(&error_status).unwrap();
        assert!(json.contains("Error"));
        assert!(json.contains("Test error"));
    }
}
