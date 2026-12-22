//! The control API's socket.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use lr_config::{ControlConfig, ControlTls};
use lr_control::EndpointFile;
use lr_server::{GatewayConnection, GatewayListener};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::{routes, tls, ControlApi, Status};

/// How long to wait for the previous listener to let go of the port.
const BIND_ATTEMPTS: u32 = 20;
const BIND_PAUSE: Duration = Duration::from_millis(100);

/// Who has no token yet can still open connections, and they come out of the
/// same supply as the gateway's.
const MAX_CONNECTIONS: usize = 200;
/// Below the number of handshakes the listener has in progress at a time, so
/// one machine cannot keep others out.
const MAX_CONNECTIONS_PER_PEER: usize = 48;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Listen {
    pub address: SocketAddr,
    pub tls: ControlTls,
}

impl Listen {
    pub fn from_config(config: &ControlConfig) -> Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        let ip: IpAddr = config.host.parse().map_err(|_| "Invalid address")?;
        Ok(Self {
            address: SocketAddr::new(ip, config.port),
            tls: config.tls,
        })
    }

    pub fn is_this_machine(peer: IpAddr) -> bool {
        let peer = peer.to_canonical();
        // A server bound to one interface sees its own machine under that
        // interface's address.
        peer.is_loopback()
            || if_addrs::get_if_addrs()
                .is_ok_and(|all| all.iter().any(|interface| interface.ip() == peer))
    }

    /// For a UI on this machine.
    fn local_url(&self, port: u16) -> String {
        let ip = match self.address.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
            ip => ip,
        };
        url(if ip.is_loopback() { "http" } else { "https" }, ip, port)
    }

    /// For a UI on another machine, or on this one if no other can connect.
    fn public_url(&self, port: u16) -> String {
        let ip = self.address.ip();
        let ip = if ip.is_unspecified() {
            if_addrs::get_if_addrs()
                .unwrap_or_default()
                .into_iter()
                .filter(|interface| !interface.is_loopback() && !interface.is_link_local())
                .map(|interface| interface.ip())
                .find(IpAddr::is_ipv4)
                .unwrap_or(Ipv4Addr::LOCALHOST.into())
        } else {
            ip
        };
        let scheme = match self.tls {
            ControlTls::Off => "http",
            ControlTls::SelfSigned => "https",
        };
        url(scheme, ip, port)
    }
}

fn url(scheme: &str, ip: IpAddr, port: u16) -> String {
    format!("{scheme}://{}", SocketAddr::new(ip, port))
}

pub(super) struct Running {
    pub listen: Listen,
    pub status: Status,
    stop: CancellationToken,
}

impl Running {
    /// Stop accepting and end event streams. Commands in progress still
    /// answer: one of them may be what stops the listener.
    pub fn stop(self) {
        self.stop.cancel();
        if let Ok(dir) = lr_utils::paths::config_dir() {
            EndpointFile::remove(&dir);
        }
    }
}

pub(super) async fn start(api: Arc<ControlApi>, listen: Listen) -> Result<Running> {
    let dir = lr_utils::paths::config_dir()?;
    let certificate = match listen.tls {
        ControlTls::Off => None,
        ControlTls::SelfSigned => {
            let dir = dir.clone();
            Some(tokio::task::spawn_blocking(move || tls::load_or_create(&dir)).await??)
        }
    };
    let tcp = bind(listen.address).await?;
    let port = tcp.local_addr()?.port();
    let (config, fingerprint) = match certificate {
        Some(certificate) => (Some(certificate.config), Some(certificate.fingerprint)),
        None => (None, None),
    };
    let status = Status {
        url: Some(listen.public_url(port)),
        fingerprint: fingerprint.clone(),
        error: None,
    };

    let endpoint = EndpointFile {
        url: listen.local_url(port),
        token: api.local_token.clone(),
        fingerprint,
        pid: std::process::id(),
        version: crate::VERSION.to_string(),
    };
    if let Err(e) = endpoint.write(&dir) {
        warn!("Local UIs cannot find this server: {e}");
    }

    info!(address = %listen.address, "Remote control listening");
    let stop = CancellationToken::new();
    let app = routes::router(api, stop.clone());
    let stopped = stop.clone();
    tokio::spawn(async move {
        let listener = GatewayListener::new(tcp, config, None, false)
            .limit(MAX_CONNECTIONS, MAX_CONNECTIONS_PER_PEER);
        let service = app.into_make_service_with_connect_info::<GatewayConnection>();
        if let Err(e) = axum::serve(listener, service)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
        {
            tracing::error!("Remote control stopped: {e}");
        }
    });
    Ok(Running {
        listen,
        status,
        stop,
    })
}

async fn bind(address: SocketAddr) -> Result<TcpListener> {
    let mut attempt = 1;
    loop {
        match TcpListener::bind(address).await {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempt < BIND_ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(BIND_PAUSE).await;
            }
            Err(e) => return Err(e).with_context(|| format!("Cannot listen on {address}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen(host: &str, tls: ControlTls) -> Listen {
        Listen::from_config(&ControlConfig {
            host: host.into(),
            tls,
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn urls_use_plain_http_only_within_this_machine() {
        let everywhere = listen("0.0.0.0", ControlTls::SelfSigned);
        assert_eq!(everywhere.local_url(5), "http://127.0.0.1:5");
        assert!(everywhere.public_url(5).starts_with("https://"));
        let one = listen("192.168.1.2", ControlTls::SelfSigned);
        assert_eq!(one.local_url(5), "https://192.168.1.2:5");
        assert_eq!(one.public_url(5), "https://192.168.1.2:5");
        let local = listen("::1", ControlTls::Off);
        assert_eq!(local.local_url(5), "http://[::1]:5");
        assert_eq!(local.public_url(5), "http://[::1]:5");
    }

    #[test]
    fn only_this_machine_counts_as_local() {
        assert!(Listen::is_this_machine("127.0.0.1".parse().unwrap()));
        assert!(Listen::is_this_machine("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!Listen::is_this_machine("203.0.113.7".parse().unwrap()));
    }
}
