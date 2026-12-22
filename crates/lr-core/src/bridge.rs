//! The `--mcp-bridge` mode of LocalRouter's programs: MCP over stdin and
//! stdout for clients that start a program, relayed to a running server.

/// Relay until the client closes stdin. `client_id` is detected and `url`
/// taken from `LOCALROUTER_URL` or the configuration when absent.
pub async fn run(client_id: Option<String>, url: Option<String>) -> anyhow::Result<()> {
    // stdout carries the protocol; everything for people goes to stderr.
    eprintln!("==========================================================");
    eprintln!("LocalRouter - MCP Bridge Mode");
    eprintln!("==========================================================");
    eprintln!();

    // Create and run bridge (loads config for the client secret and port)
    let bridge = lr_mcp::StdioBridge::new(client_id, None, url)
        .await
        .inspect_err(|e| {
            eprintln!("ERROR: Failed to initialize bridge: {}", e);
            eprintln!();
            eprintln!("Common issues:");
            eprintln!("  - LocalRouter not running (start it first)");
            eprintln!("  - Client not configured in config.yaml");
            eprintln!("  - Client secret not found (run LocalRouter once)");
            eprintln!("  - LOCALROUTER_CLIENT_SECRET not set (if using env var)");
            eprintln!();
        })?;

    eprintln!("Bridge ready! Relaying MCP to {}", bridge.server_url());
    eprintln!("Make sure LocalRouter is running!");
    eprintln!("==========================================================");
    eprintln!();

    bridge.run().await.map_err(|e| {
        eprintln!("ERROR: Bridge stopped: {}", e);
        e.into()
    })
}
