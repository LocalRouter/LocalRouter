//! Traffic the proxy forwards without inspecting it: blind `CONNECT` tunnels
//! and plain-HTTP requests.
//!
//! `HTTPS_PROXY` is process-wide, so a tool's git, package-manager and
//! telemetry traffic arrives here too. It is forwarded unchanged and reported
//! to the interceptor with its destination and byte volume only.

use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderValue, CONNECTION, UPGRADE};
use hyper::service::service_fn;
use hyper::upgrade::OnUpgrade;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;

use crate::error::ProxyError;
use crate::interceptor::{ClientCtx, PassthroughExchange};
use crate::transport::{
    bad_gateway, header_lists, write_status, BoxedBody, ConnectReq, PlainReq, ProxyContext,
    UpstreamBody,
};

/// The two addresses of an accepted connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ends {
    pub(crate) peer: IpAddr,
    pub(crate) local: IpAddr,
}

impl Ends {
    pub(crate) fn of(client: &TcpStream) -> io::Result<Self> {
        Ok(Self {
            peer: client.peer_addr()?.ip().to_canonical(),
            local: client.local_addr()?.ip().to_canonical(),
        })
    }

    /// The client runs on this machine: it came over the loopback, or from
    /// the very address it connected to.
    fn same_machine(&self) -> bool {
        self.peer.is_loopback() || self.peer == self.local
    }

    /// Whether a client may be connected to `destination`. One on another
    /// machine (the listener is open to the network) must not reach through
    /// the proxy what listens on this machine's loopback, such as a local
    /// provider without authentication. Its network addresses are not
    /// refused: that client can reach what listens there without the proxy.
    fn may_reach(&self, destination: IpAddr) -> bool {
        if self.same_machine() {
            return true;
        }
        let destination = destination.to_canonical();
        let link_local = match destination {
            IpAddr::V4(ip) => ip.is_link_local(),
            IpAddr::V6(ip) => ip.is_unicast_link_local(),
        };
        // Connecting to the unspecified address reaches the local host.
        !(destination.is_loopback() || destination.is_unspecified() || link_local)
    }

    /// Connect to a destination this client asked for.
    async fn connect(&self, host: &str, port: u16) -> Result<TcpStream, NotConnected> {
        // Connects to the addresses checked here, so a name cannot resolve
        // to another one in between.
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
        if !addresses.iter().all(|at| self.may_reach(at.ip())) {
            return Err(NotConnected::Refused);
        }
        Ok(TcpStream::connect(&addresses[..]).await?)
    }
}

/// Why a client's destination was not connected to.
enum NotConnected {
    /// [`Ends::may_reach`] forbids it.
    Refused,
    Failed(io::Error),
}

impl From<io::Error> for NotConnected {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

impl NotConnected {
    /// Record the failure and answer the client.
    async fn answer(self, client: &mut (impl AsyncWrite + Unpin), event: Event<'_>) {
        let (status, error) = match self {
            Self::Refused => (
                "403 Forbidden",
                "refused: a client on another machine cannot reach this machine's local addresses"
                    .to_string(),
            ),
            Self::Failed(e) => ("502 Bad Gateway", format!("upstream connect: {e}")),
        };
        tracing::info!("proxy passthrough {}: {error}", event.exchange.host);
        event.close(Some(error));
        let _ = write_status(client, status, "Connection: close\r\n").await;
    }
}

/// The monitor event of one passthrough, closed exactly once.
struct Event<'a> {
    ctx: &'a ProxyContext,
    id: Option<String>,
    exchange: PassthroughExchange,
    started: Instant,
}

impl<'a> Event<'a> {
    fn open(ctx: &'a ProxyContext, exchange: PassthroughExchange) -> Self {
        Self {
            id: ctx.interceptor.begin_passthrough(&exchange),
            ctx,
            exchange,
            started: Instant::now(),
        }
    }

    fn close(mut self, error: Option<String>) {
        self.exchange.error = error;
        self.exchange.latency_ms = Some(self.started.elapsed().as_millis() as u64);
        self.ctx
            .interceptor
            .end_passthrough(self.id.take(), &self.exchange);
    }

    /// Close with what a relay came to. A peer hanging up mid-copy is how
    /// connections normally end (TLS close without `close_notify`, a client
    /// Ctrl-C); the monitor only flags passthroughs that genuinely failed.
    fn finish(self, result: io::Result<()>) {
        self.close(
            result
                .err()
                .filter(|e| !is_normal_disconnect(e))
                .map(|e| e.to_string()),
        );
    }
}

/// Whether an I/O error is just the other end going away.
fn is_normal_disconnect(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        e.kind(),
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof | NotConnected
    )
}

/// A hyper error as an I/O error whose kind says whether a peer went away.
fn io_error(e: hyper::Error) -> io::Error {
    if e.is_incomplete_message() || e.is_canceled() || e.is_closed() || e.is_body_write_aborted() {
        return io::Error::new(io::ErrorKind::ConnectionAborted, e);
    }
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        if let Some(cause) = cause.downcast_ref::<io::Error>() {
            return io::Error::new(cause.kind(), e.to_string());
        }
        source = cause.source();
    }
    io::Error::other(e)
}

/// Blind byte tunnel — no decryption. The destination is recorded as a
/// passthrough (host/port and byte volume only) so accidental proxying is
/// visible; nothing inside the tunnel is ever read.
pub(crate) async fn tunnel<C>(
    mut client: C,
    ends: Ends,
    connect: &ConnectReq,
    client_ctx: &ClientCtx,
    ctx: &ProxyContext,
) -> Result<(), ProxyError>
where
    C: AsyncRead + AsyncWrite + Unpin,
{
    let mut event = Event::open(
        ctx,
        PassthroughExchange::tunnel(&client_ctx.client_id, &connect.host, connect.port),
    );

    // Connect upstream *before* confirming the tunnel, so an unreachable host
    // surfaces as a 502 the client understands rather than a tunnel that dies
    // the moment it is used.
    let mut upstream = match ends.connect(&connect.host, connect.port).await {
        Ok(upstream) => upstream,
        Err(e) => {
            e.answer(&mut client, event).await;
            return Ok(());
        }
    };
    if let Err(e) = client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
    {
        event.close(Some(format!("client left before the tunnel opened: {e}")));
        return Err(e.into());
    }

    let (mut client, volume) = Counted::new(client);
    let copied = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    event.exchange.bytes_sent = volume.read();
    event.exchange.bytes_received = volume.written();
    event.finish(copied.map(drop));
    Ok(())
}

/// Forward an absolute-form plain-HTTP request to its origin.
///
/// Some tools resolve `HTTPS_PROXY`/`ALL_PROXY` for `http://` URLs too. The
/// head was rewritten to origin-form with the hop-by-hop proxy headers
/// removed — the minimum a forward proxy must do.
///
/// One connection carries one request: clients pool plain-HTTP proxy
/// connections per proxy, so the next request may be for another origin, and
/// it carries the client's proxy credentials. Nothing after the first request
/// is read, and the client is told to close.
pub(crate) async fn forward_plain<C>(
    mut client: C,
    ends: Ends,
    plain: PlainReq,
    client_ctx: ClientCtx,
    ctx: Arc<ProxyContext>,
) -> Result<(), ProxyError>
where
    C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut event = Event::open(
        &ctx,
        PassthroughExchange {
            client_id: client_ctx.client_id,
            mode: lr_monitor::PassthroughMode::Http,
            path: Some(PassthroughExchange::strip_query(&plain.target)),
            method: Some(plain.method),
            host: plain.host,
            port: plain.port,
            ..Default::default()
        },
    );
    let upstream = match ends
        .connect(&event.exchange.host, event.exchange.port)
        .await
    {
        Ok(upstream) => upstream,
        Err(e) => {
            e.answer(&mut client, event).await;
            return Ok(());
        }
    };
    let (upstream, volume) = Counted::new(upstream);
    let relayed = relay_one_request(client, plain.head, upstream).await;
    event.exchange.bytes_sent = volume.written();
    event.exchange.bytes_received = volume.read();
    event.finish(relayed);
    Ok(())
}

/// Serve the single request that starts with `head` from `upstream`, then
/// close both connections. An upgrade (`ws://`) the origin accepts is relayed
/// until either side ends it.
async fn relay_one_request<C, U>(client: C, head: Vec<u8>, upstream: U) -> io::Result<()>
where
    C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    U: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (sender, connection) = hyper::client::conn::http1::Builder::new()
        .preserve_header_case(true)
        .handshake(TokioIo::new(upstream))
        .await
        .map_err(io_error)?;
    tokio::spawn(async move {
        let _ = connection.with_upgrades().await;
    });

    // The head was read already: put it back in front of the connection.
    let (read, write) = tokio::io::split(client);
    let client = tokio::io::join(io::Cursor::new(head).chain(read), write);
    let sender = Mutex::new(Some(sender));
    let outcome = Mutex::new(Outcome::default());
    let served = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .preserve_header_case(true)
        .auto_date_header(false)
        .serve_connection(
            TokioIo::new(client),
            service_fn(|request| {
                let sender = sender.lock().take();
                let outcome = &outcome;
                async move {
                    let sender =
                        sender.ok_or_else(|| io::Error::other("a second request was read"))?;
                    let (response, result) = exchange(sender, request).await;
                    *outcome.lock() = result;
                    Ok::<_, io::Error>(response)
                }
            }),
        )
        .with_upgrades()
        .await;

    match outcome.into_inner() {
        Outcome::Failed(error) => Err(error),
        Outcome::Upgraded(client, origin) => {
            let (client, origin) = tokio::try_join!(client, origin).map_err(io_error)?;
            tokio::io::copy_bidirectional(&mut TokioIo::new(client), &mut TokioIo::new(origin))
                .await
                .map(drop)
        }
        Outcome::Answered => served.map_err(io_error),
    }
}

/// What came of a forwarded request.
#[derive(Default)]
enum Outcome {
    #[default]
    Answered,
    /// The origin switched protocols; both sides continue as raw streams.
    Upgraded(OnUpgrade, OnUpgrade),
    Failed(io::Error),
}

async fn exchange(
    mut sender: hyper::client::conn::http1::SendRequest<UpstreamBody>,
    mut request: Request<Incoming>,
) -> (Response<BoxedBody>, Outcome) {
    let client_upgrade = hyper::upgrade::on(&mut request);
    let upgrading = asks_to_upgrade(request.headers());
    if !upgrading {
        single_use(request.headers_mut());
    }
    let (parts, body) = request.into_parts();
    // If the origin answers before the upload ended, the rest is drained so
    // the client can read the answer.
    let (tap, upload) = crate::tap::RequestTap::new(body, 0, false);
    let request = Request::from_parts(parts, tap.drain_when_abandoned().boxed_unsync());
    let mut response = match sender.send_request(request).await {
        Ok(response) => response,
        Err(e) => {
            // An upload the client abandoned surfaces here as well.
            let outcome = match upload.error() {
                Some(_) => Outcome::Answered,
                None => Outcome::Failed(io::Error::other(format!("upstream request: {e}"))),
            };
            return (bad_gateway(&format!("upstream request: {e}")), outcome);
        }
    };
    if upgrading && response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let origin_upgrade = hyper::upgrade::on(&mut response);
        let empty = Full::new(Bytes::new())
            .map_err(|e: Infallible| match e {})
            .boxed_unsync();
        return (
            Response::from_parts(response.into_parts().0, empty),
            Outcome::Upgraded(client_upgrade, origin_upgrade),
        );
    }
    single_use(response.headers_mut());
    (
        response.map(|body| body.map_err(io_error).boxed_unsync()),
        Outcome::Answered,
    )
}

/// Whether a request asks to turn its connection into one of another
/// protocol. HTTP/2 is not offered to the origin: its connection would carry
/// further requests, each for any origin and with the proxy credentials.
fn asks_to_upgrade(headers: &HeaderMap) -> bool {
    headers.contains_key(UPGRADE)
        && header_lists(headers, CONNECTION, "upgrade")
        && !header_lists(headers, UPGRADE, "h2c")
}

/// Replace what a message says about its own connection: the next hop's
/// closes after it.
fn single_use(headers: &mut HeaderMap) {
    let named: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    for name in named.iter().map(String::as_str).chain(["keep-alive"]) {
        headers.remove(name);
    }
    headers.remove(UPGRADE);
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
}

/// The bytes a [`Counted`] stream transferred so far.
#[derive(Clone, Default)]
pub(crate) struct Volume(Arc<(AtomicU64, AtomicU64)>);

impl Volume {
    /// Bytes read from the stream.
    pub(crate) fn read(&self) -> u64 {
        self.0 .0.load(Ordering::Relaxed)
    }

    /// Bytes written to the stream.
    pub(crate) fn written(&self) -> u64 {
        self.0 .1.load(Ordering::Relaxed)
    }
}

/// Counts what passes through a stream, so the volume is known however the
/// connection ends.
pub(crate) struct Counted<S> {
    inner: S,
    volume: Volume,
}

impl<S> Counted<S> {
    pub(crate) fn new(inner: S) -> (Self, Volume) {
        let volume = Volume::default();
        (
            Self {
                inner,
                volume: volume.clone(),
            },
            volume,
        )
    }

    fn wrote(&self, result: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        if let Poll::Ready(Ok(n)) = &result {
            self.volume.0 .1.fetch_add(*n as u64, Ordering::Relaxed);
        }
        result
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        let n = buf.filled().len() - before;
        self.volume.0 .0.fetch_add(n as u64, Ordering::Relaxed);
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.wrote(result)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.wrote(result)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends(peer: &str, local: &str) -> Ends {
        Ends {
            peer: peer.parse().unwrap(),
            local: local.parse().unwrap(),
        }
    }

    #[test]
    fn only_clients_on_this_machine_reach_its_loopback() {
        let local_only = [
            "127.0.0.1",
            "127.0.0.53",
            "::1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "::",
            "169.254.169.254",
            "fe80::1",
        ];
        let open = ["192.168.1.7", "192.168.1.20", "140.82.121.4", "2001:db8::1"];
        let reaches = |ends: Ends, to: &str| ends.may_reach(to.parse().unwrap());

        let remote = ends("192.168.1.20", "192.168.1.7");
        for to in local_only {
            assert!(!reaches(remote, to), "{to}");
        }
        for to in open {
            assert!(reaches(remote, to), "{to}");
        }
        // Over the loopback, or from the listener's own network address.
        for local in [
            ends("127.0.0.1", "127.0.0.1"),
            ends("::1", "::1"),
            ends("192.168.1.7", "192.168.1.7"),
        ] {
            for to in local_only.into_iter().chain(open) {
                assert!(reaches(local, to), "{to}");
            }
        }
    }

    #[tokio::test]
    async fn a_name_that_resolves_to_the_loopback_is_refused_for_a_remote_client() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        for host in ["localhost", "127.0.0.1"] {
            assert!(matches!(
                ends("192.168.1.20", "192.168.1.7")
                    .connect(host, port)
                    .await,
                Err(NotConnected::Refused)
            ));
        }
        assert!(ends("127.0.0.1", "127.0.0.1")
            .connect("127.0.0.1", port)
            .await
            .is_ok());
    }

    #[test]
    fn connection_headers_are_replaced_by_close() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("connection", "Keep-Alive, X-Hop"),
            ("keep-alive", "timeout=5"),
            ("x-hop", "1"),
            ("upgrade", "h2c"),
            ("accept", "*/*"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        single_use(&mut headers);
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[CONNECTION], "close");
        assert_eq!(headers["accept"], "*/*");
    }

    #[tokio::test]
    async fn counts_survive_an_error() {
        let (near, mut far) = tokio::io::duplex(64);
        let (mut counted, volume) = Counted::new(near);
        far.write_all(b"12345").await.unwrap();
        counted.write_all(b"123").await.unwrap();
        let mut buf = [0u8; 5];
        counted.read_exact(&mut buf).await.unwrap();
        drop(far);
        assert!(counted.write_all(b"lost").await.is_err());
        assert_eq!((volume.read(), volume.written()), (5, 3));
    }

    #[tokio::test]
    async fn a_client_gone_before_the_tunnel_opens_closes_its_event() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(lr_monitor::MonitorEventStore::new(4));
        let ctx = crate::transport::tests::context(dir.path(), store.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connect = ConnectReq {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            proxy_auth: None,
        };
        let (client, gone) = tokio::io::duplex(64);
        drop(gone);
        let client_ctx = ClientCtx {
            client_id: "cid".into(),
            strategy_id: "strategy".into(),
            proxy_enabled: true,
        };
        let local = ends("127.0.0.1", "127.0.0.1");
        assert!(tunnel(client, local, &connect, &client_ctx, &ctx)
            .await
            .is_err());
        let events = store.list(0, 10, None).events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, lr_monitor::EventStatus::Error);
    }
}
