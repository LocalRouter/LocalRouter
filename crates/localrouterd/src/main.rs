//! `localrouterd`: LocalRouter as a background service.
//!
//! It is the server of the desktop app without the desktop. The desktop app
//! on this or another machine, or a browser, controls it.

mod ui;

use std::io::IsTerminal;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context};
use clap::{Args, Parser, Subcommand, ValueEnum};
use lr_config::{ConfigManager, ControlTls};
use lr_control::{EndpointFile, Grant};
use lr_core::api::{settings, ControlOptions, UiAssets};
use lr_core::Core;
use tracing::{info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Parser, Debug)]
#[command(
    name = "localrouterd",
    version,
    about = "LocalRouter without a UI",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    run: RunArgs,

    /// Relay MCP between stdin/stdout and a running LocalRouter
    #[arg(long)]
    mcp_bridge: bool,

    /// Client whose access to use in bridge mode
    #[arg(long, requires = "mcp_bridge")]
    client_id: Option<String>,

    /// Gateway URL in bridge mode
    #[arg(long, requires = "mcp_bridge")]
    url: Option<String>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the server (the default)
    Run(RunArgs),
    /// Manage the access tokens with which a UI controls this server
    #[command(subcommand)]
    Token(TokenCommand),
    /// Show the control address and certificate of the running server
    Info,
}

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
struct RunArgs {
    /// Address for UIs to connect to; 0.0.0.0 for other machines
    /// [default: the saved setting, initially 127.0.0.1]
    #[arg(long, value_name = "IP", env = "LOCALROUTER_CONTROL_HOST")]
    control_host: Option<IpAddr>,

    /// Port for UIs to connect to [default: the saved setting, initially 3627]
    #[arg(long, value_name = "PORT", env = "LOCALROUTER_CONTROL_PORT")]
    control_port: Option<u16>,

    /// Encryption of the control address. `off` works only for connections
    /// from this machine [default: the saved setting, initially self-signed]
    #[arg(long, value_name = "MODE", env = "LOCALROUTER_CONTROL_TLS")]
    control_tls: Option<Tls>,

    /// Folder with the browser UI [default: `ui` next to this program, then
    /// /usr/share/localrouter/ui]
    #[arg(long, value_name = "DIR", env = "LOCALROUTER_UI_DIR")]
    ui_dir: Option<PathBuf>,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum Tls {
    Off,
    SelfSigned,
}

#[derive(Subcommand, Debug)]
enum TokenCommand {
    /// Create a token and print it once
    Create {
        /// What it is for, such as the machine it is used on
        name: String,
        /// What it allows; repeat for several [default: everything]
        #[arg(long = "grant", value_name = "GRANT", value_parser = grant)]
        grants: Vec<Grant>,
    },
    /// List the tokens
    List,
    /// Revoke a token by its name or id
    Revoke { token: String },
}

fn grant(name: &str) -> Result<Grant, String> {
    Grant::parse(name).ok_or_else(|| {
        let names = Grant::ALL.map(Grant::name).join(", ");
        format!("must be one of {names}")
    })
}

// Not async: the core owns a runtime of its own.
fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    use_file_keychain();
    let runtime = || tokio::runtime::Runtime::new();
    if cli.mcp_bridge {
        init_logging();
        return runtime()?.block_on(lr_core::bridge::run(cli.client_id, cli.url));
    }
    match cli.command {
        None => run(cli.run),
        Some(Command::Run(args)) => run(args),
        Some(Command::Token(command)) => runtime()?.block_on(token(command)),
        Some(Command::Info) => show_info(),
    }
}

/// On Linux the system keychain is the kernel's keyring, which is emptied when
/// the user logs out or the machine restarts. A service must outlive both, so
/// credentials go to a file only its user can read.
fn use_file_keychain() {
    if cfg!(target_os = "linux") && std::env::var_os("LOCALROUTER_KEYCHAIN").is_none() {
        std::env::set_var("LOCALROUTER_KEYCHAIN", "file");
    }
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,hyper=warn,reqwest=warn,rustls=warn".into());
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(std::io::stderr().is_terminal()),
        )
        .init();
}

fn run(args: RunArgs) -> anyhow::Result<()> {
    init_logging();
    // Listen for signals first: one may arrive while the core starts.
    let signals = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let stop = signals.block_on(async { stop_signal() })?;
    let stop = signals.spawn(stop);
    // As in the desktop app: runs alongside the start.
    lr_utils::binary::warm_shell_env();

    let ui = ui::find(args.ui_dir)?;
    if ui.is_none() {
        info!("No browser UI installed; use the LocalRouter app to control this server");
    }
    let core = Core::start(ControlOptions {
        required: true,
        host: args.control_host,
        port: args.control_port,
        tls: args.control_tls.map(|tls| match tls {
            Tls::Off => ControlTls::Off,
            Tls::SelfSigned => ControlTls::SelfSigned,
        }),
        ui: ui.map(|ui| Arc::new(ui) as Arc<dyn UiAssets>),
    })?;
    announce(&core);

    signals.block_on(stop)?;
    core.shutdown();
    Ok(())
}

/// Tell the user how to connect, as far as there is something left to do.
fn announce(core: &Core) {
    let status = core
        .handle()
        .state::<Arc<lr_core::api::ControlApi>>()
        .status();
    if let Some(url) = status.url {
        info!("Control this server from the LocalRouter app at {url}");
    }
    if let Some(fingerprint) = status.fingerprint {
        info!("Certificate fingerprint (SHA-256): {fingerprint}");
    }
    let config = core.handle().state::<ConfigManager>().get();
    if config.control.tokens.is_empty() {
        warn!(
            "No access token exists yet. Other machines need one: \
             localrouterd token create <name>"
        );
    }
}

/// Resolves when the process is asked to stop.
fn stop_signal() -> std::io::Result<impl std::future::Future<Output = ()> + Send + 'static> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        Ok(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
        })
    }
    #[cfg(not(unix))]
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}

/// Tokens are part of the configuration. A running server notices the edit.
async fn token(command: TokenCommand) -> anyhow::Result<()> {
    let config = ConfigManager::load().await?;
    match command {
        TokenCommand::Create { name, grants } => {
            let grants = if grants.is_empty() {
                Grant::ALL.to_vec()
            } else {
                grants
            };
            let created =
                settings::add_token(&config, &name, &grants).map_err(anyhow::Error::msg)?;
            config.save().await?;
            eprintln!("Token \"{name}\" created. It is not shown again:");
            println!("{}", created.token);
        }
        TokenCommand::List => {
            let tokens = config.get().control.tokens;
            if tokens.is_empty() {
                eprintln!("There are no tokens.");
            }
            for token in tokens {
                println!(
                    "{}  {}  {}  {}",
                    token.id,
                    token.created_at.format("%Y-%m-%d"),
                    token.name,
                    token.grants.join(",")
                );
            }
        }
        TokenCommand::Revoke { token } => {
            let tokens = config.get().control.tokens;
            let matching: Vec<_> = tokens
                .iter()
                .filter(|known| known.id == token || known.name == token)
                .collect();
            let id = match matching.as_slice() {
                [one] => one.id.clone(),
                [] => bail!("There is no token {token}"),
                _ => bail!("Several tokens are called {token}; use the id"),
            };
            settings::remove_token(&config, &id).map_err(anyhow::Error::msg)?;
            config.save().await?;
            eprintln!("Token {token} revoked.");
        }
    }
    Ok(())
}

fn show_info() -> anyhow::Result<()> {
    let dir = lr_utils::paths::config_dir()?;
    let endpoint = EndpointFile::read(&dir)
        .with_context(|| format!("No server is running with {}", dir.display()))?;
    println!("Version:     {}", endpoint.version);
    println!("Process:     {}", endpoint.pid);
    println!("Address:     {}", endpoint.url);
    if let Some(fingerprint) = endpoint.fingerprint {
        println!("Fingerprint: {fingerprint}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from([&["localrouterd"], args].concat())
    }

    #[test]
    fn run_is_the_default_command() {
        let options = ["--control-host", "0.0.0.0", "--control-tls", "self-signed"];
        let implicit = parse(&options).unwrap().run;
        let Some(Command::Run(explicit)) =
            parse(&[&["run"], &options[..]].concat()).unwrap().command
        else {
            panic!("not run");
        };
        assert_eq!(implicit, explicit);
        assert_eq!(implicit.control_tls, Some(Tls::SelfSigned));
        assert!(parse(&["--control-host", "example.com"]).is_err());
    }

    #[test]
    fn grants_are_checked() {
        let Some(Command::Token(TokenCommand::Create { grants, .. })) =
            parse(&["token", "create", "phone", "--grant", "monitor"])
                .unwrap()
                .command
        else {
            panic!("not create");
        };
        assert_eq!(grants, [Grant::Monitor]);
        assert!(parse(&["token", "create", "phone", "--grant", "root"]).is_err());
    }

    #[test]
    fn the_bridge_takes_the_desktop_apps_options() {
        let cli = parse(&["--mcp-bridge", "--client-id", "c", "--url", "http://x/mcp"]).unwrap();
        assert!(cli.mcp_bridge);
        assert!(parse(&["--client-id", "c"]).is_err());
        assert!(parse(&["--mcp-bridge", "token", "list"]).is_err());
    }
}
