//! Reverse proxy: impersonate a local LLM provider's original port.
//!
//! Where the MITM proxy in [`crate::transport`] intercepts *outbound* traffic a
//! client was already sending elsewhere, the reverse proxy takes over the
//! *inbound* address a local provider used to own. The provider is relocated to
//! a different port; LocalRouter binds the original one and forwards every
//! request through verbatim, teeing a bounded copy for the monitor.
//!
//! Consequences of that shape, and why it looks different from `transport.rs`:
//! - **No authentication.** The listener *is* the client's identity — apps
//!   pointed at `localhost:11434` send no credentials and must keep working
//!   untouched. One listener therefore belongs to exactly one client. A
//!   listener on loopback refuses requests addressed to a foreign host name,
//!   because the provider only sees the `Host` written here and cannot tell a
//!   web page that rebound its name (DNS rebinding) from a local app.
//! - **Plain HTTP, no TLS.** Local providers speak `http://` on loopback.
//! - **Every path is forwarded**, not just LLM endpoints: native `/api/*`,
//!   OpenAI-shaped `/v1/*`, health probes, model pulls. Anything the wrapped
//!   provider serves keeps working, monitored or not.

use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderName, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};

use crate::error::ProxyError;
use crate::interceptor::{BodyPolicy, RequestAction, RequestHead, StreamOpen, StreamPolicy};
use crate::tap::{RequestCaptureHandle, RequestTap};

/// Cap on the bytes captured per request/response for monitoring (1 MiB).
const MAX_CAPTURE: usize = 1024 * 1024;
/// Cap on a buffered request body (16 MiB) — matches the gateway's body limit.
/// Only bodies that are inspected are buffered; the rest are forwarded as
/// they arrive, whatever their size.
const MAX_REQUEST_BODY: usize = 16 * 1024 * 1024;

/// Headers that describe a single hop and must never be forwarded.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// One completed request/response through a reverse-proxy listener.
#[derive(Debug, Clone, Default)]
pub struct ReverseExchange {
    /// Client that owns this listener.
    pub client_id: String,
    pub session_id: Option<String>,
    pub secret_session: Option<String>,
    /// Strategy attached to that client (for metrics attribution).
    pub strategy_id: String,
    /// Provider instance name being wrapped, when known.
    pub provider_instance: Option<String>,
    /// Upstream base the request was forwarded to (`http://127.0.0.1:11435`).
    pub upstream: String,
    pub method: String,
    /// Path with query, e.g. `/api/chat`.
    pub path: String,
    pub status: Option<u16>,
    pub request_body: Option<Vec<u8>>,
    /// Bounded capture of a request body forwarded without buffering.
    pub request_capture: Option<crate::interceptor::BoundedCapture>,
    /// Set when the body was streamed: `request_capture` then holds the head
    /// of the forwarded (masked) bytes, and this the sniffed metadata.
    pub request_stream: Option<crate::interceptor::StreamedRequest>,
    pub request_body_error: Option<crate::request_body::DecodeError>,
    /// Response head (capped); see `response_tail` for a long response.
    pub response_body: Option<Vec<u8>>,
    /// The end of a response too long to capture whole.
    pub response_tail: Option<crate::interceptor::ResponseTail>,
    /// As [`crate::interceptor::ObservedExchange::response_usage`].
    pub response_usage: Option<crate::usage_stream::UsageEvents>,
    /// Response was `text/event-stream` (OpenAI-style streaming).
    pub response_is_sse: bool,
    /// Response was newline-delimited JSON (Ollama-style streaming).
    pub response_is_ndjson: bool,
    pub started_at: Option<DateTime<Utc>>,
    pub latency_ms: Option<u64>,
    /// Set when the upstream could not be reached at all.
    pub error: Option<String>,
    /// Monitor event opened by [`ReverseRecorder::begin`], completed on end.
    pub event_id: Option<String>,
    /// Cross-hop trace stamped on the forwarded request; `hop > 1` marks a
    /// request an earlier LocalRouter hop already handled (not counted).
    pub trace: Option<lr_types::RequestTrace>,
    /// The firewall's rate-limit reservation, as
    /// [`crate::interceptor::ObservedExchange::admission`].
    pub admission: crate::interceptor::ExchangeAdmission,
    /// As [`crate::interceptor::ObservedExchange::refused_locally`].
    pub refused_locally: bool,
}

/// Sink for observed exchanges. Implemented by the app layer (monitor +
/// metrics); kept as a trait so this crate stays free of app dependencies.
#[async_trait::async_trait]
pub trait ReverseRecorder: Send + Sync {
    /// Decide from the request head how the body is handled, with the same
    /// contract as [`crate::interceptor::ProxyInterceptor::body_policy`].
    /// The default buffers every body.
    fn body_policy(&self, _head: &RequestHead<'_>) -> BodyPolicy {
        BodyPolicy::Buffered
    }
    async fn on_request(&self, _exchange: &ReverseExchange) -> crate::interceptor::RequestAction {
        crate::interceptor::RequestAction::Forward
    }
    /// Decide about a body [`body_policy`](Self::body_policy) let stream,
    /// once it outgrew the lag, with the same contract as
    /// [`crate::interceptor::ProxyInterceptor::open_stream`]. The default
    /// reads it whole.
    async fn open_stream(
        &self,
        _exchange: &ReverseExchange,
        _metadata: &lr_secret_scanner::request_stream::RequestMetadata,
        _policy: &StreamPolicy,
    ) -> StreamOpen {
        StreamOpen::Buffer
    }
    /// Open a pending monitor event for an in-flight request. Returning `None`
    /// (the default) simply means no pending event is shown.
    fn begin(&self, _exchange: &ReverseExchange) -> Option<String> {
        None
    }

    /// Record a finished (or failed) exchange.
    async fn record(&self, exchange: ReverseExchange);
}

/// A no-op recorder, useful for tests and for running without monitoring.
pub struct NoopRecorder;

#[async_trait::async_trait]
impl ReverseRecorder for NoopRecorder {
    fn body_policy(&self, _head: &RequestHead<'_>) -> BodyPolicy {
        BodyPolicy::PassThrough
    }
    async fn record(&self, _exchange: ReverseExchange) {}
}

/// Identity carried by a listener and stamped onto every exchange.
#[derive(Debug, Clone, Default)]
pub struct ReverseClient {
    pub client_id: String,
    pub strategy_id: String,
    pub provider_instance: Option<String>,
}

/// A reverse-proxy listener's configuration and collaborators.
pub struct ReverseProxy {
    /// `scheme://host:port` of the relocated provider, no trailing slash.
    upstream: String,
    upstream_host: String,
    upstream_port: u16,
    client: ReverseClient,
    recorder: Arc<dyn ReverseRecorder>,
    /// Live "duplicate request detection" flag shared with the app.
    dedupe_enabled: Arc<AtomicBool>,
    /// Where a streamed body's held bytes spill, encrypted, beyond RAM.
    /// Without it they are held in RAM up to the hold cap.
    spill: Option<Arc<crate::spill::SpillConfig>>,
    /// Whether the provider needs a `Content-Length` for a transformed body
    /// (learned when it refuses a chunked one).
    length_required: Arc<crate::framing::LengthRequiredHosts>,
    /// The configured listening host, a name apps may address it by.
    listen_host: Option<String>,
}

impl ReverseProxy {
    /// Build a reverse proxy forwarding to `upstream_url` (plain `http://`).
    pub fn new(
        upstream_url: &str,
        client: ReverseClient,
        recorder: Arc<dyn ReverseRecorder>,
    ) -> Result<Self, ProxyError> {
        let (host, port) = parse_http_upstream(upstream_url)?;
        Ok(Self {
            upstream: format!("http://{host}:{port}"),
            upstream_host: host,
            upstream_port: port,
            client,
            recorder,
            dedupe_enabled: Arc::new(AtomicBool::new(true)),
            spill: None,
            length_required: Default::default(),
            listen_host: None,
        })
    }

    /// The host the listener is configured with, which requests may name
    /// besides the usual local names.
    pub fn with_listen_host(mut self, host: &str) -> Self {
        self.listen_host = Some(host.to_owned());
        self
    }

    /// Share the app's live "duplicate request detection" flag (defaults to
    /// enabled).
    pub fn with_dedupe_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.dedupe_enabled = flag;
        self
    }

    /// Spill held bytes of streamed request bodies to encrypted files.
    pub fn with_spill(mut self, spill: Option<Arc<crate::spill::SpillConfig>>) -> Self {
        self.spill = spill;
        self
    }

    /// Share which upstreams need a `Content-Length` for a transformed body.
    pub fn with_length_required(mut self, hosts: Arc<crate::framing::LengthRequiredHosts>) -> Self {
        self.length_required = hosts;
        self
    }

    /// The normalized upstream base URL.
    pub fn upstream(&self) -> &str {
        &self.upstream
    }

    /// Bind a listener on `host:port` (port 0 = OS-assigned).
    pub async fn bind(host: &str, port: u16) -> Result<TcpListener, ProxyError> {
        Ok(TcpListener::bind((host, port)).await?)
    }

    /// Accept until `shutdown` resolves; one task per connection. Connections
    /// then finish the request they are serving and close, so apps reconnect
    /// to whatever owns the port next.
    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        shutdown: impl std::future::Future<Output = ()> + Send,
    ) {
        tokio::pin!(shutdown);
        // Dropped with this function, which tells every connection to close.
        let (_running, stopped) = tokio::sync::watch::channel(());
        let loopback = listener
            .local_addr()
            .map_or(true, |addr| addr.ip().to_canonical().is_loopback());
        let hosts = loopback.then(|| Arc::new(LocalHosts::new(self.listen_host.clone())));
        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    tracing::info!(
                        client_id = %self.client.client_id,
                        "reverse proxy accept loop shutting down"
                    );
                    break;
                }
                (stream, _peer) = crate::accept::accept(&listener) => {
                    let this = self.clone();
                    tokio::spawn(this.serve_conn(stream, hosts.clone(), stopped.clone()));
                }
            }
        }
    }

    async fn serve_conn(
        self: Arc<Self>,
        stream: TcpStream,
        hosts: Option<Arc<LocalHosts>>,
        mut stopped: tokio::sync::watch::Receiver<()>,
    ) {
        // Nagle off: streamed tokens should reach the app as they arrive.
        let _ = stream.set_nodelay(true);
        let used = Arc::new(AtomicBool::new(false));
        let service = {
            let used = used.clone();
            service_fn(move |req: Request<Incoming>| {
                used.store(true, Ordering::Relaxed);
                let this = self.clone();
                let hosts = hosts.clone();
                async move {
                    if hosts.is_some_and(|hosts| !hosts.accept(&req)) {
                        tracing::warn!(
                            client_id = %this.client.client_id,
                            host = ?req.headers().get(hyper::header::HOST),
                            "reverse proxy: refused a request addressed to a foreign host name"
                        );
                        return Ok::<_, Infallible>(error_response(
                            StatusCode::FORBIDDEN,
                            "Invalid Host header",
                        ));
                    }
                    Ok(this.forward(req).await)
                }
            })
        };
        let conn = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service);
        tokio::pin!(conn);
        let ended = tokio::select! {
            biased;
            ended = &mut conn => ended,
            _ = stopped.changed() => {
                // A graceful shutdown waits for the first request of a new
                // connection, which may never come.
                if !used.load(Ordering::Relaxed) {
                    return;
                }
                conn.as_mut().graceful_shutdown();
                conn.await
            }
        };
        if let Err(e) = ended {
            // Clients disconnecting mid-stream is normal; log at debug.
            tracing::debug!("reverse proxy connection ended: {e}");
        }
    }

    /// Forward one request to the relocated provider, teeing the response.
    async fn forward(&self, req: Request<Incoming>) -> Response<BoxedBody> {
        let started = Instant::now();
        let started_at = Utc::now();
        let method = req.method().to_string();
        let path = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());

        let (mut parts, body) = req.into_parts();
        // The client's declared length (Content-Length), before any is read.
        let client_length = http_body::Body::size_hint(&body).exact();

        // Rewrite for the new hop: strip per-hop headers, point Host at the
        // relocated provider, and ask for an uncompressed response so the
        // captured copy is parseable. hyper derives the framing from the
        // forwarded body, so a pass-through body keeps its Content-Length
        // through its exact size hint.
        for name in HOP_BY_HOP {
            parts.headers.remove(*name);
        }
        parts.headers.insert(
            hyper::header::ACCEPT_ENCODING,
            hyper::header::HeaderValue::from_static("identity"),
        );
        parts.headers.remove(hyper::header::CONTENT_LENGTH);
        if let Ok(host) = HeaderValue::from_str(&self.authority()) {
            parts.headers.insert(hyper::header::HOST, host);
        }
        // The upstream connection is per-request, so send an origin-form URI.
        parts.uri = match path.parse() {
            Ok(uri) => uri,
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid request path"),
        };
        // Cross-hop trace: recognize a request an earlier LocalRouter hop
        // already handled, and mark the forwarded copy for the next hop.
        let trace = crate::stamp_trace(
            &mut parts.headers,
            self.dedupe_enabled.load(Ordering::Relaxed),
        );

        // Decide from the head alone whether the body must be buffered.
        let policy = self.recorder.body_policy(&RequestHead {
            client_id: &self.client.client_id,
            strategy_id: &self.client.strategy_id,
            host: self
                .client
                .provider_instance
                .as_deref()
                .unwrap_or(&self.upstream),
            port: 0,
            method: &method,
            path: &path,
            headers: &parts.headers,
            trace: trace.as_ref(),
            provider_override: self.client.provider_instance.as_deref(),
            source: crate::interceptor::ExchangeSource::ReverseProxy,
        });
        // Content is only ever captured for LLM calls.
        let capture_cap = if crate::wire::detect(&path).is_some() {
            crate::passive::RAW_CAP
        } else {
            0
        };
        let encoded = crate::tap::content_encoded(&parts.headers);
        // A rewritten body goes out as the client encoded it when that was
        // zstd alone (as a streamed one does); anything else is forwarded
        // decoded.
        let client_zstd = crate::request_body::is_zstd_only(&parts.headers);

        let mut base = ReverseExchange {
            client_id: self.client.client_id.clone(),
            session_id: Some(uuid::Uuid::new_v4().to_string()),
            secret_session: [
                "x-session-id",
                "x-session-affinity",
                "session_id",
                "session-id",
            ]
            .iter()
            .find_map(|name| parts.headers.get(*name))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
            strategy_id: self.client.strategy_id.clone(),
            provider_instance: self.client.provider_instance.clone(),
            upstream: self.upstream.clone(),
            method,
            path: path.clone(),
            started_at: Some(started_at),
            trace,
            ..Default::default()
        };

        let mut req_bytes = Bytes::new();
        let mut request_tap = None;
        let mut capture: Option<RequestCaptureHandle> = None;
        let mut streamed: Option<Box<crate::request_stream::StreamStart>> = None;
        match policy {
            BodyPolicy::Reject(..) | BodyPolicy::RateLimited { .. } => {
                // A client that waits for `100 Continue` has sent no body
                // yet. Any other is mid-upload: its body is read and
                // discarded so it can read the refusal.
                if !expects_continue(&parts.headers) {
                    base.request_capture = Some(
                        crate::tap::drain(body, capture_cap, MAX_REQUEST_BODY as u64, encoded)
                            .await,
                    );
                }
                let refusal = policy.refusal().expect("a refusing policy");
                return self.reject(base, refusal).await;
            }
            BodyPolicy::PassThrough => {
                // If the provider fails or answers before the upload ended,
                // the rest is drained so the client can read the answer.
                let (tap, handle) = RequestTap::new(body, capture_cap, encoded);
                let tap = tap.drain_when_abandoned();
                base.request_capture = Some(handle.snapshot());
                request_tap = Some(tap);
                capture = Some(handle);
            }
            // A body above the stream lag is forwarded while it uploads, if
            // the firewall agrees once its model is known; anything smaller,
            // or anything the pipeline cannot stream, is buffered as below.
            BodyPolicy::Stream(stream_policy) => {
                let authority = self.authority();
                let target = crate::stream_prepare::StreamTarget {
                    path: &path,
                    spill: self.spill.clone(),
                    buffered_cap: MAX_REQUEST_BODY,
                    capture_cap,
                    client_length,
                    length_required: &self.length_required,
                    upstream_key: &authority,
                };
                let decide = |preview: Option<crate::interceptor::BoundedCapture>,
                          metadata: lr_secret_scanner::request_stream::RequestMetadata| {
                    let mut offer = base.clone();
                    if preview.is_some() {
                        offer.request_capture = preview;
                    }
                    let recorder = &self.recorder;
                    let policy = &stream_policy;
                    async move { recorder.open_stream(&offer, &metadata, policy).await }
                };
                match crate::stream_prepare::prepare_stream(
                    body,
                    &parts.headers,
                    &stream_policy,
                    target,
                    decide,
                )
                .await
                {
                    crate::stream_prepare::Prepared::Buffered(bytes) => {
                        req_bytes = bytes;
                        inspect_buffered(&mut base, &parts.headers, req_bytes.clone()).await;
                    }
                    crate::stream_prepare::Prepared::Failed { too_large, error } => {
                        return self.body_read_failed(base, started, too_large, error).await
                    }
                    crate::stream_prepare::Prepared::Rejected { action, capture } => {
                        base.request_capture = Some(capture);
                        return self.reject(base, action).await;
                    }
                    crate::stream_prepare::Prepared::Stream(start) => streamed = Some(start),
                }
            }
            BodyPolicy::Buffered => {
                req_bytes = match http_body_util::Limited::new(body, MAX_REQUEST_BODY)
                    .collect()
                    .await
                {
                    Ok(c) => c.to_bytes(),
                    Err(e) => {
                        let too_large = e.is::<http_body_util::LengthLimitError>();
                        return self
                            .body_read_failed(base, started, too_large, e.to_string())
                            .await;
                    }
                };
                inspect_buffered(&mut base, &parts.headers, req_bytes.clone()).await;
            }
        }

        // A streamed body was judged by `open_stream`; its session protects it.
        let action = if streamed.is_some() {
            RequestAction::Forward
        } else {
            self.recorder.on_request(&base).await
        };
        let mut vault = None;
        let mut progress = None;
        let mut stream_ready = None;
        let forward_body: UpstreamBody = if let Some(start) = streamed.take() {
            // A tee forwards the client's bytes with their encoding and
            // length. Otherwise the forwarded body is decoded and possibly
            // rewritten: hyper frames it as chunked, or with the length of
            // the held output for a provider that requires one.
            crate::stream_prepare::stream_headers(&mut parts.headers, &start);
            vault = start.vault.clone();
            base.request_stream = Some(crate::request_stream::streamed_request(
                start.format,
                start.pipeline.metadata(),
                None,
            ));
            base.request_capture = Some(Default::default());
            let handle = (*start).spawn();
            progress = Some(handle.progress);
            stream_ready = Some(handle.ready);
            handle.body.boxed_unsync()
        } else {
            match action {
                RequestAction::Forward => match request_tap.take() {
                    Some(tap) => tap.boxed_unsync(),
                    None => buffered_body(req_bytes),
                },
                // A pass-through body was never read, so there is nothing a
                // rewrite could have been derived from. Refuse rather than
                // forward bytes the recorder meant to replace.
                RequestAction::Replace(_) | RequestAction::Protect { .. } if capture.is_some() => {
                    tracing::error!("reverse proxy: recorder rewrote a pass-through request");
                    return self
                        .reject(
                            base,
                            RequestAction::reject_json(
                                StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                                "Request policy changed while the request was being forwarded",
                            ),
                        )
                        .await;
                }
                RequestAction::Replace(body) => {
                    base.request_body = Some(body.clone());
                    match crate::request_body::forward_rewritten(
                        &mut parts.headers,
                        client_zstd,
                        body,
                    )
                    .await
                    {
                        Some(body) => buffered_body(body),
                        None => return self.reencode_failed(base).await,
                    }
                }
                RequestAction::Protect {
                    body,
                    vault: capability,
                } => {
                    base.request_body = Some(body.clone());
                    vault = Some(capability);
                    match crate::request_body::forward_rewritten(
                        &mut parts.headers,
                        client_zstd,
                        body,
                    )
                    .await
                    {
                        Some(body) => buffered_body(body),
                        None => return self.reencode_failed(base).await,
                    }
                }
                rejected @ RequestAction::Reject { .. } => {
                    return self.reject(base, rejected).await
                }
            }
        };
        base.event_id = self.recorder.begin(&base);
        let request_progress = Progress {
            tap: capture.clone(),
            stream: progress,
        };
        let pending_recorder = self.recorder.clone();
        let mut pending_base = base.clone();
        let pending_progress = request_progress.clone();
        let mut pending = crate::tap::CancellationGuard::new(move || {
            if pending_base.event_id.is_none() {
                return;
            }
            pending_progress.apply(&mut pending_base);
            pending_base.status = Some(StatusCode::BAD_GATEWAY.as_u16());
            pending_base.error = Some("Proxy request cancelled before response delivery".into());
            pending_base.latency_ms = Some(started.elapsed().as_millis() as u64);
            tokio::spawn(async move {
                pending_recorder.record(pending_base).await;
            });
        });

        // A streamed body connects to the provider only once it has
        // something to send: a body refused before that never reaches it.
        if let Some(ready) = stream_ready {
            let refused = match ready.await {
                Ok(Ok(())) => None,
                Ok(Err(abort)) => Some(abort),
                Err(_) => Some(crate::request_stream::StreamAbort::new(
                    500,
                    "Request inspection ended unexpectedly",
                )),
            };
            if let Some(abort) = refused {
                pending.disarm();
                // Nothing reached the provider: refused here.
                base.refused_locally = true;
                return self.aborted(base, &request_progress, started, abort);
            }
        }

        let stream = match TcpStream::connect((
            unbracketed(&self.upstream_host),
            self.upstream_port,
        ))
        .await
        {
            Ok(s) => s,
            Err(e) => {
                pending.disarm();
                request_progress.apply(&mut base);
                return self.fail(
                    base,
                    started,
                    format!("cannot reach {}: {e}", self.upstream),
                );
            }
        };
        let _ = stream.set_nodelay(true);

        let (mut sender, conn) =
            match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await {
                Ok(pair) => pair,
                Err(e) => {
                    pending.disarm();
                    request_progress.apply(&mut base);
                    return self.fail(base, started, format!("upstream handshake: {e}"));
                }
            };
        tokio::spawn(async move {
            let _ = conn.await;
        });

        // A pass-through or streamed body is read from the client only as
        // fast as the provider accepts it, and the response may arrive
        // before it ends.
        let up_req = Request::from_parts(parts, forward_body);
        let resp = match sender.send_request(up_req).await {
            Ok(r) => r,
            Err(e) => {
                pending.disarm();
                // A streamed upload LocalRouter ended itself names its reason.
                if let Some(abort) = request_progress.stream.as_ref().and_then(|p| p.abort()) {
                    return self.aborted(base, &request_progress, started, abort);
                }
                // A pass-through upload that the client abandoned surfaces
                // here as a failed upstream request; name the real cause.
                let error = match capture.as_ref().and_then(RequestCaptureHandle::error) {
                    Some(client) => format!("client request body: {client}"),
                    None => format!("upstream request: {e}"),
                };
                request_progress.apply(&mut base);
                return self.fail(base, started, error);
            }
        };

        // A streamed body sent chunked that the provider refused for lacking
        // a length: later ones are held and sent with one.
        let chunked_stream = request_progress.stream.as_ref().is_some_and(|p| !p.sized());
        let status = resp.status().as_u16();
        if chunked_stream && crate::framing::refuses_chunked(status, &[]) {
            self.length_required.learn(&self.authority());
        }
        let learn_length = (chunked_stream && status == 400)
            .then(|| (self.length_required.clone(), self.authority()));

        let (mut rparts, rbody) = resp.into_parts();
        let content_type = rparts
            .headers
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        base.status = Some(rparts.status.as_u16());
        base.response_is_sse = content_type.contains("text/event-stream");
        base.response_is_ndjson = content_type.contains("application/x-ndjson")
            || content_type.contains("application/jsonlines");
        for name in HOP_BY_HOP {
            rparts.headers.remove(*name);
        }
        // Mark the hop so a curious user can tell the traffic went through
        // LocalRouter — the only header we add.
        rparts.headers.insert(
            HeaderName::from_static("x-localrouter-reverse-proxy"),
            HeaderValue::from_static("1"),
        );

        let recorder = self.recorder.clone();
        let sse = base.response_is_sse;
        let ndjson = base.response_is_ndjson;
        let mut recorded = base;
        let on_end: Box<dyn FnOnce(crate::tap::Capture) + Send> = Box::new(move |mut capture| {
            recorded.response_tail = capture.take_tail();
            recorded.response_usage = capture.usage.take();
            let bytes = capture.bytes;
            if let Some((hosts, host)) = learn_length {
                if crate::framing::refuses_chunked(400, &bytes) {
                    hosts.learn(&host);
                }
            }
            // What was forwarded by now; the upload may still be running
            // when the provider answered early.
            request_progress.apply(&mut recorded);
            recorded.error = capture.error;
            recorded.response_body = (!bytes.is_empty()).then_some(bytes);
            recorded.latency_ms = Some(started.elapsed().as_millis() as u64);
            tokio::spawn(async move {
                recorder.record(recorded).await;
            });
        });

        let response = if let Some(vault) = vault {
            match crate::protected_response::restore_recorded(
                rparts, rbody, vault, sse, ndjson, on_end,
            )
            .await
            {
                Ok(response) => response,
                Err(_) => error_response(
                    StatusCode::BAD_GATEWAY,
                    "Protected response restoration failed",
                ),
            }
        } else {
            // Only an LLM response's end matters (its terminal event
            // carries the usage); model pulls and other responses keep the
            // head alone.
            let tapped = if capture_cap > 0 {
                crate::tap::TappedBody::with_tail(rbody, MAX_CAPTURE, on_end)
            } else {
                crate::tap::TappedBody::new(rbody, MAX_CAPTURE, on_end)
            };
            Response::from_parts(rparts, BodyExt::boxed_unsync(tapped))
        };
        pending.disarm();
        response
    }

    fn authority(&self) -> String {
        format!("{}:{}", self.upstream_host, self.upstream_port)
    }

    /// Record a streamed upload LocalRouter ended, and answer the caller
    /// with the reason (the provider never saw a complete body).
    fn aborted(
        &self,
        mut ex: ReverseExchange,
        progress: &Progress,
        started: Instant,
        abort: crate::request_stream::StreamAbort,
    ) -> Response<BoxedBody> {
        let status = StatusCode::from_u16(abort.status).unwrap_or(StatusCode::BAD_GATEWAY);
        tracing::warn!(
            client_id = %ex.client_id,
            "reverse proxy {}: {}",
            status.as_u16(),
            abort.message
        );
        progress.apply(&mut ex);
        ex.status = Some(status.as_u16());
        ex.error = Some(abort.message.clone());
        ex.latency_ms = Some(started.elapsed().as_millis() as u64);
        let recorder = self.recorder.clone();
        tokio::spawn(async move {
            recorder.record(ex).await;
        });
        match abort.json {
            Some(json) => Response::builder()
                .status(status)
                .header(hyper::header::CONTENT_TYPE, "application/json")
                .body(
                    Full::new(Bytes::from(json))
                        .map_err(|e: Infallible| match e {})
                        .boxed_unsync(),
                )
                .expect("abort response"),
            None => error_response(status, &abort.message),
        }
    }

    /// Answer a request whose body could not be read for inspection, and
    /// record the failure.
    async fn body_read_failed(
        &self,
        mut ex: ReverseExchange,
        started: Instant,
        too_large: bool,
        error: String,
    ) -> Response<BoxedBody> {
        let (status, error) = if too_large {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "request body exceeds the reverse proxy's {} MiB limit",
                    MAX_REQUEST_BODY / (1024 * 1024)
                ),
            )
        } else {
            (
                StatusCode::BAD_REQUEST,
                format!("failed reading request body: {error}"),
            )
        };
        tracing::warn!(client_id = %ex.client_id, "reverse proxy {}: {error}", status.as_u16());
        ex.status = Some(status.as_u16());
        ex.error = Some(error.clone());
        ex.refused_locally = true;
        ex.latency_ms = Some(started.elapsed().as_millis() as u64);
        self.recorder.record(ex).await;
        error_response(status, &error)
    }

    /// Record a refused request and answer the caller without contacting the
    /// provider.
    async fn reject(
        &self,
        mut base: ReverseExchange,
        action: RequestAction,
    ) -> Response<BoxedBody> {
        let RequestAction::Reject {
            status,
            content_type,
            body,
            retry_after,
        } = action
        else {
            unreachable!("reject is only called with a Reject action");
        };
        base.status = Some(status);
        base.response_body = Some(body.clone());
        base.refused_locally = true;
        self.recorder.record(base).await;
        let mut response = Response::builder()
            .status(status)
            .header(hyper::header::CONTENT_TYPE, content_type);
        if let Some(secs) = retry_after {
            response = response.header(hyper::header::RETRY_AFTER, secs);
        }
        response
            .body(
                Full::new(Bytes::from(body))
                    .map_err(|e: Infallible| match e {})
                    .boxed_unsync(),
            )
            .expect("firewall response")
    }

    /// Refuse a rewritten body that could not be re-encoded (nothing was
    /// sent).
    async fn reencode_failed(&self, base: ReverseExchange) -> Response<BoxedBody> {
        self.reject(
            base,
            RequestAction::reject_json(
                StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                "The rewritten request could not be re-encoded",
            ),
        )
        .await
    }

    /// Record a failed attempt and answer the caller with a diagnosable 502.
    /// The message names the upstream, because the overwhelmingly likely cause
    /// is that the wrapped provider was never relocated (or is not running).
    fn fail(&self, mut ex: ReverseExchange, started: Instant, msg: String) -> Response<BoxedBody> {
        tracing::warn!(client_id = %ex.client_id, "reverse proxy: {msg}");
        ex.status = Some(StatusCode::BAD_GATEWAY.as_u16());
        ex.latency_ms = Some(started.elapsed().as_millis() as u64);
        ex.error = Some(msg.clone());
        let recorder = self.recorder.clone();
        tokio::spawn(async move {
            recorder.record(ex).await;
        });
        error_response(StatusCode::BAD_GATEWAY, &msg)
    }
}

type BoxedBody = http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>;
/// The request body sent to the provider: buffered bytes, or the client's
/// body forwarded as it arrives.
type UpstreamBody =
    http_body_util::combinators::UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

/// The names a listener on loopback answers to. Same rule as Ollama's, plus
/// every IP address: a rebinding attack needs a DNS name of its own.
struct LocalHosts {
    /// The machine's own name, and the one the listener is configured with.
    names: Vec<String>,
}

impl LocalHosts {
    fn new(listen_host: Option<String>) -> Self {
        let hostname = gethostname::gethostname().to_string_lossy().into_owned();
        Self {
            names: std::iter::once(hostname).chain(listen_host).collect(),
        }
    }

    /// Whether every host the request names is local. Some local clients send
    /// none.
    fn accept<B>(&self, req: &Request<B>) -> bool {
        let mut headers = req.headers().get_all(hyper::header::HOST).iter();
        let header = headers.next();
        if headers.next().is_some() {
            return false;
        }
        let header_ok = header.is_none_or(|value| {
            value.is_empty() || value.to_str().is_ok_and(|value| self.is_local(value))
        });
        header_ok
            && req
                .uri()
                .authority()
                .is_none_or(|authority| self.is_local(authority.as_str()))
    }

    /// Whether `authority` (`host[:port]`) names this machine. Containers
    /// reach it as `host.docker.internal`.
    fn is_local(&self, authority: &str) -> bool {
        let Ok(parsed) = authority.parse::<http::uri::Authority>() else {
            return false;
        };
        let host = parsed.host();
        // Refuses user information and malformed ports.
        let valid = authority.strip_prefix(host).is_some_and(|rest| {
            rest.is_empty()
                || rest
                    .strip_prefix(':')
                    .is_some_and(|port| port.is_empty() || port.parse::<u16>().is_ok())
        });
        if !valid {
            return false;
        }
        if unbracketed(host).parse::<IpAddr>().is_ok() {
            return true;
        }
        let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        name == "localhost"
            || [".localhost", ".local", ".internal"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
            || (!name.is_empty() && self.names.iter().any(|own| own.eq_ignore_ascii_case(&name)))
    }
}

/// An IPv6 host without the brackets it has in a URL.
fn unbracketed(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

/// Decode a buffered body for the recorder.
async fn inspect_buffered(base: &mut ReverseExchange, headers: &hyper::HeaderMap, bytes: Bytes) {
    let inspected = crate::request_body::inspect(&base.path, headers, bytes).await;
    base.request_body = inspected
        .as_ref()
        .ok()
        .filter(|b| !b.is_empty())
        .map(|b| b.to_vec());
    base.request_body_error = inspected.err();
}

/// What the proxy can report about a request body that was not buffered: a
/// pass-through tap, or a streamed upload.
#[derive(Clone, Default)]
struct Progress {
    tap: Option<RequestCaptureHandle>,
    stream: Option<crate::request_stream::StreamProgress>,
}

impl Progress {
    fn apply(&self, ex: &mut ReverseExchange) {
        if let Some(tap) = &self.tap {
            ex.request_capture = Some(tap.snapshot());
        }
        if let Some(stream) = &self.stream {
            ex.request_capture = Some(stream.snapshot());
            if let Some(summary) = stream.summary() {
                ex.request_stream = Some(summary);
            }
        }
    }
}

/// A fully buffered request body for the provider.
fn buffered_body(bytes: Bytes) -> UpstreamBody {
    Full::new(bytes)
        .map_err(|e: Infallible| match e {})
        .boxed_unsync()
}

/// Whether the client holds its body back until it is told to continue.
fn expects_continue(headers: &hyper::HeaderMap) -> bool {
    headers
        .get(hyper::header::EXPECT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("100-continue"))
}

/// Split `http://host:port` into its parts, rejecting anything else.
///
/// Public so callers that need the same host/port view of a configured upstream
/// (status probes, setup UI) parse it exactly the way the data path does,
/// rather than re-deriving it and disagreeing on edge cases like a trailing
/// `/v1` path.
pub fn parse_http_upstream(url: &str) -> Result<(String, u16), ProxyError> {
    let url = url.trim().trim_end_matches('/');
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        ProxyError::Config(format!(
            "reverse-proxy upstream must be a plain http:// URL (got '{url}')"
        ))
    })?;
    // Ignore any path component — forwarding always uses the request's own path.
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        return Err(ProxyError::Config(
            "reverse-proxy upstream has no host".into(),
        ));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let port: u16 = p.parse().map_err(|_| {
                ProxyError::Config(format!("invalid reverse-proxy upstream port '{p}'"))
            })?;
            (h.to_string(), port)
        }
        None => (authority.to_string(), 80),
    };
    if host.is_empty() || port == 0 {
        return Err(ProxyError::Config(format!(
            "invalid reverse-proxy upstream '{url}'"
        )));
    }
    Ok((host, port))
}

fn error_response(status: StatusCode, msg: &str) -> Response<BoxedBody> {
    let body = serde_json::json!({
        "error": {
            "message": format!("LocalRouter reverse proxy: {msg}"),
            "type": "reverse_proxy_error",
        }
    })
    .to_string();
    Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(
            Full::new(Bytes::from(body))
                .map_err(|e: Infallible| match e {})
                .boxed_unsync(),
        )
        .expect("static response builds")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_http_upstreams() {
        assert_eq!(
            parse_http_upstream("http://127.0.0.1:11435").unwrap(),
            ("127.0.0.1".to_string(), 11435)
        );
        assert_eq!(
            parse_http_upstream("http://localhost:1235/v1/").unwrap(),
            ("localhost".to_string(), 1235)
        );
        assert_eq!(
            parse_http_upstream("http://example.test").unwrap(),
            ("example.test".to_string(), 80)
        );
    }

    #[test]
    fn loopback_listeners_answer_to_local_names_only() {
        let hosts = LocalHosts {
            names: vec!["Workstation".into(), "models.example".into()],
        };
        for host in [
            "localhost",
            "LocalHost:11434",
            "localhost.:11434",
            "app.localhost",
            "127.0.0.1:11434",
            "[::1]:11434",
            "192.168.1.20:11434",
            "host.docker.internal:11434",
            "studio.local",
            "workstation:11434",
            "models.example:11434",
        ] {
            assert!(hosts.is_local(host), "{host}");
        }
        for host in [
            "evil.example:11434",
            "localhost.evil.example",
            "127.0.0.1.evil.example",
            "evillocal",
            "evil.example@localhost",
            "localhost@evil.example",
            "localhost:port",
            "localhost:99999",
            "local host",
            ".",
        ] {
            assert!(!hosts.is_local(host), "{host}");
        }
    }

    #[test]
    fn every_host_of_a_request_is_checked() {
        let hosts = LocalHosts {
            names: vec!["workstation".into()],
        };
        let accepted = |uri: &str, values: &[&str]| {
            let mut request = Request::builder().uri(uri);
            for value in values {
                request = request.header(hyper::header::HOST, *value);
            }
            hosts.accept(&request.body(()).unwrap())
        };
        assert!(accepted("/api/tags", &[]));
        assert!(accepted("/api/tags", &[""]));
        assert!(accepted("/api/tags", &["localhost:1"]));
        assert!(!accepted("/api/tags", &["evil.example"]));
        assert!(!accepted("/api/tags", &["localhost", "evil.example"]));
        assert!(accepted("http://localhost/api/tags", &["localhost"]));
        assert!(!accepted("http://evil.example/api/tags", &["localhost"]));
    }

    #[test]
    fn rejects_non_http_upstreams() {
        assert!(parse_http_upstream("https://127.0.0.1:11435").is_err());
        assert!(parse_http_upstream("127.0.0.1:11435").is_err());
        assert!(parse_http_upstream("http://").is_err());
        assert!(parse_http_upstream("http://host:abc").is_err());
        assert!(parse_http_upstream("http://host:0").is_err());
    }
}
