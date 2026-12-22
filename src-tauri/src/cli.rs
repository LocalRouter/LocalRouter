//! CLI argument parsing for LocalRouter
//!
//! Supports three modes:
//! - GUI mode (default): Full desktop application
//! - Server mode (--server): the server without a window, as the background
//!   service runs it
//! - Bridge mode (--mcp-bridge): STDIO ↔ HTTP proxy for MCP clients

use clap::Parser;

/// LocalRouter - Intelligent AI model routing with OpenAI-compatible API
#[derive(Parser, Debug)]
#[command(name = "localrouter")]
#[command(version, about, long_about = None)]
pub struct Cli {
    /// Run in MCP bridge mode (STDIO ↔ HTTP proxy)
    ///
    /// In bridge mode, LocalRouter relays MCP between stdin/stdout and the
    /// running LocalRouter app's HTTP gateway, in both directions: client
    /// messages are POSTed to the gateway, and responses, server
    /// notifications and server requests (including pushed events) are
    /// written to stdout.
    ///
    /// This allows external MCP clients (Claude Desktop, Cursor, VS Code)
    /// to connect to LocalRouter's unified MCP gateway.
    ///
    /// Example: localrouter --mcp-bridge --client-id claude_desktop
    #[arg(long)]
    pub mcp_bridge: bool,

    /// Run the server without a window
    ///
    /// This is what the background service runs. The app installs that under
    /// Settings > Servers. Only one LocalRouter can use a configuration folder
    /// at a time.
    #[arg(long, conflicts_with = "mcp_bridge")]
    pub server: bool,

    /// Set an environment variable for the server
    ///
    /// For Windows, where a background service has no environment of its own.
    #[arg(long, value_name = "NAME=VALUE", requires = "server", hide = true)]
    pub env: Vec<String>,

    /// Client ID for bridge mode
    ///
    /// Specifies which client configuration to use from config.yaml.
    /// If not provided, auto-detects the first enabled client with MCP servers.
    ///
    /// The client's secret is loaded from:
    /// 1. LOCALROUTER_CLIENT_SECRET environment variable (preferred)
    /// 2. Keychain (requires LocalRouter GUI to have been run once)
    ///
    /// Example: --client-id claude_desktop
    #[arg(long, requires = "mcp_bridge")]
    pub client_id: Option<String>,

    /// Gateway URL for bridge mode
    ///
    /// Defaults to the LOCALROUTER_URL environment variable, then to the
    /// server address in the LocalRouter config (http://127.0.0.1:3625/mcp,
    /// or port 33625 for debug builds).
    ///
    /// Example: --url http://127.0.0.1:3625/mcp
    #[arg(long, requires = "mcp_bridge")]
    pub url: Option<String>,
}

impl Cli {
    /// Parse CLI arguments from environment
    pub fn parse_args() -> Self {
        Self::parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_help() {
        // Verify CLI can be parsed
        let cli = Cli::try_parse_from(["localrouter", "--help"]);
        assert!(cli.is_err()); // --help exits with error (clap behavior)
    }

    #[test]
    fn test_cli_default_mode() {
        let cli = Cli::try_parse_from(["localrouter"]).unwrap();
        assert!(!cli.mcp_bridge && !cli.server);
        assert!(cli.client_id.is_none());
    }

    #[test]
    fn the_background_service_starts_server_mode() {
        let argument = crate::backend::service::ARGUMENT;
        assert!(
            Cli::try_parse_from(["localrouter", argument])
                .unwrap()
                .server
        );
        assert!(Cli::try_parse_from(["localrouter", argument, "--mcp-bridge"]).is_err());
        let with_env = ["localrouter", argument, "--env", "A=1", "--env", "B=2"];
        assert_eq!(Cli::try_parse_from(with_env).unwrap().env, ["A=1", "B=2"]);
    }

    #[test]
    fn test_cli_bridge_mode() {
        let cli = Cli::try_parse_from(["localrouter", "--mcp-bridge"]).unwrap();
        assert!(cli.mcp_bridge);
        assert!(cli.client_id.is_none());
    }

    #[test]
    fn test_cli_bridge_mode_with_client_id() {
        let cli =
            Cli::try_parse_from(["localrouter", "--mcp-bridge", "--client-id", "test_client"])
                .unwrap();
        assert!(cli.mcp_bridge);
        assert_eq!(cli.client_id, Some("test_client".to_string()));
    }

    #[test]
    fn test_cli_client_id_requires_bridge_mode() {
        // --client-id requires --mcp-bridge
        let cli = Cli::try_parse_from(["localrouter", "--client-id", "test_client"]);
        assert!(cli.is_err());
    }

    #[test]
    fn test_cli_bridge_url() {
        let cli = Cli::try_parse_from([
            "localrouter",
            "--mcp-bridge",
            "--url",
            "http://127.0.0.1:4000/mcp",
        ])
        .unwrap();
        assert_eq!(cli.url.as_deref(), Some("http://127.0.0.1:4000/mcp"));
        assert!(Cli::try_parse_from(["localrouter", "--url", "http://x/mcp"]).is_err());
    }
}
