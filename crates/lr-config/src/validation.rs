//! Configuration validation

#![allow(deprecated)]

use super::{
    AppConfig, LlmMode, McpAuthConfig, McpMode, McpServerConfig, McpTransportConfig,
    ProviderConfig, CLIENT_KEYRING_SERVICE,
};
use lr_api_keys::keychain_trait::KeychainStorage;
use lr_api_keys::CachedKeychain;
use lr_types::{AppError, AppResult};
use std::collections::HashSet;

/// LocalRouter client API keys start with this prefix
const LOCALROUTER_KEY_PREFIX: &str = "lr-";
/// LocalRouter client API keys are exactly this length
const LOCALROUTER_KEY_LENGTH: usize = 46;

/// Quick check if an API key looks like a LocalRouter client key format.
/// Used as a fast filter before checking against actual keychain secrets.
fn looks_like_localrouter_key(api_key: &str) -> bool {
    api_key.starts_with(LOCALROUTER_KEY_PREFIX) && api_key.len() == LOCALROUTER_KEY_LENGTH
}

/// Validate the entire configuration
pub fn validate_config(config: &AppConfig) -> AppResult<()> {
    for client in &config.clients {
        if client.security.privacy.restricted()
            && (client.llm_mode != crate::LlmMode::Gateway || client.is_mcp_via_llm())
        {
            return Err(AppError::Config(format!("Client '{}': restricted privacy requires native gateway mode without automatic MCP", client.name)));
        }
        client
            .security
            .validate()
            .map_err(|message| AppError::Config(format!("Client '{}': {message}", client.name)))?;
    }
    // Validate server configuration
    validate_server_config(config)?;
    config.control.validate()?;

    // Validate providers
    validate_providers(&config.providers)?;

    // Validate providers are not self-referential (pointing back to LocalRouter)
    validate_providers_not_self_referential(config)?;

    // Validate strategies
    validate_strategies(config)?;
    config
        .validate_routing_profiles()
        .map_err(AppError::Config)?;

    // Validate cross-references
    validate_cross_references(config)?;

    // Validate client strategy references
    validate_client_strategy_refs(config)?;

    // Validate client LLM/MCP mode combinations
    validate_client_modes(config)?;

    // Validate health check bounds
    validate_health_check_config(config)?;

    // Validate guardrails bounds
    validate_guardrails_config(config)?;

    // Validate MCP server configurations
    validate_mcp_servers(&config.mcp_servers)?;

    Ok(())
}

/// Validate health check configuration bounds
fn validate_health_check_config(config: &AppConfig) -> AppResult<()> {
    if config.health_check.timeout_secs < 1 || config.health_check.timeout_secs > 300 {
        return Err(AppError::Config(
            "Health check timeout must be between 1 and 300 seconds".to_string(),
        ));
    }

    if config.health_check.interval_secs < 1 {
        return Err(AppError::Config(
            "Health check interval must be at least 1 second".to_string(),
        ));
    }

    Ok(())
}

/// Validate guardrails configuration bounds
fn validate_guardrails_config(config: &AppConfig) -> AppResult<()> {
    let g = &config.guardrails;

    if !(0.0..=1.0).contains(&g.default_confidence_threshold) {
        return Err(AppError::Config(format!(
            "Guardrails default_confidence_threshold must be between 0.0 and 1.0, got {}",
            g.default_confidence_threshold
        )));
    }

    Ok(())
}

/// The addresses of a listener: each once, and "all" only on its own.
pub(crate) fn listen_ips<'a>(
    hosts: impl Iterator<Item = &'a str>,
) -> AppResult<Vec<std::net::IpAddr>> {
    let mut ips = Vec::new();
    for host in hosts {
        let ip = host
            .parse::<std::net::IpAddr>()
            .map_err(|_| AppError::Config(format!("Invalid server listen address: {host}")))?
            .to_canonical();
        if ips.contains(&ip) {
            return Err(AppError::Config(format!(
                "Duplicate server listen address: {host}"
            )));
        }
        ips.push(ip);
    }
    if ips.len() > 1 && ips.iter().any(|ip| ip.is_unspecified()) {
        return Err(AppError::Config(
            "All Interfaces must be selected on its own".to_string(),
        ));
    }
    Ok(ips)
}

/// Validate server configuration
fn validate_server_config(config: &AppConfig) -> AppResult<()> {
    let server = &config.server;

    // Validate host is not empty
    if server.host.is_empty() {
        return Err(AppError::Config("Server host cannot be empty".to_string()));
    }

    if !server.additional_hosts.is_empty() {
        listen_ips(server.listen_hosts())?;
    }

    if let crate::GatewayTlsConfig::Pem {
        certificate_path,
        private_key_path,
        ..
    } = &server.tls
    {
        if !certificate_path.is_absolute() || !private_key_path.is_absolute() {
            return Err(AppError::Config(
                "Choose absolute paths for the HTTPS certificate and private key".to_string(),
            ));
        }
        if !matches!(server.host.as_str(), "127.0.0.1" | "0.0.0.0") {
            return Err(AppError::Config(
                "Keep Loopback as the primary address (or select All Interfaces) when HTTPS is enabled so desktop connections can use local HTTP".to_string(),
            ));
        }
    }

    // Validate port is in valid range (1-65535)
    if server.port == 0 {
        return Err(AppError::Config(
            "Server port must be greater than 0".to_string(),
        ));
    }

    if !(crate::MIN_REQUEST_BODY_BYTES..=crate::MAX_REQUEST_BODY_BYTES)
        .contains(&server.max_request_body_bytes)
    {
        return Err(AppError::Config(format!(
            "Server request body limit must be between {} MiB and {} MiB",
            crate::MIN_REQUEST_BODY_BYTES / (1024 * 1024),
            crate::MAX_REQUEST_BODY_BYTES / (1024 * 1024)
        )));
    }

    const MIB: u64 = 1024 * 1024;
    if !(crate::MIN_LARGE_BODY_THRESHOLD_BYTES..=crate::MAX_LARGE_BODY_THRESHOLD_BYTES)
        .contains(&server.large_body_threshold_bytes)
    {
        return Err(AppError::Config(format!(
            "Large request threshold must be between {} MiB and {} MiB",
            crate::MIN_LARGE_BODY_THRESHOLD_BYTES / MIB,
            crate::MAX_LARGE_BODY_THRESHOLD_BYTES / MIB
        )));
    }
    if !(crate::MIN_LARGE_BODY_BUDGET_BYTES..=crate::MAX_LARGE_BODY_BUDGET_BYTES)
        .contains(&server.large_body_budget_bytes)
    {
        return Err(AppError::Config(format!(
            "Large request memory budget must be between {} MiB and {} MiB",
            crate::MIN_LARGE_BODY_BUDGET_BYTES / MIB,
            crate::MAX_LARGE_BODY_BUDGET_BYTES / MIB
        )));
    }
    if server.large_body_budget_bytes < server.large_body_threshold_bytes {
        return Err(AppError::Config(
            "Large request memory budget must be at least the large request threshold".to_string(),
        ));
    }
    if server.large_body_wait_ms > crate::MAX_LARGE_BODY_WAIT_MS {
        return Err(AppError::Config(format!(
            "Large request wait must be at most {} seconds",
            crate::MAX_LARGE_BODY_WAIT_MS / 1000
        )));
    }

    Ok(())
}

/// Validate providers
fn validate_providers(providers: &[ProviderConfig]) -> AppResult<()> {
    // Empty providers list is allowed - user may want to start fresh
    // and add providers later through the UI

    let mut names = HashSet::new();
    for provider in providers {
        // Validate name is not empty or whitespace-only (check before duplicate check)
        if provider.name.trim().is_empty() {
            return Err(AppError::Config(
                "Provider name cannot be empty".to_string(),
            ));
        }

        // Check for duplicate provider names
        if !names.insert(&provider.name) {
            return Err(AppError::Config(format!(
                "Duplicate provider name: {}",
                provider.name
            )));
        }

        // Validate provider_config format if present
        // Note: Each provider is responsible for validating its own configuration structure
        // We only do basic checks here to ensure the JSON is valid (already validated by serde)
        if let Some(config) = &provider.provider_config {
            // Check that it's an object (not a primitive)
            if !config.is_object() {
                return Err(AppError::Config(format!(
                    "Provider '{}' config must be a JSON object, not a primitive value",
                    provider.name
                )));
            }
        }
    }

    Ok(())
}

/// Validate that no provider is configured with a LocalRouter client API key.
/// This prevents accidental self-referential configurations that would cause request loops.
fn validate_providers_not_self_referential(config: &AppConfig) -> AppResult<()> {
    // Collect provider API keys that look like LocalRouter keys (fast filter)
    let suspect_keys: Vec<(&str, &str)> = config
        .providers
        .iter()
        .filter_map(|provider| {
            let api_key = provider
                .provider_config
                .as_ref()
                .and_then(|c| c.get("api_key"))
                .and_then(|v| v.as_str())?;

            if looks_like_localrouter_key(api_key) {
                Some((provider.name.as_str(), api_key))
            } else {
                None
            }
        })
        .collect();

    // If no suspect keys, we're done
    if suspect_keys.is_empty() {
        return Ok(());
    }

    // Get keychain to check actual client secrets
    let keychain = match CachedKeychain::auto() {
        Ok(k) => k,
        Err(e) => {
            // If we can't access keychain, log warning but don't fail validation
            tracing::warn!(
                "Could not access keychain to validate provider API keys: {}",
                e
            );
            return Ok(());
        }
    };

    // Collect actual client secrets from keychain
    let client_secrets: HashSet<String> = config
        .clients
        .iter()
        .filter_map(|client| {
            keychain
                .get(CLIENT_KEYRING_SERVICE, &client.id)
                .ok()
                .flatten()
        })
        .collect();

    // Check if any suspect provider key matches an actual client secret
    for (provider_name, api_key) in suspect_keys {
        if client_secrets.contains(api_key) {
            return Err(AppError::Config(format!(
                "Provider '{}' is configured with a LocalRouter client API key. \
                 This would create a request loop. Use an external provider's API key instead.",
                provider_name
            )));
        }
    }

    Ok(())
}

/// Validate strategies
fn validate_strategies(config: &AppConfig) -> AppResult<()> {
    // Check for duplicate strategy IDs
    let mut ids = HashSet::new();
    for strategy in &config.strategies {
        strategy
            .response_cache
            .validate()
            .map_err(AppError::Config)?;
        if !ids.insert(&strategy.id) {
            return Err(AppError::Config(format!(
                "Duplicate strategy ID: {}",
                strategy.id
            )));
        }

        // Validate ID is not empty or whitespace-only
        if strategy.id.trim().is_empty() {
            return Err(AppError::Config("Strategy ID cannot be empty".to_string()));
        }

        // Validate name is not empty or whitespace-only
        if strategy.name.trim().is_empty() {
            return Err(AppError::Config(
                "Strategy name cannot be empty".to_string(),
            ));
        }

        // Check parent references point to existing clients
        if let Some(parent_id) = &strategy.parent {
            if !config.clients.iter().any(|c| c.id == *parent_id) {
                // Auto-clear orphaned parent references instead of failing
                // This is handled during load, but we log a warning
                tracing::warn!(
                    "Strategy '{}' references non-existent parent client '{}' - will be auto-cleared",
                    strategy.name, parent_id
                );
            }
        }

        // Validate rate limits
        for limit in &strategy.rate_limits {
            if limit.value <= 0.0 || !limit.value.is_finite() {
                return Err(AppError::Config(format!(
                    "Strategy '{}' has invalid rate limit value: {}",
                    strategy.name, limit.value
                )));
            }
        }

        strategy
            .route_versions
            .validate()
            .map_err(AppError::Config)?;
        // Validate auto config if present
        if let Some(auto_config) = &strategy.auto_config {
            auto_config
                .session_routing
                .validate()
                .map_err(AppError::Config)?;
            auto_config
                .adaptive_routing
                .validate()
                .map_err(AppError::Config)?;
            if let Some(policy) = &auto_config.routing_policy {
                policy.validate().map_err(AppError::Config)?;
            }
            // Allow empty prioritized_models - router will handle error at runtime

            // Check no overlap between prioritized and available
            for model in &auto_config.prioritized_models {
                if auto_config.available_models.contains(model) {
                    return Err(AppError::Config(format!(
                        "Strategy '{}' has model {:?} in both prioritized and available lists",
                        strategy.name, model
                    )));
                }
            }
        }
    }

    Ok(())
}

/// Validate client strategy references
fn validate_client_strategy_refs(config: &AppConfig) -> AppResult<()> {
    // Check all client.strategy_id references exist
    for client in &config.clients {
        if !config.strategies.iter().any(|s| s.id == client.strategy_id) {
            return Err(AppError::Config(format!(
                "Client '{}' references non-existent strategy '{}'",
                client.name, client.strategy_id
            )));
        }
    }
    Ok(())
}

/// Validate the LLM/MCP mode combination for every client.
///
/// The two axes are independent, but not every combination is legal:
/// - at least one axis must be enabled;
/// - MCP-via-LLM requires the native LLM gateway (it can't inject tools into
///   proxied traffic — passive proxy doesn't rewrite);
/// - the active rewrite proxy is not implemented yet.
fn validate_client_modes(config: &AppConfig) -> AppResult<()> {
    for client in &config.clients {
        if client.llm_mode == LlmMode::Off && client.mcp_mode == McpMode::Off {
            return Err(AppError::Config(format!(
                "Client '{}' has both LLM and MCP disabled — enable at least one",
                client.name
            )));
        }

        if client.mcp_mode == McpMode::ViaLlm && client.llm_mode != LlmMode::Gateway {
            return Err(AppError::Config(format!(
                "Client '{}' uses MCP via LLM, which requires the LLM gateway mode \
                 (it is incompatible with the inspection proxy)",
                client.name
            )));
        }

        if client.llm_mode == LlmMode::ReverseProxy {
            let Some(rp) = client.reverse_proxy.as_ref() else {
                return Err(AppError::Config(format!(
                    "Client '{}' uses the reverse proxy but has no reverse-proxy \
                     configuration (listen port + upstream URL)",
                    client.name
                )));
            };
            if rp.listen_port == 0 {
                return Err(AppError::Config(format!(
                    "Client '{}' has an invalid reverse-proxy listen port (0)",
                    client.name
                )));
            }
            if rp.upstream_url.trim().is_empty() {
                return Err(AppError::Config(format!(
                    "Client '{}' has an empty reverse-proxy upstream URL",
                    client.name
                )));
            }
            if !rp.upstream_url.starts_with("http://") && !rp.upstream_url.starts_with("https://") {
                return Err(AppError::Config(format!(
                    "Client '{}' reverse-proxy upstream URL must start with http:// or https:// \
                     (got '{}')",
                    client.name, rp.upstream_url
                )));
            }
            // Forwarding to our own listener would loop every request back into
            // itself until something runs out. The provider has to have moved.
            if upstream_is_self(rp) {
                return Err(AppError::Config(format!(
                    "Client '{}' reverse-proxy upstream '{}' is the same address it listens on \
                     ({}:{}) — the wrapped provider must move to a different port",
                    client.name, rp.upstream_url, rp.listen_host, rp.listen_port
                )));
            }
        }
    }

    validate_reverse_proxy_ports(config)?;
    Ok(())
}

/// Whether a reverse-proxy binding forwards to itself: same port, and a host
/// that resolves to the same interface. `localhost` and `127.0.0.1` are treated
/// as the same place, because they are the two spellings users actually mix.
fn upstream_is_self(rp: &crate::ClientReverseProxy) -> bool {
    let authority = rp
        .upstream_base()
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(rp.upstream_base());
    let authority = authority.split('/').next().unwrap_or_default();
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => match p.parse::<u16>() {
            Ok(port) => (h, port),
            // Unparseable port: not provably a loop, and the URL check above
            // already rejects the malformed shapes we care about.
            Err(_) => return false,
        },
        None => return false,
    };
    if port != rp.listen_port {
        return false;
    }
    let same_host = |a: &str, b: &str| {
        let norm = |h: &str| match h.trim().trim_matches(|c| c == '[' || c == ']') {
            "localhost" | "127.0.0.1" | "::1" | "0.0.0.0" => "loopback".to_string(),
            other => other.to_ascii_lowercase(),
        };
        norm(a) == norm(b)
    };
    same_host(host, &rp.listen_host)
}

/// A reverse-proxy listener owns a real local port, so it must not collide with
/// LocalRouter's own listeners or with another client's binding. Only enabled
/// clients are considered — a disabled client never binds.
fn validate_reverse_proxy_ports(config: &AppConfig) -> AppResult<()> {
    let mut seen: Vec<(u16, &str)> = Vec::new();
    for client in &config.clients {
        if !client.enabled {
            continue;
        }
        let Some(rp) = client.active_reverse_proxy() else {
            continue;
        };
        if rp.listen_port == config.server.port {
            return Err(AppError::Config(format!(
                "Client '{}' reverse-proxy port {} collides with the LocalRouter server port",
                client.name, rp.listen_port
            )));
        }
        if rp.listen_port == config.proxy.port {
            return Err(AppError::Config(format!(
                "Client '{}' reverse-proxy port {} collides with the HTTPS inspection proxy port",
                client.name, rp.listen_port
            )));
        }
        if let Some((_, other)) = seen.iter().find(|(p, _)| *p == rp.listen_port) {
            return Err(AppError::Config(format!(
                "Clients '{}' and '{other}' both bind reverse-proxy port {}",
                client.name, rp.listen_port
            )));
        }
        seen.push((rp.listen_port, &client.name));
    }
    Ok(())
}

/// Validate MCP server configurations
fn validate_mcp_servers(servers: &[McpServerConfig]) -> AppResult<()> {
    for server in servers {
        if server.id.trim().is_empty() {
            return Err(AppError::Config(
                "MCP server ID cannot be empty".to_string(),
            ));
        }

        match &server.transport_config {
            McpTransportConfig::HttpSse { url, .. }
            | McpTransportConfig::Sse { url, .. }
            | McpTransportConfig::WebSocket { url, .. } => {
                // Validate URL is not empty
                let trimmed = url.trim();
                if trimmed.is_empty() {
                    return Err(AppError::Config(format!(
                        "MCP server '{}': URL cannot be empty",
                        server.id
                    )));
                }

                // Validate URL scheme is http or https (or ws/wss for WebSocket)
                let allowed_schemes: &[&str] = if matches!(
                    &server.transport_config,
                    McpTransportConfig::WebSocket { .. }
                ) {
                    &["http://", "https://", "ws://", "wss://"]
                } else {
                    &["http://", "https://"]
                };

                let has_valid_scheme = allowed_schemes
                    .iter()
                    .any(|scheme| trimmed.to_lowercase().starts_with(scheme));

                if !has_valid_scheme {
                    return Err(AppError::Config(format!(
                        "MCP server '{}': URL must start with {} (got '{}')",
                        server.id,
                        allowed_schemes.join(" or "),
                        trimmed
                    )));
                }
            }
            McpTransportConfig::Stdio { command, cwd, .. } => {
                if command.trim().is_empty() {
                    return Err(AppError::Config(format!(
                        "MCP server '{}': command cannot be empty",
                        server.id
                    )));
                }
                // A relative working directory would resolve against LocalRouter's
                // own CWD (`/` on a GUI launch), which is exactly the ambiguity the
                // setting exists to remove — require an absolute path or `~`.
                if let Some(dir) = cwd {
                    let trimmed = dir.trim();
                    if !trimmed.is_empty()
                        && !trimmed.starts_with('~')
                        && !std::path::Path::new(trimmed).is_absolute()
                    {
                        return Err(AppError::Config(format!(
                            "MCP server '{}': working directory must be an absolute path or start with '~' (got '{}')",
                            server.id, trimmed
                        )));
                    }
                }
            }
        }

        // Validate OAuth redirect_uri if present
        if let Some(McpAuthConfig::OAuthBrowser { redirect_uri, .. }) = &server.auth_config {
            let uri_lower = redirect_uri.to_lowercase();
            if !uri_lower.starts_with("http://localhost")
                && !uri_lower.starts_with("http://127.0.0.1")
                && !uri_lower.starts_with("http://[::1]")
            {
                return Err(AppError::Config(format!(
                    "MCP server '{}': OAuth redirect_uri must use localhost (http://localhost or http://127.0.0.1), got '{}'",
                    server.id, redirect_uri
                )));
            }
        }
    }
    Ok(())
}

/// Validate cross-references between configuration objects
fn validate_cross_references(config: &AppConfig) -> AppResult<()> {
    // Build set of provider names
    let provider_names: HashSet<&str> = config.providers.iter().map(|p| p.name.as_str()).collect();

    // Validate strategy model_permissions reference valid providers
    for strategy in &config.strategies {
        for provider in strategy.model_permissions.providers.keys() {
            if !provider_names.contains(provider.as_str()) {
                tracing::warn!(
                    "Strategy '{}' references provider '{}' in model_permissions which is not configured - model availability may be limited",
                    strategy.name, provider
                );
            }
        }
        for model_key in strategy.model_permissions.models.keys() {
            if let Some(provider) = model_key.split("__").next() {
                if !provider_names.contains(provider) {
                    tracing::warn!(
                        "Strategy '{}' references provider '{}' in model_permissions which is not configured - model may not be accessible",
                        strategy.name, provider
                    );
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AvailableModelsSelection, ProviderType, RateLimitTimeWindow, RateLimitType, Strategy,
        StrategyRateLimit,
    };

    #[test]
    fn test_validate_default_config() {
        let config = AppConfig::default();
        assert!(validate_config(&config).is_ok());
    }

    fn stdio_server_with_cwd(cwd: Option<&str>) -> McpServerConfig {
        McpServerConfig::new(
            "Test".to_string(),
            crate::McpTransportType::Stdio,
            McpTransportConfig::Stdio {
                command: "echo".to_string(),
                args: vec![],
                env: std::collections::HashMap::new(),
                cwd: cwd.map(|s| s.to_string()),
            },
        )
    }

    /// A relative working directory would resolve against LocalRouter's own CWD
    /// (`/` on a GUI launch) — exactly the ambiguity the setting removes.
    #[test]
    fn test_validate_mcp_stdio_rejects_relative_cwd() {
        let err = validate_mcp_servers(&[stdio_server_with_cwd(Some("./data"))]).unwrap_err();
        assert!(
            err.to_string().contains("absolute path"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_validate_mcp_stdio_accepts_absolute_and_tilde_and_unset_cwd() {
        assert!(validate_mcp_servers(&[stdio_server_with_cwd(None)]).is_ok());
        assert!(validate_mcp_servers(&[stdio_server_with_cwd(Some(""))]).is_ok());
        assert!(validate_mcp_servers(&[stdio_server_with_cwd(Some("~/code/app"))]).is_ok());
        #[cfg(unix)]
        assert!(validate_mcp_servers(&[stdio_server_with_cwd(Some("/opt/app"))]).is_ok());
        #[cfg(windows)]
        assert!(validate_mcp_servers(&[stdio_server_with_cwd(Some(r"C:\app"))]).is_ok());
    }

    #[test]
    fn test_validate_empty_server_host() {
        let mut config = AppConfig::default();
        config.server.host = String::new();
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn validates_multiple_listen_addresses() {
        let mut config = AppConfig::default();
        config.server.additional_hosts = vec!["100.64.0.10".to_string()];
        assert!(validate_config(&config).is_ok());

        for invalid in ["0.0.0.0", "::", "127.0.0.1", "::ffff:127.0.0.1", "en0"] {
            config.server.additional_hosts = vec![invalid.to_string()];
            assert!(validate_config(&config).is_err(), "accepted {invalid}");
        }

        config.server.host = "0.0.0.0".to_string();
        config.server.additional_hosts = vec!["100.64.0.10".to_string()];
        assert!(validate_config(&config).is_err());
        config.server.additional_hosts.clear();
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn request_body_limit_outside_bounds_is_rejected() {
        let mut config = AppConfig::default();
        for (bytes, valid) in [
            (crate::MIN_REQUEST_BODY_BYTES - 1, false),
            (crate::MIN_REQUEST_BODY_BYTES, true),
            (crate::DEFAULT_MAX_REQUEST_BODY_BYTES, true),
            (crate::MAX_REQUEST_BODY_BYTES, true),
            (crate::MAX_REQUEST_BODY_BYTES + 1, false),
        ] {
            config.server.max_request_body_bytes = bytes;
            assert_eq!(validate_config(&config).is_ok(), valid, "{bytes}");
        }
    }

    #[test]
    fn large_body_settings_outside_bounds_are_rejected() {
        const MIB: u64 = 1024 * 1024;
        let valid = |edit: &dyn Fn(&mut crate::ServerConfig)| {
            let mut config = AppConfig::default();
            edit(&mut config.server);
            validate_config(&config).is_ok()
        };
        assert!(valid(&|_| {}));
        for (threshold, ok) in [
            (crate::MIN_LARGE_BODY_THRESHOLD_BYTES - 1, false),
            (crate::MIN_LARGE_BODY_THRESHOLD_BYTES, true),
            (crate::MAX_LARGE_BODY_THRESHOLD_BYTES, true),
            (crate::MAX_LARGE_BODY_THRESHOLD_BYTES + 1, false),
        ] {
            assert_eq!(
                valid(&|s| s.large_body_threshold_bytes = threshold),
                ok,
                "threshold {threshold}"
            );
        }
        for (budget, ok) in [
            (crate::MIN_LARGE_BODY_BUDGET_BYTES - 1, false),
            (crate::MIN_LARGE_BODY_BUDGET_BYTES, true),
            (crate::MAX_LARGE_BODY_BUDGET_BYTES, true),
            (crate::MAX_LARGE_BODY_BUDGET_BYTES + 1, false),
        ] {
            assert_eq!(
                valid(&|s| s.large_body_budget_bytes = budget),
                ok,
                "budget {budget}"
            );
        }
        // The budget must hold at least one body at the threshold.
        assert!(!valid(&|s| {
            s.large_body_threshold_bytes = 64 * MIB;
            s.large_body_budget_bytes = 32 * MIB;
        }));
        assert!(valid(&|s| {
            s.large_body_threshold_bytes = 32 * MIB;
            s.large_body_budget_bytes = 32 * MIB;
        }));
        for (wait, ok) in [
            (0, true),
            (crate::MAX_LARGE_BODY_WAIT_MS, true),
            (crate::MAX_LARGE_BODY_WAIT_MS + 1, false),
        ] {
            assert_eq!(valid(&|s| s.large_body_wait_ms = wait), ok, "wait {wait}");
        }
    }

    #[test]
    fn test_validate_zero_port() {
        let mut config = AppConfig::default();
        config.server.port = 0;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_duplicate_provider_names() {
        let provider = ProviderConfig {
            name: "Ollama".to_string(),
            provider_type: ProviderType::Ollama,
            enabled: true,
            provider_config: None,
            api_key_ref: None,
            free_tier: None,
            models: Default::default(),
        };
        let config = AppConfig {
            providers: vec![provider.clone(), provider],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_empty_provider_name() {
        let config = AppConfig {
            providers: vec![ProviderConfig {
                name: "".to_string(),
                provider_type: ProviderType::Ollama,
                enabled: true,
                provider_config: None,
                api_key_ref: None,
                free_tier: None,
                models: Default::default(),
            }],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_whitespace_provider_name() {
        let config = AppConfig {
            providers: vec![ProviderConfig {
                name: "   ".to_string(),
                provider_type: ProviderType::Ollama,
                enabled: true,
                provider_config: None,
                api_key_ref: None,
                free_tier: None,
                models: Default::default(),
            }],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    fn client_with_modes(llm: LlmMode, mcp: McpMode) -> crate::Client {
        let mut c = crate::Client::new_with_strategy("c".into(), "s".into());
        c.llm_mode = llm;
        c.mcp_mode = mcp;
        c
    }

    fn config_with_client(client: crate::Client) -> AppConfig {
        AppConfig {
            clients: vec![client],
            ..Default::default()
        }
    }

    #[test]
    fn test_validate_client_modes_accepts_valid_combos() {
        for (llm, mcp) in [
            (LlmMode::Gateway, McpMode::Gateway),
            (LlmMode::Gateway, McpMode::Off),
            (LlmMode::Off, McpMode::Gateway),
            (LlmMode::Gateway, McpMode::ViaLlm),
            (LlmMode::Proxy, McpMode::Off),
            (LlmMode::Proxy, McpMode::Gateway),
        ] {
            let cfg = config_with_client(client_with_modes(llm, mcp));
            assert!(
                validate_client_modes(&cfg).is_ok(),
                "expected ok for {:?}/{:?}",
                llm,
                mcp
            );
        }
    }

    #[test]
    fn test_validate_client_modes_rejects_invalid_combos() {
        // Both axes off.
        assert!(validate_client_modes(&config_with_client(client_with_modes(
            LlmMode::Off,
            McpMode::Off
        )))
        .is_err());
        // Via-LLM without native gateway (here: with the proxy).
        assert!(validate_client_modes(&config_with_client(client_with_modes(
            LlmMode::Proxy,
            McpMode::ViaLlm
        )))
        .is_err());
    }

    /// A reverse-proxy client with a valid binding.
    fn reverse_client(name: &str, listen_port: u16) -> crate::Client {
        let mut c = client_with_modes(LlmMode::ReverseProxy, McpMode::Off);
        c.name = name.to_string();
        c.reverse_proxy = Some(crate::ClientReverseProxy {
            listen_host: "127.0.0.1".to_string(),
            listen_port,
            upstream_url: format!("http://127.0.0.1:{}", listen_port + 1),
            provider_instance: Some("Ollama".to_string()),
            paused: false,
        });
        c
    }

    #[test]
    fn reverse_proxy_client_needs_a_binding() {
        // Mode without configuration is meaningless — and would leave the
        // listener silently absent.
        let mut c = client_with_modes(LlmMode::ReverseProxy, McpMode::Off);
        c.reverse_proxy = None;
        assert!(validate_client_modes(&config_with_client(c)).is_err());

        assert!(
            validate_client_modes(&config_with_client(reverse_client("Ollama", 11434))).is_ok()
        );
    }

    #[test]
    fn reverse_proxy_binding_must_be_usable() {
        let mut c = reverse_client("Ollama", 11434);
        c.reverse_proxy.as_mut().unwrap().listen_port = 0;
        assert!(validate_client_modes(&config_with_client(c)).is_err());

        let mut c = reverse_client("Ollama", 11434);
        c.reverse_proxy.as_mut().unwrap().upstream_url = String::new();
        assert!(validate_client_modes(&config_with_client(c)).is_err());

        let mut c = reverse_client("Ollama", 11434);
        c.reverse_proxy.as_mut().unwrap().upstream_url = "127.0.0.1:11435".to_string();
        assert!(
            validate_client_modes(&config_with_client(c)).is_err(),
            "a schemeless upstream is rejected rather than silently guessed"
        );
    }

    #[test]
    fn reverse_proxy_upstream_must_not_be_the_listener_itself() {
        // Same port, same host spelling.
        let mut c = reverse_client("Ollama", 11434);
        c.reverse_proxy.as_mut().unwrap().upstream_url = "http://127.0.0.1:11434".to_string();
        assert!(validate_client_modes(&config_with_client(c)).is_err());

        // Same port, the other spelling of the same interface — still a loop.
        let mut c = reverse_client("Ollama", 11434);
        c.reverse_proxy.as_mut().unwrap().upstream_url = "http://localhost:11434".to_string();
        assert!(
            validate_client_modes(&config_with_client(c)).is_err(),
            "localhost and 127.0.0.1 are the same place"
        );

        // A different port on the same host is exactly the intended setup.
        let c = reverse_client("Ollama", 11434);
        assert!(validate_client_modes(&config_with_client(c)).is_ok());

        // Same port on a genuinely different host is not a self-loop.
        let mut c = reverse_client("Ollama", 11434);
        c.reverse_proxy.as_mut().unwrap().upstream_url = "http://192.168.1.9:11434".to_string();
        assert!(validate_client_modes(&config_with_client(c)).is_ok());
    }

    #[test]
    fn reverse_proxy_via_llm_is_rejected() {
        // Reverse-proxied traffic is forwarded verbatim, so there is nowhere to
        // inject MCP tools.
        let mut c = reverse_client("Ollama", 11434);
        c.mcp_mode = McpMode::ViaLlm;
        assert!(validate_client_modes(&config_with_client(c)).is_err());
    }

    #[test]
    fn reverse_proxy_ports_must_not_collide() {
        // With LocalRouter's own server port.
        let mut cfg = config_with_client(reverse_client("Ollama", 11434));
        cfg.server.port = 11434;
        assert!(validate_client_modes(&cfg).is_err());

        // With the HTTPS inspection proxy port.
        let mut cfg = config_with_client(reverse_client("Ollama", 11434));
        cfg.proxy.port = 11434;
        assert!(validate_client_modes(&cfg).is_err());

        // With another client's listener.
        let mut cfg = config_with_client(reverse_client("Ollama", 11434));
        cfg.clients.push(reverse_client("Ollama copy", 11434));
        assert!(validate_client_modes(&cfg).is_err());

        // Two clients on different ports are fine.
        let mut cfg = config_with_client(reverse_client("Ollama", 11434));
        cfg.clients.push(reverse_client("LM Studio", 1234));
        assert!(validate_client_modes(&cfg).is_ok());
    }

    #[test]
    fn disabled_clients_do_not_reserve_a_port() {
        // A disabled client never binds, so it must not block another client
        // (or a later re-enable of itself) from using that port.
        let mut cfg = config_with_client(reverse_client("Ollama", 11434));
        cfg.clients[0].enabled = false;
        cfg.clients.push(reverse_client("Ollama new", 11434));
        assert!(validate_client_modes(&cfg).is_ok());
    }

    #[test]
    fn a_disabled_reverse_client_still_needs_a_valid_binding() {
        // Port reservation is skipped for disabled clients, but the mode's own
        // invariants still hold — otherwise re-enabling would fail at runtime
        // rather than at save time.
        let mut c = client_with_modes(LlmMode::ReverseProxy, McpMode::Off);
        c.enabled = false;
        c.reverse_proxy = None;
        assert!(validate_client_modes(&config_with_client(c)).is_err());
    }

    fn make_strategy(name: &str) -> Strategy {
        Strategy {
            routing_profile: None,
            route_versions: Default::default(),
            response_cache: Default::default(),
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            parent: None,
            model_permissions: crate::ModelPermissions {
                global: crate::PermissionState::Allow,
                ..Default::default()
            },
            allowed_models: AvailableModelsSelection::all(),
            auto_config: None,
            rate_limits: vec![],
            free_tier_only: false,
            free_tier_fallback: crate::FreeTierFallback::default(),
        }
    }

    #[test]
    fn test_validate_duplicate_strategy_ids() {
        let s1 = make_strategy("Strategy A");
        let mut s2 = make_strategy("Strategy B");
        s2.id = s1.id.clone(); // same ID
        let config = AppConfig {
            strategies: vec![s1, s2],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_empty_strategy_name() {
        let mut s = make_strategy("");
        s.name = "".to_string();
        let config = AppConfig {
            strategies: vec![s],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_whitespace_strategy_name() {
        let mut s = make_strategy("  ");
        s.name = "  ".to_string();
        let config = AppConfig {
            strategies: vec![s],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_rate_limit_nan() {
        let mut s = make_strategy("Test");
        s.rate_limits = vec![StrategyRateLimit {
            limit_type: RateLimitType::Requests,
            value: f64::NAN,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
        let config = AppConfig {
            strategies: vec![s],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_rate_limit_infinity() {
        let mut s = make_strategy("Test");
        s.rate_limits = vec![StrategyRateLimit {
            limit_type: RateLimitType::Requests,
            value: f64::INFINITY,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
        let config = AppConfig {
            strategies: vec![s],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_rate_limit_negative() {
        let mut s = make_strategy("Test");
        s.rate_limits = vec![StrategyRateLimit {
            limit_type: RateLimitType::Requests,
            value: -1.0,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
        let config = AppConfig {
            strategies: vec![s],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_rate_limit_zero() {
        let mut s = make_strategy("Test");
        s.rate_limits = vec![StrategyRateLimit {
            limit_type: RateLimitType::Requests,
            value: 0.0,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
        let config = AppConfig {
            strategies: vec![s],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_rate_limit_valid() {
        let mut s = make_strategy("Test");
        s.rate_limits = vec![StrategyRateLimit {
            limit_type: RateLimitType::Requests,
            value: 100.0,
            time_window: RateLimitTimeWindow::Minute,
            enabled: true,
        }];
        let config = AppConfig {
            strategies: vec![s],
            ..Default::default()
        };
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn test_validate_provider_config_not_object() {
        let config = AppConfig {
            providers: vec![ProviderConfig {
                name: "Test".to_string(),
                provider_type: ProviderType::Ollama,
                enabled: true,
                provider_config: Some(serde_json::json!("not an object")),
                api_key_ref: None,
                free_tier: None,
                models: Default::default(),
            }],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_client_strategy_ref() {
        let mut client =
            crate::Client::new_with_strategy("Test".to_string(), "nonexistent".to_string());
        client.strategy_id = "nonexistent".to_string();
        let config = AppConfig {
            clients: vec![client],
            ..Default::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_empty_name_before_duplicate_check() {
        // BUG 8: Two empty-name providers should both report "empty name", not "duplicate"
        let config = AppConfig {
            providers: vec![
                ProviderConfig {
                    name: "".to_string(),
                    provider_type: ProviderType::Ollama,
                    enabled: true,
                    provider_config: None,
                    api_key_ref: None,
                    free_tier: None,
                    models: Default::default(),
                },
                ProviderConfig {
                    name: "".to_string(),
                    provider_type: ProviderType::Ollama,
                    enabled: true,
                    provider_config: None,
                    api_key_ref: None,
                    free_tier: None,
                    models: Default::default(),
                },
            ],
            ..Default::default()
        };
        let err = validate_config(&config).unwrap_err();
        let msg = err.to_string();
        // The first empty name should be caught as "empty", not "duplicate"
        assert!(
            msg.contains("cannot be empty"),
            "Expected 'cannot be empty' error, got: {}",
            msg
        );
    }

    #[test]
    fn test_validate_guardrails_confidence_threshold_too_low() {
        let mut config = AppConfig::default();
        config.guardrails.default_confidence_threshold = -0.1;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_guardrails_confidence_threshold_too_high() {
        let mut config = AppConfig::default();
        config.guardrails.default_confidence_threshold = 1.1;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn test_validate_guardrails_confidence_threshold_valid_bounds() {
        let mut config = AppConfig::default();
        config.guardrails.default_confidence_threshold = 0.0;
        assert!(validate_config(&config).is_ok());

        config.guardrails.default_confidence_threshold = 1.0;
        assert!(validate_config(&config).is_ok());
    }
}

#[cfg(test)]
mod self_referential_tests {
    use super::*;
    use crate::ProviderType;

    #[test]
    fn test_looks_like_localrouter_key_valid() {
        // Valid LocalRouter key format (lr- prefix + 43 chars = 46 total)
        assert!(looks_like_localrouter_key(
            "lr-8xIF-tmewuD4eOm1dxHKRjiCAD57nLAGRLEJISS1K6E"
        ));
    }

    #[test]
    fn test_looks_like_localrouter_key_too_short() {
        assert!(!looks_like_localrouter_key("lr-short"));
    }

    #[test]
    fn test_looks_like_localrouter_key_too_long() {
        assert!(!looks_like_localrouter_key(
            "lr-8xIF-tmewuD4eOm1dxHKRjiCAD57nLAGRLEJISS1K6E-extra"
        ));
    }

    #[test]
    fn test_looks_like_localrouter_key_wrong_prefix() {
        // Same length but wrong prefix
        assert!(!looks_like_localrouter_key(
            "sk-8xIF-tmewuD4eOm1dxHKRjiCAD57nLAGRLEJISS1K6E"
        ));
    }

    #[test]
    fn test_looks_like_localrouter_key_openai_format() {
        // OpenAI key format
        assert!(!looks_like_localrouter_key(
            "sk-proj-abcdefghijklmnopqrstuvwxyz123456"
        ));
    }

    #[test]
    fn test_looks_like_localrouter_key_anthropic_format() {
        // Anthropic key format
        assert!(!looks_like_localrouter_key(
            "sk-ant-api03-abcdefghijklmnopqrstuvwxyz"
        ));
    }

    #[test]
    fn test_external_provider_allowed() {
        // External provider keys (non lr- prefix) should always pass without keychain check
        let config = AppConfig {
            providers: vec![ProviderConfig {
                name: "OpenAI".to_string(),
                provider_type: ProviderType::OpenAI,
                enabled: true,
                provider_config: Some(serde_json::json!({
                    "api_key": "sk-proj-abcdefghijklmnopqrstuvwxyz123456"
                })),
                api_key_ref: None,
                free_tier: None,
                models: Default::default(),
            }],
            ..Default::default()
        };

        assert!(validate_providers_not_self_referential(&config).is_ok());
    }

    #[test]
    fn test_provider_without_api_key_allowed() {
        // Provider without api_key (e.g., Ollama) should pass
        let config = AppConfig {
            providers: vec![ProviderConfig {
                name: "Ollama".to_string(),
                provider_type: ProviderType::Ollama,
                enabled: true,
                provider_config: Some(serde_json::json!({
                    "base_url": "http://localhost:11434"
                })),
                api_key_ref: None,
                free_tier: None,
                models: Default::default(),
            }],
            ..Default::default()
        };

        assert!(validate_providers_not_self_referential(&config).is_ok());
    }

    #[test]
    fn test_provider_without_config_allowed() {
        // Provider without provider_config should pass
        let config = AppConfig {
            providers: vec![ProviderConfig {
                name: "Default".to_string(),
                provider_type: ProviderType::Ollama,
                enabled: true,
                provider_config: None,
                api_key_ref: None,
                free_tier: None,
                models: Default::default(),
            }],
            ..Default::default()
        };

        assert!(validate_providers_not_self_referential(&config).is_ok());
    }

    #[test]
    fn test_lr_key_passes_when_no_clients() {
        // An lr- prefixed key should pass if there are no clients configured
        // (can't be self-referential if no clients exist)
        let config = AppConfig {
            clients: vec![], // No clients
            providers: vec![ProviderConfig {
                name: "Some Provider".to_string(),
                provider_type: ProviderType::Custom,
                enabled: true,
                provider_config: Some(serde_json::json!({
                    "api_key": "lr-8xIF-tmewuD4eOm1dxHKRjiCAD57nLAGRLEJISS1K6E"
                })),
                api_key_ref: None,
                free_tier: None,
                models: Default::default(),
            }],
            ..Default::default()
        };

        // Should pass because no clients exist to match against
        assert!(validate_providers_not_self_referential(&config).is_ok());
    }
}
