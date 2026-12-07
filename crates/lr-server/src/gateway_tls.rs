//! Native gateway TLS and HTTP on one socket.

use std::{
    io::{self, BufReader, Write},
    net::{IpAddr, SocketAddr},
    path::Path,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    extract::{connect_info::Connected, ConnectInfo, Request},
    middleware::Next,
    response::Response,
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
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;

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
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) trait GatewayStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> GatewayStream for T {}

type GatewayIo = Box<dyn GatewayStream>;
type Accepted = (GatewayIo, GatewayConnection);
type Handshake = Pin<Box<dyn Future<Output = io::Result<Accepted>> + Send>>;

pub(crate) struct GatewayListener {
    tcp: TcpListener,
    acceptor: Option<TlsAcceptor>,
    allow_remote_http: bool,
    pending: FuturesUnordered<Handshake>,
}

impl GatewayListener {
    pub(crate) fn new(
        tcp: TcpListener,
        tls: Option<Arc<rustls::ServerConfig>>,
        allow_remote_http: bool,
    ) -> Self {
        Self {
            tcp,
            acceptor: tls.map(TlsAcceptor::from),
            allow_remote_http,
            pending: FuturesUnordered::new(),
        }
    }
}

impl Listener for GatewayListener {
    type Io = GatewayIo;
    type Addr = GatewayConnection;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let Some(acceptor) = &self.acceptor else {
            let (tcp, peer) = Listener::accept(&mut self.tcp).await;
            let addresses = GatewayConnection::from_socket(&tcp, peer);
            return (Box::new(tcp), addresses);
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
                    if self.pending.len() < MAX_PENDING_HANDSHAKES =>
                {
                    let acceptor = acceptor.clone();
                    let addresses = GatewayConnection::from_socket(&tcp, peer);
                    let allow_http = self.allow_remote_http || peer.ip().to_canonical().is_loopback();
                    self.pending.push(Box::pin(async move {
                        let io = tokio::time::timeout(
                            HANDSHAKE_TIMEOUT,
                            negotiate(tcp, acceptor, allow_http),
                        )
                        .await??;
                        Ok((io, addresses))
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
        })
    }
}

async fn negotiate(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    allow_http: bool,
) -> io::Result<GatewayIo> {
    // All supported TLS versions begin with a handshake record. Peek so
    // neither the TLS implementation nor Hyper loses any bytes.
    let mut first = [0];
    match (tcp.peek(&mut first).await?, first[0]) {
        (0, _) => Err(io::ErrorKind::UnexpectedEof.into()),
        (_, 0x16) => Ok(Box::new(acceptor.accept(tcp).await?)),
        _ if allow_http => Ok(Box::new(tcp)),
        _ => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "HTTPS is required for remote gateway connections",
        )),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GatewayConnection {
    pub(crate) peer: SocketAddr,
    pub(crate) local: Option<SocketAddr>,
}

impl GatewayConnection {
    fn from_socket(tcp: &TcpStream, peer: SocketAddr) -> Self {
        Self {
            peer,
            local: tcp.local_addr().ok(),
        }
    }
}

impl Connected<IncomingStream<'_, GatewayListener>> for GatewayConnection {
    fn connect_info(stream: IncomingStream<'_, GatewayListener>) -> Self {
        stream.remote_addr().clone()
    }
}

// The HTTP and HTTPS acceptors both provide the real socket peer to the
// existing authentication and logging middleware.
pub(crate) async fn set_peer(mut request: Request, next: Next) -> Response {
    if let Some(ConnectInfo(addresses)) = request
        .extensions()
        .get::<ConnectInfo<GatewayConnection>>()
        .cloned()
    {
        request.extensions_mut().insert(ConnectInfo(addresses.peer));
    }
    next.run(request).await
}
