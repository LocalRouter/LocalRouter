//! The control API's socket.

use std::io::ErrorKind;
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
/// Between looks for an address this machine does not have at the moment.
const WAIT_PAUSE: Duration = Duration::from_secs(5);

/// Who has no token yet can still open connections, and they come out of the
/// same supply as the gateway's.
const MAX_CONNECTIONS: usize = 200;
/// Below the number of handshakes the listener has in progress at a time, so
/// one machine cannot keep others out.
const MAX_CONNECTIONS_PER_PEER: usize = 48;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Listen {
    /// All with the same port.
    pub addresses: Vec<SocketAddr>,
    pub tls: ControlTls,
}

impl Listen {
    pub fn from_config(config: &ControlConfig) -> Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        let ips = config.listen_ips().map_err(|e| e.to_string())?;
        Ok(Self {
            addresses: ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, config.port))
                .collect(),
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
}

/// For a UI on this machine.
fn local_url(bound: &[SocketAddr]) -> Option<String> {
    let mut local = bound.iter().map(|address| {
        let ip = match address.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
            ip => ip,
        };
        (ip, address.port())
    });
    let (ip, port) = local
        .clone()
        .find(|(ip, _)| ip.is_loopback())
        .or_else(|| local.next())?;
    Some(url(
        if ip.is_loopback() { "http" } else { "https" },
        ip,
        port,
    ))
}

/// For UIs on other machines, or on this one if no other can connect.
fn public_urls(tls: ControlTls, bound: &[SocketAddr]) -> Vec<String> {
    let mut addresses = Vec::new();
    for address in bound {
        if !address.ip().is_unspecified() {
            addresses.push(*address);
            continue;
        }
        let other = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|interface| !interface.is_loopback() && !interface.is_link_local())
            .map(|interface| interface.ip())
            .filter(IpAddr::is_ipv4)
            .map(|ip| SocketAddr::new(ip, address.port()));
        addresses.extend(other);
        addresses.push(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), address.port()));
    }
    if addresses.iter().any(|address| !address.ip().is_loopback()) {
        addresses.retain(|address| !address.ip().is_loopback());
    }
    let scheme = match tls {
        ControlTls::Off => "http",
        ControlTls::SelfSigned => "https",
    };
    addresses
        .iter()
        .map(|address| url(scheme, address.ip(), address.port()))
        .collect()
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
    let (config, fingerprint) = match certificate {
        Some(certificate) => (Some(certificate.config), Some(certificate.fingerprint)),
        None => (None, None),
    };

    // An address may be of a network this machine joins later, such as a VPN
    // that starts after LocalRouter. The others work meanwhile.
    let mut open = Vec::new();
    let mut waiting = Vec::new();
    // With port 0 the system chooses for the first address.
    let mut port = None;
    for address in &listen.addresses {
        let address = SocketAddr::new(address.ip(), port.unwrap_or(address.port()));
        match bind(address).await {
            Ok(tcp) => {
                port = Some(tcp.local_addr()?.port());
                open.push(tcp);
            }
            Err(e) if e.kind() == ErrorKind::AddrNotAvailable => waiting.push(address),
            Err(e) => return Err(e).with_context(|| format!("Cannot listen on {address}")),
        }
    }

    let stop = CancellationToken::new();
    let socket = Socket {
        app: routes::router(api.clone(), stop.clone()),
        config,
        stop: stop.clone(),
    };
    let mut bound = Vec::new();
    for tcp in open {
        bound.push(tcp.local_addr()?);
        socket.serve(tcp);
    }
    let publish = {
        let (token, tls) = (api.local_token.clone(), listen.tls);
        move |bound: &[SocketAddr], waiting: &[SocketAddr]| {
            // Until one is there, UIs on this machine find the first later.
            if let Some(url) = local_url(bound) {
                let endpoint = EndpointFile {
                    url,
                    token: token.clone(),
                    fingerprint: fingerprint.clone(),
                    pid: std::process::id(),
                    version: crate::VERSION.to_string(),
                };
                if let Err(e) = endpoint.write(&dir) {
                    warn!("Local UIs cannot find this server: {e}");
                }
            }
            Status {
                urls: public_urls(tls, bound),
                waiting: waiting.iter().map(SocketAddr::ip).collect(),
                fingerprint: fingerprint.clone(),
                error: None,
            }
        }
    };
    let status = publish(&bound, &waiting);
    info!(addresses = ?bound, "Remote control listening");
    if !waiting.is_empty() {
        warn!(addresses = ?waiting, "Remote control waits for addresses this machine does not have");
        tokio::spawn(stop.clone().run_until_cancelled_owned(async move {
            while !waiting.is_empty() {
                tokio::time::sleep(WAIT_PAUSE).await;
                let mut absent = Vec::new();
                let before = bound.len();
                for address in waiting {
                    match TcpListener::bind(address).await {
                        Ok(tcp) => {
                            info!(%address, "Remote control listening");
                            bound.push(address);
                            socket.serve(tcp);
                        }
                        Err(_) => absent.push(address),
                    }
                }
                waiting = absent;
                if bound.len() > before {
                    api.listening(publish(&bound, &waiting));
                }
            }
        }));
    }
    Ok(Running {
        listen,
        status,
        stop,
    })
}

/// What answers on every address.
struct Socket {
    app: axum::Router,
    config: Option<Arc<rustls::ServerConfig>>,
    stop: CancellationToken,
}

impl Socket {
    fn serve(&self, tcp: TcpListener) {
        let listener = GatewayListener::new(tcp, self.config.clone(), None, false)
            .limit(MAX_CONNECTIONS, MAX_CONNECTIONS_PER_PEER);
        let service = self
            .app
            .clone()
            .into_make_service_with_connect_info::<GatewayConnection>();
        let stopped = self.stop.clone();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, service)
                .with_graceful_shutdown(stopped.cancelled_owned())
                .await
            {
                tracing::error!("Remote control stopped: {e}");
            }
        });
    }
}

async fn bind(address: SocketAddr) -> std::io::Result<TcpListener> {
    let mut attempt = 1;
    loop {
        match TcpListener::bind(address).await {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == ErrorKind::AddrInUse && attempt < BIND_ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(BIND_PAUSE).await;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addresses(all: &[&str]) -> Vec<SocketAddr> {
        all.iter().map(|address| address.parse().unwrap()).collect()
    }

    #[test]
    fn urls_use_plain_http_only_within_this_machine() {
        let everywhere = addresses(&["0.0.0.0:5"]);
        assert_eq!(local_url(&everywhere).unwrap(), "http://127.0.0.1:5");
        let one = addresses(&["192.168.1.2:5"]);
        assert_eq!(local_url(&one).unwrap(), "https://192.168.1.2:5");
        assert_eq!(
            public_urls(ControlTls::SelfSigned, &one),
            ["https://192.168.1.2:5"]
        );
        let local = addresses(&["[::1]:5"]);
        assert_eq!(local_url(&local).unwrap(), "http://[::1]:5");
        assert_eq!(public_urls(ControlTls::Off, &local), ["http://[::1]:5"]);
        assert_eq!(local_url(&[]), None);
    }

    #[test]
    fn other_machines_are_given_the_addresses_they_reach() {
        let some = addresses(&["100.64.0.10:5", "127.0.0.1:5", "192.168.1.2:5"]);
        assert_eq!(local_url(&some).unwrap(), "http://127.0.0.1:5");
        assert_eq!(
            public_urls(ControlTls::SelfSigned, &some),
            ["https://100.64.0.10:5", "https://192.168.1.2:5"]
        );
    }

    #[test]
    fn only_this_machine_counts_as_local() {
        assert!(Listen::is_this_machine("127.0.0.1".parse().unwrap()));
        assert!(Listen::is_this_machine("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!Listen::is_this_machine("203.0.113.7".parse().unwrap()));
    }
}
