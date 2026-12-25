//! The control API's socket.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::Router;
use lr_config::{ControlConfig, ControlTls, GatewayTlsConfig, ServerConfig};
use lr_control::EndpointFile;
use lr_server::{GatewayConnection, GatewayListener, GatewaySockets};
use parking_lot::Mutex;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::routes::{self, Alone};
use super::tls::{self, Certificate};
use super::{ControlApi, Status};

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
    pub encryption: Encryption,
    /// The port is the gateway's.
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Encryption {
    Off,
    /// With the control API's certificate.
    Own,
    /// With the gateway's, because one socket presents one certificate.
    Gateway(GatewayTlsConfig),
}

impl Listen {
    pub fn separate(config: &ControlConfig) -> Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        let ips = config.listen_ips().map_err(|e| e.to_string())?;
        Ok(Self {
            addresses: ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, config.port))
                .collect(),
            encryption: match config.tls {
                ControlTls::Off => Encryption::Off,
                ControlTls::SelfSigned => Encryption::Own,
            },
            shared: false,
        })
    }

    pub fn shared(gateway: GatewaySockets) -> Self {
        Self {
            addresses: gateway.addresses,
            encryption: match gateway.tls {
                GatewayTlsConfig::Off => Encryption::Own,
                tls => Encryption::Gateway(tls),
            },
            shared: true,
        }
    }

    /// Where the gateway would listen.
    pub fn instead_of_gateway(gateway: &ServerConfig) -> Result<Self, String> {
        let ips = gateway.listen_ips().map_err(|e| e.to_string())?;
        Ok(Self::shared(GatewaySockets {
            addresses: ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, gateway.port))
                .collect(),
            tls: gateway.tls.clone(),
        }))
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
fn public_urls(encryption: &Encryption, bound: &[SocketAddr]) -> Vec<String> {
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
    let scheme = match encryption {
        Encryption::Off => "http",
        Encryption::Own | Encryption::Gateway(_) => "https",
    };
    let by_address = addresses
        .iter()
        .map(|address| url(scheme, address.ip(), address.port()));
    // The name the gateway's certificate is for.
    let by_name = match (encryption, addresses.first()) {
        (
            Encryption::Gateway(GatewayTlsConfig::Pem {
                hostname: Some(name),
                ..
            }),
            Some(address),
        ) => Some(format!("https://{name}:{}", address.port())),
        _ => None,
    };
    by_name.into_iter().chain(by_address).collect()
}

fn url(scheme: &str, ip: IpAddr, port: u16) -> String {
    format!("{scheme}://{}", SocketAddr::new(ip, port))
}

/// The control API at one address, whichever sockets it is reached through.
pub(super) struct Service {
    pub listen: Listen,
    pub router: Router,
    certificate: Option<Certificate>,
    /// Ends event streams.
    stop: CancellationToken,
}

impl Service {
    pub async fn new(api: &Arc<ControlApi>, listen: Listen) -> Result<Arc<Self>> {
        let dir = lr_utils::paths::config_dir()?;
        let encryption = listen.encryption.clone();
        let certificate =
            tokio::task::spawn_blocking(move || tls::load(&dir, &encryption)).await??;
        let stop = CancellationToken::new();
        let alone = if listen.shared {
            Alone::GatewayStopped
        } else {
            Alone::OwnPort
        };
        Ok(Arc::new(Self {
            router: routes::router(api.clone(), stop.clone(), alone),
            listen,
            certificate,
            stop,
        }))
    }

    pub fn tls(&self) -> Option<Arc<rustls::ServerConfig>> {
        Some(self.certificate.as_ref()?.config.clone())
    }

    /// Let UIs on this machine find it, and say how others do.
    fn publish(&self, token: &str, bound: &[SocketAddr], waiting: &[SocketAddr]) -> Status {
        let fingerprint = self.certificate.as_ref().map(|c| c.fingerprint.clone());
        // Until an address is there, UIs on this machine find the first later.
        if let Some(url) = local_url(bound) {
            let endpoint = EndpointFile {
                url,
                token: token.to_string(),
                fingerprint: fingerprint.clone(),
                pid: std::process::id(),
                version: crate::VERSION.to_string(),
            };
            let written = lr_utils::paths::config_dir()
                .map_err(anyhow::Error::from)
                .and_then(|dir| Ok(endpoint.write(&dir)?));
            if let Err(e) = written {
                warn!("Local UIs cannot find this server: {e}");
            }
        }
        Status {
            urls: public_urls(&self.listen.encryption, bound),
            waiting: waiting.iter().map(SocketAddr::ip).collect(),
            fingerprint,
            error: None,
        }
    }

    fn accept(&self, tcp: TcpListener, closing: CancellationToken) -> JoinHandle<()> {
        // As on the gateway's own sockets: apps get to read that it is off.
        let http_from_everywhere = match &self.listen.encryption {
            Encryption::Off => false,
            Encryption::Own => self.listen.shared,
            Encryption::Gateway(tls) => matches!(
                tls,
                GatewayTlsConfig::Pem {
                    allow_remote_http: true,
                    ..
                }
            ),
        };
        let listener = GatewayListener::new(tcp, self.tls(), None, http_from_everywhere)
            .limit(MAX_CONNECTIONS, MAX_CONNECTIONS_PER_PEER);
        let router = self
            .router
            .clone()
            .into_make_service_with_connect_info::<GatewayConnection>();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, router)
                .with_graceful_shutdown(closing.cancelled_owned())
                .await
            {
                tracing::error!("Remote control stopped: {e}");
            }
        })
    }
}

/// Sockets of the control API's own.
pub(super) struct Sockets {
    /// Stops accepting. Commands in progress still answer: one of them may be
    /// the reason. Event streams go on until their service stops.
    closing: CancellationToken,
    accepting: Arc<Mutex<Vec<JoinHandle<()>>>>,
    waiting: Option<JoinHandle<()>>,
}

impl Sockets {
    /// Returns once the port is free.
    pub async fn close(mut self) {
        self.closing.cancel();
        // First, because it adds to the others.
        if let Some(waiting) = self.waiting.take() {
            waiting.abort();
            let _ = waiting.await;
        }
        let accepting = std::mem::take(&mut *self.accepting.lock());
        for task in accepting {
            // It would wait for the open connections, which are not its own.
            task.abort();
            let _ = task.await;
        }
    }
}

pub(super) struct Running {
    pub service: Arc<Service>,
    pub status: Status,
    /// `None` while the gateway's sockets do.
    pub sockets: Option<Sockets>,
    /// The sockets it had made way for the gateway's.
    pub moved: bool,
}

impl Running {
    pub async fn stop(self) {
        if let Some(sockets) = self.sockets {
            sockets.close().await;
        }
        self.service.end();
    }
}

impl Service {
    /// End the event streams. UIs on this machine no longer find it.
    pub fn end(&self) {
        self.stop.cancel();
        if let Ok(dir) = lr_utils::paths::config_dir() {
            EndpointFile::remove(&dir);
        }
    }
}

pub(super) async fn start(api: Arc<ControlApi>, service: Arc<Service>) -> Result<Running> {
    if !api.needs_sockets(&service.listen) {
        let status = service.publish(&api.local_token, &service.listen.addresses, &[]);
        info!(addresses = ?service.listen.addresses, "Remote control answers on the gateway's port");
        return Ok(Running {
            service,
            status,
            sockets: None,
            moved: false,
        });
    }

    // An address may be of a network this machine joins later, such as a VPN
    // that starts after LocalRouter. The others work meanwhile.
    let mut open = Vec::new();
    let mut waiting = Vec::new();
    // With port 0 the system chooses for the first address.
    let mut port = None;
    for address in &service.listen.addresses {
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

    let closing = CancellationToken::new();
    let mut bound = Vec::new();
    let mut accepting = Vec::new();
    for tcp in open {
        bound.push(tcp.local_addr()?);
        accepting.push(service.accept(tcp, closing.clone()));
    }
    let accepting = Arc::new(Mutex::new(accepting));
    let status = service.publish(&api.local_token, &bound, &waiting);
    info!(addresses = ?bound, "Remote control listening");
    let mut waits = None;
    if !waiting.is_empty() {
        warn!(addresses = ?waiting, "Remote control waits for addresses this machine does not have");
        let (service, accepting, closing) = (service.clone(), accepting.clone(), closing.clone());
        waits = Some(tokio::spawn(async move {
            while !waiting.is_empty() {
                tokio::time::sleep(WAIT_PAUSE).await;
                let mut absent = Vec::new();
                let before = bound.len();
                for address in waiting {
                    match TcpListener::bind(address).await {
                        Ok(tcp) => {
                            info!(%address, "Remote control listening");
                            bound.push(address);
                            let task = service.accept(tcp, closing.clone());
                            accepting.lock().push(task);
                        }
                        Err(_) => absent.push(address),
                    }
                }
                waiting = absent;
                if bound.len() > before {
                    api.listening(service.publish(&api.local_token, &bound, &waiting));
                }
            }
        }));
    }
    Ok(Running {
        service,
        status,
        sockets: Some(Sockets {
            closing,
            accepting,
            waiting: waits,
        }),
        moved: false,
    })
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
            public_urls(&Encryption::Own, &one),
            ["https://192.168.1.2:5"]
        );
        let local = addresses(&["[::1]:5"]);
        assert_eq!(local_url(&local).unwrap(), "http://[::1]:5");
        assert_eq!(public_urls(&Encryption::Off, &local), ["http://[::1]:5"]);
        assert_eq!(local_url(&[]), None);
    }

    #[test]
    fn other_machines_are_given_the_addresses_they_reach() {
        let some = addresses(&["100.64.0.10:5", "127.0.0.1:5", "192.168.1.2:5"]);
        assert_eq!(local_url(&some).unwrap(), "http://127.0.0.1:5");
        assert_eq!(
            public_urls(&Encryption::Own, &some),
            ["https://100.64.0.10:5", "https://192.168.1.2:5"]
        );
    }

    #[test]
    fn the_name_of_the_gateways_certificate_comes_first() {
        let tls = GatewayTlsConfig::Pem {
            certificate_path: "c.pem".into(),
            private_key_path: "k.pem".into(),
            hostname: Some("box.example.com".into()),
            trust_certificate_path: None,
            allow_remote_http: false,
        };
        assert_eq!(
            public_urls(&Encryption::Gateway(tls), &addresses(&["192.168.1.2:5"])),
            ["https://box.example.com:5", "https://192.168.1.2:5"]
        );
    }

    #[test]
    fn only_this_machine_counts_as_local() {
        assert!(Listen::is_this_machine("127.0.0.1".parse().unwrap()));
        assert!(Listen::is_this_machine("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!Listen::is_this_machine("203.0.113.7".parse().unwrap()));
    }
}
