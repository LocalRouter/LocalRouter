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
use chrono::{DateTime, Utc};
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

/// When the certificate in this PEM file expires.
pub fn certificate_expiry(certificate_path: &Path) -> Result<DateTime<Utc>> {
    let pem = std::fs::read(certificate_path)
        .with_context(|| format!("Open HTTPS certificate {}", certificate_path.display()))?;
    let leaf = rustls_pemfile::certs(&mut pem.as_slice())
        .next()
        .context("The HTTPS certificate file contains no PEM certificates")??;
    let (_, leaf) = x509_parser::parse_x509_certificate(&leaf).context("Parse the certificate")?;
    DateTime::from_timestamp(leaf.validity().not_after.timestamp(), 0)
        .context("The certificate's expiry date is out of range")
}

/// How long before its certificate expires the gateway begins to say so.
const EXPIRY_NOTICE: chrono::Duration = chrono::Duration::days(30);

/// What to tell about a certificate that expires at `expiry`, if anything.
fn expiry_notice(expiry: DateTime<Utc>, now: DateTime<Utc>) -> Option<&'static str> {
    if expiry <= now {
        Some("The HTTPS certificate has expired, clients will refuse it")
    } else if expiry - now < EXPIRY_NOTICE {
        Some("The HTTPS certificate expires soon")
    } else {
        None
    }
}

/// Log that the certificate has expired or soon will. It is still served:
/// refusing it would also take plain HTTP away from local apps.
pub(crate) fn warn_about_expiry(config: &GatewayTlsConfig) {
    let GatewayTlsConfig::Pem {
        certificate_path, ..
    } = config
    else {
        return;
    };
    match certificate_expiry(certificate_path) {
        Ok(expiry) => {
            if let Some(notice) = expiry_notice(expiry, Utc::now()) {
                tracing::warn!(certificate = %certificate_path.display(), %expiry, "{notice}");
            }
        }
        Err(error) => tracing::warn!("Could not read when the certificate expires: {error:#}"),
    }
}

/// Connections of one listener that have sent nothing yet, or are still in
/// their TLS handshake.
const MAX_PENDING: usize = 1024;
/// Of one address of another machine.
const MAX_PENDING_PER_PEER: usize = 128;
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
    pending_limits: PendingLimits,
    limits: Option<Limits>,
}

/// Bounds what one listener's connections can take from the process.
struct Limits {
    total: usize,
    per_peer: usize,
    open: OpenConnections,
}

type OpenConnections = Arc<parking_lot::Mutex<HashMap<IpAddr, usize>>>;

/// Bounds the connections in [`GatewayListener::pending`]. Other machines
/// cannot take the places of this one, nor one address those of the others.
struct PendingLimits {
    remote: Limits,
    local: Limits,
}

impl Default for PendingLimits {
    fn default() -> Self {
        Self {
            remote: Limits::new(MAX_PENDING, MAX_PENDING_PER_PEER),
            local: Limits::new(MAX_PENDING, MAX_PENDING),
        }
    }
}

impl PendingLimits {
    fn admit(&self, peer: IpAddr) -> Option<Place> {
        if peer.to_canonical().is_loopback() {
            self.local.admit(peer)
        } else {
            self.remote.admit(peer)
        }
    }
}

impl Limits {
    fn new(total: usize, per_peer: usize) -> Self {
        Self {
            total,
            per_peer,
            open: Default::default(),
        }
    }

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

/// Held as long as the connection is open, or pending.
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
        self.limits = Some(Limits::new(total, per_peer));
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
            pending_limits: PendingLimits::default(),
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
        loop {
            tokio::select! {
                Some(connection) = self.pending.next(), if !self.pending.is_empty() => {
                    match connection {
                        Ok(accepted) => return accepted,
                        Err(error) => tracing::debug!(%error, "Gateway connection rejected"),
                    }
                }
                (tcp, peer) = Listener::accept(&mut self.tcp) => {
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
                    // Accepted before it is counted: a connection left waiting
                    // in the backlog could be anyone's, and hold up the rest.
                    let Some(pending) = self.pending_limits.admit(peer.ip()) else {
                        tracing::debug!(%peer, "Too many connections without a request");
                        continue;
                    };
                    self.pending.push(Box::pin(async move {
                        let _pending = pending;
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

    /// Connections that send nothing hold up nobody else.
    #[tokio::test]
    async fn silent_connections_do_not_keep_local_apps_out() {
        let dir = tempfile::tempdir().unwrap();
        let tls = generate_gateway_certificate(dir.path(), Vec::new(), None).unwrap();
        let tls = load_gateway_tls(&tls).unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let mut listener = GatewayListener::new(tcp, tls, None, false);
        // As many as other machines may have pending.
        let mut remote = Vec::new();
        for peer in 0..=u8::MAX {
            let peer = IpAddr::from([192, 0, 2, peer]);
            while let Some(place) = listener.pending_limits.admit(peer) {
                remote.push(place);
            }
        }
        assert_eq!(remote.len(), MAX_PENDING);
        let mut silent = Vec::new();
        for _ in 0..100 {
            silent.push(TcpStream::connect(address).await.unwrap());
        }

        let mut app = TcpStream::connect(address).await.unwrap();
        app.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let (_, connection) = tokio::time::timeout(Duration::from_secs(1), listener.accept())
            .await
            .expect("a local app is accepted");
        assert_eq!(connection.peer, app.local_addr().unwrap());
    }

    #[test]
    fn one_machine_cannot_take_every_pending_place() {
        let pending = PendingLimits::default();
        let one = "192.0.2.1".parse().unwrap();
        let held: Vec<_> = std::iter::from_fn(|| pending.admit(one)).collect();
        assert_eq!(held.len(), MAX_PENDING_PER_PEER);
        assert!(pending.admit("192.0.2.2".parse().unwrap()).is_some());
        assert!(pending.admit("::ffff:127.0.0.1".parse().unwrap()).is_some());
        drop(held);
        assert!(pending.admit(one).is_some());
    }

    #[test]
    fn an_expiring_certificate_is_noticed_and_still_served() {
        let dir = tempfile::tempdir().unwrap();
        let certificate_path = dir.path().join("certificate.pem");
        let private_key_path = dir.path().join("key.pem");
        let now = Utc::now();
        let expiry_in = |days: i64| {
            let key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
            params.not_before = OffsetDateTime::now_utc() - CertificateDuration::days(400);
            params.not_after = OffsetDateTime::now_utc() + CertificateDuration::days(days);
            let certificate = params.self_signed(&key).unwrap();
            std::fs::write(&certificate_path, certificate.pem()).unwrap();
            std::fs::write(&private_key_path, key.serialize_pem()).unwrap();
            let expiry = certificate_expiry(&certificate_path).unwrap();
            assert!(
                (expiry - now - chrono::Duration::days(days))
                    .num_minutes()
                    .abs()
                    < 5
            );
            expiry
        };
        assert_eq!(expiry_notice(expiry_in(300), now), None);
        assert!(expiry_notice(expiry_in(10), now).unwrap().contains("soon"));
        let expired = expiry_in(-1);
        assert!(expiry_notice(expired, now).unwrap().contains("has expired"));
        let config = GatewayTlsConfig::Pem {
            certificate_path: certificate_path.clone(),
            private_key_path,
            hostname: None,
            trust_certificate_path: None,
            allow_remote_http: false,
        };
        assert!(load_gateway_tls(&config).unwrap().is_some());
        std::fs::write(&certificate_path, "").unwrap();
        assert!(certificate_expiry(&certificate_path).is_err());
    }

    #[test]
    fn one_peer_cannot_take_every_place() {
        let limits = Limits::new(3, 2);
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
