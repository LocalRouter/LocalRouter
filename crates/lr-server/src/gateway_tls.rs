//! Native gateway TLS and HTTP on one socket.

use std::{
    collections::HashMap,
    io::{self, BufReader, Write},
    net::{IpAddr, SocketAddr},
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{self, Poll},
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    extract::connect_info::Connected,
    serve::{IncomingStream, Listener},
};
use futures::{stream::FuturesUnordered, Future, StreamExt};
use lr_config::GatewayTlsConfig;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::ServerName;
use time::{Duration as CertificateDuration, OffsetDateTime};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;

use crate::port_sharing::PortSharing;

/// Generate a CA for this single gateway certificate. The CA signing key is
/// discarded. Only the gateway's leaf key is written to disk.
pub fn generate_gateway_certificate(
    parent: &Path,
    hosts: Vec<String>,
    hostname: Option<String>,
) -> Result<GatewayTlsConfig> {
    if let Some(hostname) = &hostname {
        ServerName::try_from(hostname.as_str())
            .context("The HTTPS hostname must be a DNS name or IP address")?;
    }
    let mut names = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    names.extend(hosts.into_iter().filter_map(|host| {
        let address = host.parse::<IpAddr>().ok()?;
        (!address.is_unspecified()).then(|| address.to_string())
    }));
    names.extend(hostname.iter().cloned());
    names.sort_unstable();
    names.dedup();

    let now = OffsetDateTime::now_utc();
    let mut ca = CertificateParams::new(Vec::new())?;
    ca.distinguished_name
        .push(DnType::CommonName, "LocalRouter Gateway CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    ca.not_before = now - CertificateDuration::days(1);
    ca.not_after = now + CertificateDuration::days(365);
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca.self_signed(&ca_key)?;
    let issuer = Issuer::new(ca, ca_key);

    let key = KeyPair::generate()?;
    let mut server = CertificateParams::new(names)?;
    server
        .distinguished_name
        .push(DnType::CommonName, "LocalRouter Gateway");
    server.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    server.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    server.not_before = now - CertificateDuration::days(1);
    server.not_after = now + CertificateDuration::days(365);
    let certificate = server.signed_by(&key, &issuer)?;

    let dir = parent.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(parent).context("Create gateway certificate storage")?;
    std::fs::create_dir(&dir).context("Create gateway certificate directory")?;
    let certificate_path = dir.join("certificate.pem");
    let trust_certificate_path = dir.join("ca.pem");
    let private_key_path = dir.join("key.pem");
    let write = || -> io::Result<()> {
        std::fs::write(&certificate_path, certificate.pem())?;
        std::fs::write(&trust_certificate_path, ca_cert.pem())?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let pem = zeroize::Zeroizing::new(key.serialize_pem());
        options.open(&private_key_path)?.write_all(pem.as_bytes())?;
        Ok(())
    };
    if let Err(error) = write() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(error).context("Write gateway certificate files");
    }
    Ok(GatewayTlsConfig::Pem {
        certificate_path,
        private_key_path,
        hostname,
        trust_certificate_path: Some(trust_certificate_path),
        allow_remote_http: false,
    })
}

pub fn load_gateway_tls(config: &GatewayTlsConfig) -> Result<Option<Arc<rustls::ServerConfig>>> {
    let GatewayTlsConfig::Pem {
        certificate_path,
        private_key_path,
        hostname,
        ..
    } = config
    else {
        return Ok(None);
    };

    let file = std::fs::File::open(certificate_path)
        .with_context(|| format!("Open HTTPS certificate {}", certificate_path.display()))?;
    let certificates = rustls_pemfile::certs(&mut BufReader::new(file))
        .collect::<io::Result<Vec<_>>>()
        .context("Read HTTPS certificate chain")?;
    let leaf = certificates
        .first()
        .context("The HTTPS certificate file contains no PEM certificates")?;
    if let Some(hostname) = hostname {
        let name = ServerName::try_from(hostname.as_str())
            .context("The HTTPS hostname must be a DNS name or IP address")?;
        let leaf = rustls::server::ParsedCertificate::try_from(leaf)?;
        rustls::client::verify_server_name(&leaf, &name)
            .with_context(|| format!("The certificate does not cover {hostname}"))?;
    }

    let file = std::fs::File::open(private_key_path)
        .with_context(|| format!("Open HTTPS private key {}", private_key_path.display()))?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(file))
        .context("Read HTTPS private key")?
        .context("The HTTPS key file contains no supported PEM private key")?;
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(certificates, key)
    .context("Configure HTTPS certificate and private key")?;
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Some(Arc::new(tls)))
}

const MAX_PENDING_HANDSHAKES: usize = 64;
/// While everyone may use plain HTTP, whoever has sent nothing yet is pending
/// too, such as a connection opened in advance.
const MAX_PENDING_OPTIONAL_TLS: usize = 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub trait GatewayStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> GatewayStream for T {}

type GatewayIo = Box<dyn GatewayStream>;
type Accepted = (GatewayIo, GatewayConnection);
type Handshake = Pin<Box<dyn Future<Output = io::Result<Accepted>> + Send>>;

/// Accepts HTTPS, and plain HTTP from this machine, on one socket. Without a
/// TLS configuration it accepts plain HTTP from everywhere, and HTTPS as well
/// while the port is shared with a service that has a certificate.
pub struct GatewayListener {
    tcp: TcpListener,
    acceptor: Option<TlsAcceptor>,
    hostname: Option<Arc<str>>,
    allow_remote_http: bool,
    sharing: PortSharing,
    pending: FuturesUnordered<Handshake>,
    limits: Option<Limits>,
}

/// Bounds what one listener's connections can take from the process.
struct Limits {
    total: usize,
    per_peer: usize,
    open: OpenConnections,
}

type OpenConnections = Arc<parking_lot::Mutex<HashMap<IpAddr, usize>>>;

impl Limits {
    /// A place for a connection from `peer`, or `None` when it has too many.
    fn admit(&self, peer: IpAddr) -> Option<Place> {
        let peer = peer.to_canonical();
        let mut open = self.open.lock();
        let of_peer = open.get(&peer).copied().unwrap_or(0);
        if of_peer >= self.per_peer || open.values().sum::<usize>() >= self.total {
            return None;
        }
        open.insert(peer, of_peer + 1);
        Some(Place {
            open: self.open.clone(),
            peer,
        })
    }
}

/// Held as long as the connection is open.
struct Place {
    open: OpenConnections,
    peer: IpAddr,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.open.lock();
        match open.get_mut(&self.peer) {
            Some(count) if *count > 1 => *count -= 1,
            _ => drop(open.remove(&self.peer)),
        }
    }
}

fn placed(io: GatewayIo, place: Option<Place>) -> GatewayIo {
    match place {
        None => io,
        Some(place) => Box::new(Placed { io, _place: place }),
    }
}

struct Placed {
    io: GatewayIo,
    _place: Place,
}

impl AsyncRead for Placed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Placed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

impl GatewayListener {
    /// Close connections beyond `total`, or beyond `per_peer` from one
    /// address, instead of accepting them.
    pub fn limit(mut self, total: usize, per_peer: usize) -> Self {
        self.limits = Some(Limits {
            total,
            per_peer,
            open: Default::default(),
        });
        self
    }

    pub fn new(
        tcp: TcpListener,
        tls: Option<Arc<rustls::ServerConfig>>,
        hostname: Option<Arc<str>>,
        allow_remote_http: bool,
    ) -> Self {
        Self {
            tcp,
            acceptor: tls.map(TlsAcceptor::from),
            hostname,
            allow_remote_http,
            sharing: PortSharing::default(),
            pending: FuturesUnordered::new(),
            limits: None,
        }
    }

    pub(crate) fn share(mut self, sharing: PortSharing) -> Self {
        self.sharing = sharing;
        self
    }
}

impl Listener for GatewayListener {
    type Io = GatewayIo;
    type Addr = GatewayConnection;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let limits = self.limits.as_ref();
        // `None` for a connection beyond the limits, which closes when dropped.
        let admit = |peer: SocketAddr| match limits {
            None => Some(None),
            Some(limits) => match limits.admit(peer.ip()) {
                Some(place) => Some(Some(place)),
                None => {
                    tracing::debug!(%peer, "Too many connections");
                    None
                }
            },
        };
        let max_pending = if self.acceptor.is_some() {
            MAX_PENDING_HANDSHAKES
        } else {
            MAX_PENDING_OPTIONAL_TLS
        };
        loop {
            tokio::select! {
                Some(connection) = self.pending.next(), if !self.pending.is_empty() => {
                    match connection {
                        Ok(accepted) => return accepted,
                        Err(error) => tracing::debug!(%error, "Gateway connection rejected"),
                    }
                }
                (tcp, peer) = Listener::accept(&mut self.tcp),
                    if self.pending.len() < max_pending =>
                {
                    let Some(place) = admit(peer) else { continue };
                    let mut addresses =
                        GatewayConnection::from_socket(&tcp, peer, self.hostname.clone());
                    let (acceptor, http) = match &self.acceptor {
                        Some(acceptor) if self.allow_remote_http
                            || peer.ip().to_canonical().is_loopback() =>
                        {
                            (acceptor.clone(), PlainHttp::Allowed)
                        }
                        Some(acceptor) => (acceptor.clone(), PlainHttp::Refused),
                        None => match self.sharing.tls() {
                            Some(tls) => (TlsAcceptor::from(tls), PlainHttp::Expected),
                            None => return (placed(Box::new(tcp), place), addresses),
                        },
                    };
                    self.pending.push(Box::pin(async move {
                        let (io, encrypted) = negotiate(tcp, acceptor, http).await?;
                        addresses.encrypted = encrypted;
                        Ok((placed(io, place), addresses))
                    }));
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        let addr = self.tcp.local_addr()?;
        Ok(GatewayConnection {
            peer: addr,
            local: Some(addr),
            hostname: self.hostname.clone(),
            encrypted: false,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlainHttp {
    Refused,
    Allowed,
    /// The usual case, so a client that takes its time gets it.
    Expected,
}

/// The stream to read requests from, and whether it is encrypted.
async fn negotiate(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    http: PlainHttp,
) -> io::Result<(GatewayIo, bool)> {
    // All supported TLS versions begin with a handshake record. Peek so
    // neither the TLS implementation nor Hyper loses any bytes.
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    let mut first = [0];
    let peeked = match tokio::time::timeout_at(deadline, tcp.peek(&mut first)).await {
        Ok(peeked) => peeked?,
        Err(_) if http == PlainHttp::Expected => return Ok((Box::new(tcp), false)),
        Err(elapsed) => return Err(elapsed.into()),
    };
    match (peeked, first[0]) {
        (0, _) => Err(io::ErrorKind::UnexpectedEof.into()),
        (_, 0x16) => {
            let tls = tokio::time::timeout_at(deadline, acceptor.accept(tcp)).await??;
            Ok((Box::new(tls), true))
        }
        _ if http != PlainHttp::Refused => Ok((Box::new(tcp), false)),
        _ => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "HTTPS is required for remote gateway connections",
        )),
    }
}

#[derive(Clone, Debug)]
pub struct GatewayConnection {
    pub peer: SocketAddr,
    pub local: Option<SocketAddr>,
    pub hostname: Option<Arc<str>>,
    /// With TLS that ends here.
    pub encrypted: bool,
}

impl GatewayConnection {
    fn from_socket(tcp: &TcpStream, peer: SocketAddr, hostname: Option<Arc<str>>) -> Self {
        Self {
            peer,
            local: tcp.local_addr().ok(),
            hostname,
            encrypted: false,
        }
    }
}

impl Connected<IncomingStream<'_, GatewayListener>> for GatewayConnection {
    fn connect_info(stream: IncomingStream<'_, GatewayListener>) -> Self {
        stream.remote_addr().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn connections_beyond_the_limit_are_closed_until_others_end() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let mut listener = GatewayListener::new(tcp, None, None, false).limit(10, 2);
        let connect = || async { TcpStream::connect(address).await.unwrap() };

        let _first = connect().await;
        let (first, _) = listener.accept().await;
        let mut second = connect().await;
        let (mut accepted, _) = listener.accept().await;
        second.write_all(b"hi").await.unwrap();
        let mut read = [0; 2];
        accepted.read_exact(&mut read).await.unwrap();
        assert_eq!(&read, b"hi");

        let mut refused = connect().await;
        let waiting = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
        assert!(waiting.is_err());
        // Closed: an end or a reset, but no wait.
        assert!(!matches!(refused.read(&mut read).await, Ok(n) if n > 0));

        drop(first);
        let _third = connect().await;
        listener.accept().await;
    }

    #[tokio::test]
    async fn a_shared_port_is_patient_with_silent_clients() {
        struct Sharer(Arc<rustls::ServerConfig>);
        #[async_trait::async_trait]
        impl crate::PortSharer for Sharer {
            fn claim(&self, _: &str) -> Option<axum::Router> {
                None
            }
            fn tls(&self) -> Option<Arc<rustls::ServerConfig>> {
                Some(self.0.clone())
            }
            async fn make_room(&self) {}
            fn gateway_listens(&self, _: Option<crate::GatewaySockets>) {}
        }
        let dir = tempfile::tempdir().unwrap();
        let tls = generate_gateway_certificate(dir.path(), Vec::new(), None).unwrap();
        let tls = load_gateway_tls(&tls).unwrap().unwrap();
        let sharer: Arc<dyn crate::PortSharer> = Arc::new(Sharer(tls));
        let sharing = PortSharing::default();
        sharing.set(&sharer);
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let mut listener = GatewayListener::new(tcp, None, None, false).share(sharing);

        // It is not cut off for having sent nothing, only handed on later.
        let mut silent = TcpStream::connect(address).await.unwrap();
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .err()
            .expect("it could still begin with TLS");
        tokio::time::pause();
        let (mut accepted, connection) = listener.accept().await;
        tokio::time::resume();
        assert!(!connection.encrypted);
        silent.write_all(b"hi").await.unwrap();
        let mut read = [0; 2];
        accepted.read_exact(&mut read).await.unwrap();
        assert_eq!(&read, b"hi");

        // Without the sharer everything is plain HTTP again, at once.
        drop(sharer);
        let _plain = TcpStream::connect(address).await.unwrap();
        let (_, connection) = listener.accept().await;
        assert!(!connection.encrypted);
    }

    #[test]
    fn one_peer_cannot_take_every_place() {
        let limits = Limits {
            total: 3,
            per_peer: 2,
            open: Default::default(),
        };
        let (a, b) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        let held = [limits.admit(a), limits.admit(a)];
        assert!(held.iter().all(Option::is_some));
        assert!(limits.admit("::ffff:192.0.2.1".parse().unwrap()).is_none());
        let other = limits.admit(b);
        assert!(other.is_some());
        assert!(limits.admit(b).is_none());
        drop(held);
        assert!(limits.admit(b).is_some());
        drop(other);
        assert!(limits.open.lock().is_empty());
    }
}
