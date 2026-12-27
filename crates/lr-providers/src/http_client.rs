//! Shared HTTP client builders for providers
//!
//! Centralizes reqwest client construction with consistent defaults.
//! A request fails when nothing arrives for [`IDLE_TIMEOUT`]; there is no
//! limit on its whole duration, so an answer that is still being streamed is
//! never cut short. A fast connect timeout (10 s) gives quick failure when a
//! provider is unreachable.

use lr_types::{current_outbound_trace, AppError, AppResult, TRACE_HEADER};
use reqwest::Client;
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware, Middleware, Next};
use std::sync::Arc;
use std::time::Duration;

/// Adds `X-LocalRouter-Trace` to outgoing requests when a request trace is in
/// scope (see [`lr_types::trace`]), so a downstream LocalRouter hop can
/// recognize the request as one this instance already handled.
struct TraceHeaderMiddleware;

#[async_trait::async_trait]
impl Middleware for TraceHeaderMiddleware {
    async fn handle(
        &self,
        mut req: reqwest::Request,
        extensions: &mut http::Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<reqwest::Response> {
        // Any request a provider sends for the current request (other than
        // a usage poll) is a dispatch (see `lr_types::upstream`).
        if extensions.get::<UsagePoll>().is_none() {
            lr_types::mark_upstream_dispatch();
        }
        if let Some(trace) = current_outbound_trace() {
            if let Ok(value) = reqwest::header::HeaderValue::from_str(&trace.signed_header_value())
            {
                req.headers_mut().insert(TRACE_HEADER, value);
            }
        }
        next.run(req, extensions).await
    }
}

/// Hands every upstream response's headers to the usage tracker, which reads
/// subscription windows and rate limits off them. Requests are classified by
/// host and how they authenticate; nothing is stored for unknown hosts.
struct UsageObserverMiddleware;

/// Request extension marking LocalRouter's own usage/credits polls, which the
/// usage observer skips: a poll is not traffic, and counting it would keep
/// the account on the active poll rate forever.
#[derive(Clone, Copy, Debug)]
pub struct UsagePoll;

#[async_trait::async_trait]
impl Middleware for UsageObserverMiddleware {
    async fn handle(
        &self,
        req: reqwest::Request,
        extensions: &mut http::Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<reqwest::Response> {
        let Some(tracker) = lr_usage::global().filter(|t| t.is_enabled()) else {
            return next.run(req, extensions).await;
        };
        if extensions.get::<UsagePoll>().is_some() {
            return next.run(req, extensions).await;
        }
        let host = req.url().host_str().unwrap_or_default().to_string();
        let path = req.url().path().to_string();
        let request_headers = req.headers().clone();
        let result = next.run(req, extensions).await;
        let Ok(resp) = result else {
            return result;
        };
        let account = tracker.observe_response(
            &host,
            &path,
            &request_headers,
            resp.headers(),
            lr_usage::DataSource::GatewayHeaders,
        );
        let status = resp.status().as_u16();
        match account.filter(|a| lr_usage::resets::may_be_limit_hit(a, status)) {
            Some(account) => Ok(answer_limit_hit(&tracker, &account, resp).await),
            None => Ok(resp),
        }
    }
}

/// A subscription's usage-limit error, read whole: while a usage reset is
/// being used for the account it becomes a retryable 503 (which reaches
/// the client as a retryable 502 with `Retry-After`); otherwise the
/// provider's answer, unchanged.
async fn answer_limit_hit(
    tracker: &Arc<lr_usage::UsageTracker>,
    account: &lr_usage::AccountRef,
    resp: reqwest::Response,
) -> reqwest::Response {
    let status = resp.status();
    let headers = resp.headers().clone();
    let version = resp.version();
    let body = resp.bytes().await.unwrap_or_default();
    let verdict = lr_usage::resets::detect_limit_hit(account, status.as_u16(), &headers, &body)
        .map(|hit| tracker.on_limit_hit(account, &hit));
    let mut out = match verdict {
        Some(lr_usage::LimitVerdict::Retryable { retry_after_secs }) => {
            tracing::info!(
                "Usage limit reached for {}; a usage reset is being used, answering with a retryable error",
                account.id()
            );
            let (status, content_type, body) = lr_usage::resets::retryable_response(account);
            let mut out = http::Response::new(body);
            *out.status_mut() =
                http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::SERVICE_UNAVAILABLE);
            out.headers_mut().insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static(content_type),
            );
            out.headers_mut().insert(
                http::header::RETRY_AFTER,
                http::HeaderValue::from(retry_after_secs),
            );
            out
        }
        _ => {
            let mut out = http::Response::new(body.to_vec());
            *out.status_mut() = status;
            *out.headers_mut() = headers;
            // The body is already decoded and whole.
            out.headers_mut().remove(http::header::CONTENT_LENGTH);
            out.headers_mut().remove(http::header::CONTENT_ENCODING);
            out.headers_mut().remove(http::header::TRANSFER_ENCODING);
            out
        }
    };
    *out.version_mut() = version;
    reqwest::Response::from(out)
}

/// GET a provider's usage endpoint as a usage poll (not counted as
/// traffic) and parse the JSON body with `parse`.
pub async fn fetch_usage_json(
    request: reqwest_middleware::RequestBuilder,
    parse: impl FnOnce(&serde_json::Value) -> Option<lr_usage::UsageReport>,
) -> Result<lr_usage::UsageReport, lr_usage::fetch::FetchError> {
    use lr_usage::fetch::{json_body, FetchError};
    let resp = request
        .with_extension(UsagePoll)
        .timeout(Duration::from_secs(20))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| FetchError::Network(e.to_string()))?;
    let body = json_body(resp).await?;
    parse(&body).ok_or(FetchError::Unrecognized)
}

/// Wrap a plain reqwest client with the shared middleware stack.
pub fn with_middleware(client: Client) -> ClientWithMiddleware {
    ClientBuilder::new(client)
        .with(TraceHeaderMiddleware)
        .with(UsageObserverMiddleware)
        .build()
}

/// How long an upstream may stay silent: before the response headers, and
/// between two reads of the body.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// [`IDLE_TIMEOUT`] for model servers on this machine. One that was not asked
/// to stream sends nothing until its answer is complete, which
/// takes long for a large model on a CPU; one that crashes closes the
/// connection.
const LOCAL_IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

fn builder(idle_timeout: Duration) -> reqwest::ClientBuilder {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(idle_timeout)
        .no_gzip()
}

/// Default client for API providers.
pub fn default_client() -> ClientWithMiddleware {
    with_middleware(builder(IDLE_TIMEOUT).build().unwrap_or_default())
}

/// [`default_client`], reporting a client that cannot be built.
pub fn extended_client() -> AppResult<ClientWithMiddleware> {
    builder(IDLE_TIMEOUT)
        .build()
        .map(with_middleware)
        .map_err(|e| AppError::Provider(format!("Failed to create HTTP client: {}", e)))
}

/// [`default_client`], or [`loopback_client`] for a server on this machine.
pub fn client_for(base_url: &str) -> ClientWithMiddleware {
    if is_loopback(base_url) {
        loopback_client()
    } else {
        default_client()
    }
}

fn is_loopback(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let address = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host.ends_with(".localhost")
        // Connecting to the unspecified address (0.0.0.0) reaches this machine.
        || address
            .parse::<std::net::IpAddr>()
            .map(|address| address.to_canonical())
            .is_ok_and(|address| address.is_loopback() || address.is_unspecified())
}

/// Client for servers on this machine. The traffic stays on it: it never goes
/// through an HTTP proxy, whatever the environment or the system says.
pub fn loopback_client() -> ClientWithMiddleware {
    with_middleware(
        builder(LOCAL_IDLE_TIMEOUT)
            .no_proxy()
            .build()
            .unwrap_or_default(),
    )
}

/// Native gateway transports retain upstream statuses and never replay a
/// credential-bearing request at a redirect target.
pub fn native_client() -> AppResult<ClientWithMiddleware> {
    native(builder(IDLE_TIMEOUT))
}

/// [`native_client`] for `base_url`, without a proxy like [`client_for`].
pub fn native_client_for(base_url: &str) -> AppResult<ClientWithMiddleware> {
    native(if is_loopback(base_url) {
        builder(LOCAL_IDLE_TIMEOUT).no_proxy()
    } else {
        builder(IDLE_TIMEOUT)
    })
}

fn native(client: reqwest::ClientBuilder) -> AppResult<ClientWithMiddleware> {
    client
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map(with_middleware)
        .map_err(|e| AppError::Provider(format!("Failed to create native HTTP client: {e}")))
}

/// Format a reqwest streaming error with the full cause chain.
///
/// `reqwest::Error` Display only shows the top-level kind (e.g.
/// "error decoding response body") but omits the underlying cause.
/// This helper walks the source chain so the log/error message
/// includes the real reason (timeout, connection reset, etc.).
pub fn format_stream_error(e: &reqwest::Error) -> String {
    format!("Stream error: {}", error_chain(e))
}

/// An error's text followed by that of every underlying cause.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut msg = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        msg.push_str(&format!(": {}", cause));
        source = cause.source();
    }
    msg
}

/// Short-timeout client for local service discovery (2s timeout).
pub fn discovery_client() -> ClientWithMiddleware {
    with_middleware(
        Client::builder()
            .timeout(Duration::from_secs(2))
            .no_gzip()
            .build()
            .unwrap_or_default(),
    )
}

/// Parse an OpenAI-style error body and return the best-typed `AppError`.
///
/// OpenAI (and the OpenAI-compatible providers: OpenRouter, DeepInfra,
/// TogetherAI, Groq, openai_compatible) return errors shaped like:
///
/// ```json
/// { "error": { "message": "...", "type": "...", "code": "..." } }
/// ```
///
/// We map `code`/`type` to typed `AppError` variants where possible and
/// parse the numeric context-window out of messages like
/// `"This model's maximum context length is 8192 tokens..."` so callers see
/// the real max instead of a hardcoded zero. When the body is not
/// recognised, falls back to `AppError::Provider("API error (<status>): …")`
/// — the same format the provider code used before, so existing logs/tests
/// continue to match.
pub fn classify_openai_error(status: reqwest::StatusCode, body: &str) -> AppError {
    if let Some(typed) = try_classify_openai_error(status, body) {
        return typed;
    }
    // Status-code fallbacks for bodies we can't parse as JSON.
    match status {
        reqwest::StatusCode::UNAUTHORIZED => AppError::Unauthorized,
        reqwest::StatusCode::TOO_MANY_REQUESTS => AppError::RateLimitExceeded,
        // Preserve an upstream *client* error (4xx) so it passes through to
        // the API response as a 4xx instead of being masked as a generic
        // 502. These are permanent request errors (e.g. an unsupported
        // `max_tokens`/`temperature` param → 400) that clients must not
        // retry as if transient. Server errors (5xx) and everything else
        // stay a generic Provider error → 502.
        s if s.is_client_error() => AppError::ProviderStatus {
            status: s.as_u16(),
            message: format!("API error ({}): {}", s, body),
        },
        s if s.is_server_error() => AppError::ProviderUnavailable {
            status: s.as_u16(),
            message: format!("API error ({}): {}", status, body),
            retry_after_secs: None,
        },
        _ => AppError::Provider(format!("API error ({}): {}", status, body)),
    }
}

/// Parse standard seconds/HTTP-date hints, bounding untrusted values to one day.
pub(crate) fn retry_after(
    headers: &reqwest::header::HeaderMap,
    now: std::time::SystemTime,
) -> Option<u64> {
    let value = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds.min(86_400));
    }
    let target = httpdate::parse_http_date(value).ok()?;
    let delay = target.duration_since(now).unwrap_or_default();
    Some(
        delay
            .as_secs()
            .saturating_add(u64::from(delay.subsec_nanos() > 0))
            .min(86_400),
    )
}

/// Turn a request that got no answer into an `AppError`.
///
/// A connection that could not be made, broke, or timed out is
/// [`AppError::ProviderUnavailable`], so routing moves on to the next model.
/// The message has the whole cause chain and never the URL, which can carry
/// credentials.
pub(crate) fn transport_error(context: &str, error: reqwest_middleware::Error) -> AppError {
    let error = match error {
        reqwest_middleware::Error::Reqwest(error) => error.without_url(),
        reqwest_middleware::Error::Middleware(error) => {
            return AppError::Provider(format!("{context}: {error}"))
        }
    };
    let message = format!("{context}: {}", error_chain(&error));
    if error.is_connect() || error.is_timeout() || error.is_request() {
        AppError::ProviderUnavailable {
            status: 503,
            message,
            retry_after_secs: None,
        }
    } else {
        AppError::Provider(message)
    }
}

/// [`response_error`] with the provider named in the message, including for
/// a rejected key: a bare 401 would read as if LocalRouter had refused the
/// caller.
pub(crate) async fn provider_error(provider: &str, response: reqwest::Response) -> AppError {
    let (error, body) = classified_response(response).await;
    match error {
        AppError::Unauthorized => AppError::ProviderStatus {
            status: 401,
            message: format!("{provider} rejected the API key: {body}"),
        },
        AppError::ProviderStatus { status, message } => AppError::ProviderStatus {
            status,
            message: format!("{provider} {message}"),
        },
        AppError::ProviderUnavailable {
            status,
            message,
            retry_after_secs,
        } => AppError::ProviderUnavailable {
            status,
            message: format!("{provider} {message}"),
            retry_after_secs,
        },
        AppError::Provider(message) => AppError::Provider(format!("{provider} {message}")),
        error => error,
    }
}

/// Capture headers before consuming an error body; native transports share this path.
pub async fn response_error(response: reqwest::Response) -> AppError {
    classified_response(response).await.0
}

async fn classified_response(response: reqwest::Response) -> (AppError, String) {
    let status = response.status();
    let delay = retry_after(response.headers(), std::time::SystemTime::now());
    let body = response
        .text()
        .await
        .unwrap_or_else(|_| "Unknown error".into());
    (
        with_retry_after(classify_openai_error(status, &body), delay),
        body,
    )
}
pub(crate) fn with_retry_after(error: AppError, delay: Option<u64>) -> AppError {
    match error {
        AppError::RateLimitExceeded if delay.is_some() => AppError::RateLimitWithRetryAfter {
            retry_after_secs: delay.unwrap(),
        },
        AppError::ProviderUnavailable {
            status, message, ..
        } => AppError::ProviderUnavailable {
            status,
            message,
            retry_after_secs: delay,
        },
        error => error,
    }
}

fn try_classify_openai_error(status: reqwest::StatusCode, body: &str) -> Option<AppError> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let err = v.get("error")?;
    let code = err
        .get("code")
        .and_then(|c| c.as_str())
        .map(str::to_ascii_lowercase);
    let etype = err
        .get("type")
        .and_then(|c| c.as_str())
        .map(str::to_ascii_lowercase);
    // Ollama sends the text as `error` itself.
    let message = err
        .get("message")
        .and_then(|m| m.as_str())
        .or_else(|| err.as_str())
        .unwrap_or("");

    let is = |s: &str| code.as_deref() == Some(s) || etype.as_deref() == Some(s);

    if is("context_length_exceeded") || is("string_above_max_length") {
        let (max, requested) = parse_context_numbers(message);
        return Some(AppError::ContextLengthExceeded { max, requested });
    }
    if is("model_not_found") || status == reqwest::StatusCode::NOT_FOUND {
        // The model id out of the message, else the whole message.
        let model = extract_model_name(message).unwrap_or_else(|| message.to_string());
        return Some(AppError::ModelNotFound { model });
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || is("rate_limit_exceeded") {
        return Some(AppError::RateLimitExceeded);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Some(AppError::Unauthorized);
    }
    None
}

/// Decode one payload of an OpenAI-style event stream.
///
/// A failure after the stream has begun arrives in a payload of its own, or
/// beside the last `choices` (OpenRouter), as `{"error": {...}}` while the
/// HTTP status stays 200. It becomes the error, with the upstream's message.
pub(crate) fn stream_payload<T: serde::de::DeserializeOwned>(payload: &str) -> AppResult<T> {
    if payload.contains("\"error\"") {
        if let Some(error) = stream_payload_error(payload) {
            return Err(error);
        }
    }
    serde_json::from_str(payload)
        .map_err(|e| AppError::Provider(format!("Failed to parse stream chunk: {e}")))
}

fn stream_payload_error(payload: &str) -> Option<AppError> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let error = value.get("error").filter(|error| !error.is_null())?;
    // Some upstreams put the status they would have sent in `code`.
    let status = error
        .get("code")
        .and_then(|code| code.as_u64().or_else(|| code.as_str()?.parse().ok()))
        .and_then(|code| reqwest::StatusCode::from_u16(u16::try_from(code).ok()?).ok())
        .filter(|status| status.is_client_error() || status.is_server_error())
        .unwrap_or(reqwest::StatusCode::BAD_GATEWAY);
    Some(reported_error(status, error))
}

/// The error for an error object an upstream sent after it had answered 200,
/// with `status` standing in for the HTTP status it could no longer send.
pub(crate) fn reported_error(status: reqwest::StatusCode, error: &serde_json::Value) -> AppError {
    let body = serde_json::json!({ "error": error }).to_string();
    if let Some(typed) = try_classify_openai_error(status, &body) {
        return typed;
    }
    let message = error
        .get("message")
        .and_then(|message| message.as_str())
        .or_else(|| error.as_str())
        .map_or_else(|| error.to_string(), str::to_string);
    if status.is_client_error() {
        AppError::ProviderStatus {
            status: status.as_u16(),
            message,
        }
    } else {
        AppError::ProviderUnavailable {
            status: status.as_u16(),
            message,
            retry_after_secs: None,
        }
    }
}

/// Parse `(max, requested)` token counts from OpenAI's context-length error
/// message: `"This model's maximum context length is 8192 tokens. However,
/// your messages resulted in 9100 tokens."`
fn parse_context_numbers(message: &str) -> (Option<u64>, Option<u64>) {
    let lower = message.to_ascii_lowercase();
    let max = find_number_after(&lower, "maximum context length is")
        .or_else(|| find_number_after(&lower, "context length of"))
        .or_else(|| find_number_after(&lower, "context window of"));
    let requested = find_number_after(&lower, "resulted in")
        .or_else(|| find_number_after(&lower, "you requested"))
        .or_else(|| find_number_after(&lower, "input length is"));
    (max, requested)
}

fn find_number_after(haystack: &str, needle: &str) -> Option<u64> {
    let idx = haystack.find(needle)?;
    let tail = &haystack[idx + needle.len()..];
    let digits: String = tail
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// Best-effort extraction of a model id from `"The model `foo-bar` does not
/// exist..."` or `"model 'foo-bar' not found"`: the quoted string after the
/// word "model", or anything in backticks.
fn extract_model_name(message: &str) -> Option<String> {
    let quoted = |text: &str, quote: char| {
        let (_, tail) = text.split_once(quote)?;
        let (name, _) = tail.split_once(quote)?;
        (!name.is_empty()).then(|| name.to_string())
    };
    quoted(message, '`').or_else(|| {
        let after = message.split_once("model ")?.1;
        let quote = after.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        quoted(after, quote)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn test_classify_openai_context_length() {
        let body = r#"{"error":{"message":"This model's maximum context length is 8192 tokens. However, your messages resulted in 9100 tokens. Please reduce the length of the messages.","type":"invalid_request_error","param":"messages","code":"context_length_exceeded"}}"#;
        let err = classify_openai_error(StatusCode::BAD_REQUEST, body);
        match err {
            AppError::ContextLengthExceeded { max, requested } => {
                assert_eq!(max, Some(8192));
                assert_eq!(requested, Some(9100));
            }
            other => panic!("expected ContextLengthExceeded, got {:?}", other),
        }
    }

    #[test]
    fn test_classify_openai_model_not_found() {
        let body = r#"{"error":{"message":"The model `gpt-99` does not exist or you do not have access to it.","type":"invalid_request_error","code":"model_not_found"}}"#;
        let err = classify_openai_error(StatusCode::NOT_FOUND, body);
        match err {
            AppError::ModelNotFound { model } => assert_eq!(model, "gpt-99"),
            other => panic!("expected ModelNotFound, got {:?}", other),
        }
    }

    #[test]
    fn test_classify_unparseable_body_falls_back() {
        let err = classify_openai_error(StatusCode::INTERNAL_SERVER_ERROR, "gateway down");
        match err {
            AppError::ProviderUnavailable { message, .. } => {
                assert!(message.contains("API error (500"))
            }
            other => panic!("expected Provider, got {:?}", other),
        }
    }

    #[test]
    fn test_classify_preserves_upstream_4xx_status() {
        // A 400 for an unsupported param (e.g. `max_tokens`) that we can't
        // map to a more specific typed variant must keep its 400 status via
        // ProviderStatus, so it passes through as a 4xx instead of a 502.
        let err = classify_openai_error(
            StatusCode::BAD_REQUEST,
            "Unsupported parameter: 'max_tokens' is not supported with this model.",
        );
        match err {
            AppError::ProviderStatus { status, message } => {
                assert_eq!(status, 400);
                assert!(message.contains("API error (400"));
            }
            other => panic!("expected ProviderStatus(400), got {:?}", other),
        }

        // 403/422 likewise pass through as client errors.
        assert!(matches!(
            classify_openai_error(StatusCode::FORBIDDEN, "nope"),
            AppError::ProviderStatus { status: 403, .. }
        ));

        // 5xx remains a typed transient error (→ 502 downstream), not a
        // pass-through client status.
        assert!(matches!(
            classify_openai_error(StatusCode::BAD_GATEWAY, "upstream boom"),
            AppError::ProviderUnavailable { .. }
        ));
    }

    #[test]
    fn test_classify_rate_limit_by_status() {
        let err = classify_openai_error(StatusCode::TOO_MANY_REQUESTS, "");
        assert!(matches!(err, AppError::RateLimitExceeded));
    }

    #[test]
    fn test_classify_unauthorized_by_status() {
        let err = classify_openai_error(StatusCode::UNAUTHORIZED, "");
        assert!(matches!(err, AppError::Unauthorized));
    }

    #[test]
    fn test_classify_does_not_misclassify_token_auth_error() {
        // A 401 with a message containing the word "token" should NOT be
        // classified as ContextLengthExceeded. This is the exact failure
        // mode of the old substring classifier ("bearer token invalid" →
        // context length) that motivated switching to structured codes.
        let body = r#"{"error":{"message":"Invalid authentication token","type":"invalid_request_error","code":"invalid_api_key"}}"#;
        let err = classify_openai_error(StatusCode::UNAUTHORIZED, body);
        assert!(matches!(err, AppError::Unauthorized));
    }

    #[test]
    fn test_parse_context_numbers_variants() {
        assert_eq!(
            parse_context_numbers("This model's maximum context length is 4096 tokens."),
            (Some(4096), None)
        );
        assert_eq!(
            parse_context_numbers("max context window of 128000 tokens; resulted in 200000"),
            (Some(128_000), Some(200_000))
        );
        assert_eq!(parse_context_numbers("nothing to parse"), (None, None));
    }
}

#[cfg(test)]
mod trace_tests {
    use super::*;
    use lr_types::{with_outbound_trace, RequestTrace};
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    /// Minimal one-shot HTTP server that records the trace header it received.
    async fn echo_server() -> (SocketAddr, Arc<Mutex<Vec<Option<String>>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let seen = seen2.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let header = head
                        .lines()
                        .find_map(|l| l.strip_prefix("x-localrouter-trace: "))
                        .map(|v| v.trim().to_string());
                    seen.lock().unwrap().push(header);
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                        .await;
                });
            }
        });
        (addr, seen)
    }

    #[tokio::test]
    async fn header_is_added_only_inside_scope() {
        let (addr, seen) = echo_server().await;
        let client = default_client();
        let url = format!("http://{addr}/v1/chat/completions");

        client.get(&url).send().await.unwrap();
        let trace = RequestTrace::parse("abc;hop=2").unwrap();
        with_outbound_trace(Some(trace), client.get(&url).send())
            .await
            .unwrap();
        with_outbound_trace(None, client.get(&url).send())
            .await
            .unwrap();

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3);
        assert_eq!((&seen[0], &seen[2]), (&None, &None));
        // Signed when a key is installed (another test may install one).
        assert_eq!(
            seen[1].as_deref().and_then(RequestTrace::parse),
            RequestTrace::parse("abc;hop=2")
        );
    }

    /// The header a provider request carries is signed with the install's
    /// key, so the next LocalRouter hop (the proxy, or this server behind a
    /// reverse proxy) recognizes the request as a duplicate hop. Sending it
    /// also marks the request as dispatched.
    #[tokio::test]
    async fn provider_requests_carry_a_verifiable_trace_and_mark_the_dispatch() {
        lr_types::install_trace_signing_key([3; 32]);
        let (addr, seen) = echo_server().await;
        let client = default_client();
        let url = format!("http://{addr}/v1/chat/completions");
        let first = RequestTrace::parse("hop-one;hop=1").unwrap();
        lr_types::with_upstream_probe(with_outbound_trace(Some(first), async {
            assert!(lr_types::refused_locally());
            client.get(&url).send().await.unwrap();
            assert!(!lr_types::refused_locally());
        }))
        .await;
        let header = seen.lock().unwrap()[0].clone().unwrap();
        let next = RequestTrace::from_inbound_header(Some(&header));
        assert_eq!((next.trace_id.as_str(), next.hop), ("hop-one", 2));
        assert!(next.is_duplicate());
    }
}

#[cfg(test)]
mod usage_poll_tests {
    use super::*;
    use lr_usage::fetch::FetchError;

    /// One-shot HTTP server answering every request with `status` + `body`.
    async fn serve(status: &'static str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nretry-after: 7\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        format!("http://{addr}/v1/credits")
    }

    #[tokio::test]
    async fn usage_poll_parses_the_body_and_maps_errors() {
        let client = default_client();
        let url = serve("200 OK", r#"{"balance":"95.50","total_used":"4.50"}"#).await;
        let report = fetch_usage_json(client.get(&url), lr_usage::bodies::parse_vercel_credits)
            .await
            .unwrap();
        assert_eq!(report.credits.unwrap().balance_usd, Some(95.5));

        let url = serve("200 OK", r#"{"unexpected":true}"#).await;
        let err = fetch_usage_json(client.get(&url), lr_usage::bodies::parse_vercel_credits)
            .await
            .unwrap_err();
        assert_eq!(err, FetchError::Unrecognized);

        let url = serve("401 Unauthorized", "{}").await;
        let err = fetch_usage_json(client.get(&url), lr_usage::bodies::parse_vercel_credits)
            .await
            .unwrap_err();
        assert_eq!(err, FetchError::Unauthorized);

        let url = serve("429 Too Many Requests", "{}").await;
        let err = fetch_usage_json(client.get(&url), lr_usage::bodies::parse_vercel_credits)
            .await
            .unwrap_err();
        assert_eq!(err, FetchError::RateLimited(Some(7)));
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
    #[test]
    fn retry_after_supports_seconds_dates_and_safe_bounds() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let mut headers = HeaderMap::new();
        for (value, expected) in [
            ("5".to_string(), Some(5)),
            (
                httpdate::fmt_http_date(now + std::time::Duration::from_secs(13)),
                Some(13),
            ),
            (
                httpdate::fmt_http_date(now - std::time::Duration::from_secs(1)),
                Some(0),
            ),
            (u64::MAX.to_string(), Some(86400)),
            ("bad".to_string(), None),
        ] {
            headers.insert(RETRY_AFTER, HeaderValue::from_str(&value).unwrap());
            assert_eq!(retry_after(&headers, now), expected);
        }
    }
    #[tokio::test]
    async fn response_error_keeps_retry_headers_and_distinguishes_transient_failures() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path("/limited"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "7"))
            .mount(&server)
            .await;
        Mock::given(path("/down"))
            .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "11"))
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        assert!(matches!(
            response_error(
                client
                    .get(format!("{}/limited", server.uri()))
                    .send()
                    .await
                    .unwrap()
            )
            .await,
            AppError::RateLimitWithRetryAfter {
                retry_after_secs: 7
            }
        ));
        assert!(matches!(
            response_error(
                client
                    .get(format!("{}/down", server.uri()))
                    .send()
                    .await
                    .unwrap()
            )
            .await,
            AppError::ProviderUnavailable {
                status: 503,
                retry_after_secs: Some(11),
                ..
            }
        ));
    }
}

#[cfg(test)]
mod client_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A server that sends the response head and then `chunks` pieces, one
    /// every 50 ms, and leaves the connection open.
    async fn dripping(answers: bool, chunks: usize) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0u8; 4096]).await;
            if answers {
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 20\r\n\r\n")
                    .await;
            }
            for _ in 0..chunks {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let _ = socket.write_all(b"x").await;
            }
            std::future::pending::<()>().await;
        });
        format!("http://{address}/")
    }

    #[tokio::test]
    async fn only_silence_ends_a_request() {
        let client = builder(Duration::from_millis(500)).build().unwrap();
        let get = |url: String| client.get(url).send();

        // Twenty chunks take a second: twice the limit.
        let whole = get(dripping(true, 20).await).await.unwrap().text().await;
        assert_eq!(whole.unwrap(), "x".repeat(20));

        let cut = get(dripping(true, 3).await).await.unwrap().text().await;
        assert!(format_stream_error(&cut.unwrap_err()).contains("timed out"));

        let unanswered = get(dripping(false, 0).await).await.unwrap_err();
        assert!(unanswered.is_timeout());
    }

    #[test]
    fn addresses_of_this_machine_are_recognized() {
        for url in [
            "http://localhost:11434",
            "http://LOCALHOST/v1",
            "http://127.0.0.1:8080/v1",
            "http://127.8.0.1",
            "http://[::1]:8080/v1",
            "http://ollama.localhost",
            "http://0.0.0.0:11434",
            "http://[::ffff:127.0.0.1]:8080",
        ] {
            assert!(is_loopback(url), "{url}");
        }
        for url in [
            "https://api.openai.com/v1",
            "http://192.168.1.4:11434",
            "http://localhost.example.com",
            "localhost:11434",
            "",
        ] {
            assert!(!is_loopback(url), "{url}");
        }
    }

    /// The proxy variables are read by every client in the process, so the
    /// test runs itself again in one of its own.
    #[tokio::test]
    async fn servers_on_this_machine_are_reached_without_the_proxy() {
        const CHILD: &str = "LR_TEST_BEHIND_PROXY";
        if std::env::var_os(CHILD).is_some() {
            return talk_to_local_servers().await;
        }
        let proxy = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(204))
            .mount(&proxy)
            .await;
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "http_client::client_tests::servers_on_this_machine_are_reached_without_the_proxy",
            ])
            .env(CHILD, "1")
            .env("HTTP_PROXY", proxy.uri())
            .env("http_proxy", proxy.uri());
        for name in ["NO_PROXY", "no_proxy", "REQUEST_METHOD"] {
            child.env_remove(name);
        }
        let output = child.output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let proxied: Vec<String> = proxy
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.url.path().to_string())
            .collect();
        assert_eq!(proxied, ["/remote"]);
    }

    async fn talk_to_local_servers() {
        use crate::ModelProvider;
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let base = server.uri();
        let chat = || crate::CompletionRequest::new("m", vec![]);

        crate::openai_compatible::OpenAICompatibleProvider::new(
            "engine".into(),
            format!("{base}/v1"),
            None,
        )
        .complete(chat())
        .await
        .unwrap_err();
        crate::ollama::OllamaProvider::with_base_url(base.clone())
            .complete(chat())
            .await
            .unwrap_err();
        let decision = serde_json::from_value(serde_json::json!({
            "model": "m", "state": "s",
            "questions": {"q": {"type": "noul", "instructions": "?"}}
        }))
        .unwrap();
        crate::systemone::SystemOneProvider::new(
            crate::systemone::SystemOneFlavor::Generic,
            Some(base.clone()),
            None,
        )
        .unwrap()
        .systemone(decision)
        .await
        .unwrap_err();
        crate::openrouter::OpenRouterProvider::with_base_url("key".into(), base.clone())
            .complete(chat())
            .await
            .unwrap_err();
        native_client_for(&base)
            .unwrap()
            .get(&base)
            .send()
            .await
            .unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 5);

        // Anything else goes through the proxy.
        let remote = client_for("http://remote.invalid/v1")
            .get("http://remote.invalid/remote")
            .send()
            .await
            .unwrap();
        assert_eq!(remote.status(), 204);
    }
}

#[cfg(test)]
mod stream_payload_tests {
    use super::*;
    use serde_json::{json, Value};

    fn error(payload: Value) -> AppError {
        stream_payload::<Value>(&payload.to_string()).unwrap_err()
    }

    #[test]
    fn an_error_payload_becomes_the_upstreams_error() {
        assert!(matches!(
            error(json!({"error": {"message": "The server had an error", "type": "server_error"}})),
            AppError::ProviderUnavailable { status: 502, message, .. }
                if message == "The server had an error"
        ));
        assert!(matches!(
            error(json!({"error": "out of memory"})),
            AppError::ProviderUnavailable { message, .. } if message == "out of memory"
        ));
        assert!(matches!(
            error(json!({"error": {"message": "slow down", "code": 429}})),
            AppError::RateLimitExceeded
        ));
        assert!(matches!(
            error(json!({"error": {"message": "bad request", "code": "400"}})),
            AppError::ProviderStatus { status: 400, message } if message == "bad request"
        ));
        assert!(matches!(
            error(json!({"error": {"code": "context_length_exceeded",
                "message": "This model's maximum context length is 10 tokens."}})),
            AppError::ContextLengthExceeded { max: Some(10), .. }
        ));
        // OpenRouter sends the failure beside the last, empty choice.
        assert!(matches!(
            error(json!({"id": "g", "choices": [{"index": 0, "delta": {"content": ""},
                "finish_reason": "error"}], "error": {"code": 503, "message": "gone"}})),
            AppError::ProviderUnavailable { status: 503, message, .. } if message == "gone"
        ));
    }

    #[test]
    fn other_payloads_are_decoded() {
        for payload in [
            json!({"error": null, "id": "a"}),
            json!({"choices": [{"delta": {"content": "an \"error\""}}]}),
        ] {
            assert_eq!(
                stream_payload::<Value>(&payload.to_string()).unwrap(),
                payload
            );
        }
        assert!(matches!(
            stream_payload::<Value>("{\"id\":"),
            Err(AppError::Provider(_))
        ));
    }
}
