//! Client of the control API.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use url::{Host, Url};

use crate::protocol::*;
use crate::tls::{client_config, normalize_fingerprint, LastPresented, Presented};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// `ping` and `info` are answered from memory.
const STATUS_TIMEOUT: Duration = Duration::from_secs(10);
/// A stream without this many heartbeats in a row is dead.
const SILENT_HEARTBEATS: u32 = 3;
/// No event comes close; a longer line is not one of ours.
const MAX_EVENT_BYTES: usize = 64 * 1024 * 1024;

/// A server and how to enter it.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub url: String,
    pub token: String,
    /// SHA-256 of the only certificate to accept.
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    #[error("{0}")]
    InvalidAddress(String),
    #[error("Cannot reach the server: {0}")]
    Unreachable(String),
    #[error("The server's certificate is not trusted (SHA-256 {fingerprint})")]
    UntrustedCertificate { fingerprint: String },
    #[error("The server rejected the access token")]
    Unauthorized,
    #[error("{0}")]
    Forbidden(String),
    #[error("The server speaks control protocol {server}, this app {API_VERSION}. Update the older one.")]
    Incompatible { server: u32 },
    #[error("{0}")]
    Protocol(String),
}

/// What a UI wants to hear about. Servers up to 0.0.210 only know `tray`.
#[derive(Debug, Clone, Copy)]
pub struct EventOptions {
    /// Updates only a tray icon needs.
    pub tray: bool,
    /// Names of the events to send; empty means all.
    pub only: &'static [&'static str],
    pub heartbeat_secs: u64,
}

impl Default for EventOptions {
    fn default() -> Self {
        Self {
            tray: false,
            only: &[],
            heartbeat_secs: HEARTBEAT_SECS,
        }
    }
}

impl EventOptions {
    fn path(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if self.tray {
            query.append_pair("tray", "true");
        }
        if !self.only.is_empty() {
            query.append_pair("only", &self.only.join(","));
        }
        if self.heartbeat_secs != HEARTBEAT_SECS {
            query.append_pair("heartbeat", &self.heartbeat_secs.to_string());
        }
        match query.finish() {
            query if query.is_empty() => EVENTS_PATH.into(),
            query => format!("{EVENTS_PATH}?{query}"),
        }
    }
}

/// Why a command did not return a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvokeError {
    /// The command failed; its error as JSON.
    Rejected(String),
    /// The command was not run, or its outcome is unknown.
    Client(ClientError),
}

/// A connection to one server. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    token: Arc<str>,
    presented: LastPresented,
}

/// Whether `url` stays on this machine.
fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn parse_address(text: &str) -> Result<Url, ClientError> {
    let invalid = |message: String| ClientError::InvalidAddress(message);
    let text = text.trim();
    let text = if text.contains("://") {
        text.to_string()
    } else {
        format!("https://{text}")
    };
    let mut url = Url::parse(&text).map_err(|e| invalid(format!("Invalid address: {e}")))?;
    if url.host().is_none() || !matches!(url.scheme(), "http" | "https") {
        return Err(invalid("The address must start with https://".into()));
    }
    if url.scheme() == "http" && !is_loopback(&url) {
        return Err(invalid(
            "Remote servers need an https:// address: the access token would \
             otherwise cross the network unencrypted"
                .into(),
        ));
    }
    url.set_query(None);
    url.set_fragment(None);
    // What a browser shows for the server is as good as its address.
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix("/control").unwrap_or(path).to_string();
    url.set_path(&path);
    Ok(url)
}

impl Client {
    pub fn new(target: &Target) -> Result<Self, ClientError> {
        let base = parse_address(&target.url)?;
        let pinned = match &target.fingerprint {
            Some(text) => Some(normalize_fingerprint(text).ok_or_else(|| {
                ClientError::InvalidAddress("Not a SHA-256 certificate fingerprint".into())
            })?),
            None => None,
        };
        let (tls, presented) =
            client_config(pinned).map_err(|e| ClientError::Protocol(e.to_string()))?;
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .connect_timeout(CONNECT_TIMEOUT)
            // A redirect would carry the token elsewhere, and a proxy from
            // the environment may be this very LocalRouter.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        Ok(Self {
            http,
            base,
            token: Arc::from(target.token.trim()),
            presented,
        })
    }

    /// The address without a trailing slash.
    pub fn url(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    /// The server is on this machine.
    pub fn is_loopback(&self) -> bool {
        is_loopback(&self.base)
    }

    /// The certificate last presented.
    pub fn presented(&self) -> Option<Presented> {
        self.presented.lock().clone()
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.url()))
            .header(TOKEN_HEADER, &*self.token)
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, ClientError> {
        request.send().await.map_err(|e| match self.presented() {
            Some(Presented {
                fingerprint,
                trusted: false,
            }) => ClientError::UntrustedCertificate { fingerprint },
            _ => ClientError::Unreachable(root_cause(&e)),
        })
    }

    pub async fn ping(&self) -> Result<Ping, ClientError> {
        // Without the token: the peer is not known to be a server yet.
        let request = self
            .http
            .get(format!("{}{PING_PATH}", self.url()))
            .timeout(STATUS_TIMEOUT);
        let ping: Ping = answer(self.send(request).await?).await?;
        if ping.service != SERVICE {
            return Err(not_a_server());
        }
        Ok(ping)
    }

    /// Check that this is a compatible server which accepts the token.
    pub async fn info(&self) -> Result<ServerInfo, ClientError> {
        let ping = self.ping().await?;
        if ping.api_version != API_VERSION {
            return Err(ClientError::Incompatible {
                server: ping.api_version,
            });
        }
        let request = self.request(Method::GET, INFO_PATH).timeout(STATUS_TIMEOUT);
        answer(self.send(request).await?).await
    }

    /// Run a command; the result is its JSON. Commands take as long as they
    /// take (a download, a model answering), so there is no timeout.
    pub async fn invoke(
        &self,
        command: &str,
        args: &serde_json::Value,
    ) -> Result<String, InvokeError> {
        let request = self
            .request(Method::POST, &format!("{INVOKE_PATH}/{command}"))
            .json(args);
        let response = self.send(request).await.map_err(InvokeError::Client)?;
        let status = response.status();
        if status != StatusCode::OK && status != StatusCode::UNPROCESSABLE_ENTITY {
            return Err(InvokeError::Client(error_of(response).await));
        }
        let text = response
            .text()
            .await
            .map_err(|e| InvokeError::Client(ClientError::Unreachable(root_cause(&e))))?;
        if status == StatusCode::OK {
            Ok(text)
        } else {
            Err(InvokeError::Rejected(text))
        }
    }

    /// Hand every event to `on_event` until the stream breaks, and return
    /// why. The first event is a heartbeat: from then on nothing is missed.
    pub async fn events(
        &self,
        options: EventOptions,
        mut on_event: impl FnMut(ServerEvent),
    ) -> ClientError {
        let path = options.path();
        let silence = Duration::from_secs(options.heartbeat_secs) * SILENT_HEARTBEATS;
        let opened =
            tokio::time::timeout(STATUS_TIMEOUT, self.send(self.request(Method::GET, &path)));
        let response = match opened.await {
            Ok(Ok(response)) if response.status() == StatusCode::OK => response,
            Ok(Ok(response)) => return error_of(response).await,
            Ok(Err(e)) => return e,
            Err(_) => return ClientError::Unreachable("the server does not answer".into()),
        };
        let mut body = response.bytes_stream();
        let mut buffer = Vec::new();
        loop {
            let chunk = match tokio::time::timeout(silence, body.next()).await {
                Err(_) => return ClientError::Unreachable("the server went silent".into()),
                Ok(None) => {
                    return ClientError::Unreachable("the server closed the connection".into())
                }
                Ok(Some(Err(e))) => return ClientError::Unreachable(root_cause(&e)),
                Ok(Some(Ok(chunk))) => chunk,
            };
            // Only the new bytes can hold the next line end.
            let mut searched = buffer.len();
            buffer.extend_from_slice(&chunk);
            let mut start = 0;
            while let Some(offset) = buffer[searched..].iter().position(|b| *b == b'\n') {
                let end = searched + offset;
                match serde_json::from_slice(&buffer[start..end]) {
                    Ok(event) => on_event(event),
                    Err(e) => return ClientError::Protocol(format!("Unreadable event: {e}")),
                }
                start = end + 1;
                searched = start;
            }
            buffer.drain(..start);
            if buffer.len() > MAX_EVENT_BYTES {
                return ClientError::Protocol("The server sent an oversized event".into());
            }
        }
    }

    /// A request to the server's own gateway. `path` starts with `/`.
    pub fn gateway(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.request(method, &format!("{GATEWAY_PATH}{path}"))
    }
}

fn not_a_server() -> ClientError {
    ClientError::Protocol("There is no LocalRouter server at this address".into())
}

async fn answer<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, ClientError> {
    if response.status() != StatusCode::OK {
        return Err(error_of(response).await);
    }
    response.json().await.map_err(|_| not_a_server())
}

async fn error_of(response: reqwest::Response) -> ClientError {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let message = serde_json::from_str::<ApiError>(&text).map(|e| e.error);
    match (status, message) {
        (StatusCode::UNAUTHORIZED, _) => ClientError::Unauthorized,
        (StatusCode::FORBIDDEN, Ok(message)) => ClientError::Forbidden(message),
        (_, Ok(message)) => ClientError::Protocol(message),
        (_, Err(_)) => ClientError::Protocol(format!("The server answered {status}")),
    }
}

/// The innermost error: reqwest's own message only says that a request to
/// the URL failed.
fn root_cause(error: &dyn std::error::Error) -> String {
    let mut cause = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> Result<String, ClientError> {
        parse_address(text).map(|url| url.as_str().trim_end_matches('/').to_string())
    }

    #[test]
    fn a_stream_is_asked_for_what_is_wanted() {
        let path = |options: EventOptions| options.path();
        assert_eq!(path(EventOptions::default()), EVENTS_PATH);
        let tray = EventOptions {
            tray: true,
            ..Default::default()
        };
        assert_eq!(path(tray), format!("{EVENTS_PATH}?tray=true"));
        let some = EventOptions {
            only: &["a-changed", "b"],
            heartbeat_secs: 60,
            ..Default::default()
        };
        assert_eq!(
            path(some),
            format!("{EVENTS_PATH}?only=a-changed%2Cb&heartbeat=60")
        );
    }

    #[test]
    fn remote_addresses_are_encrypted() {
        assert_eq!(address("server:3627").unwrap(), "https://server:3627");
        assert_eq!(
            address(" https://server:3627/ ").unwrap(),
            "https://server:3627"
        );
        assert_eq!(
            address("server:3625/control/").unwrap(),
            "https://server:3625"
        );
        assert_eq!(
            address("https://host/router/?a#b").unwrap(),
            "https://host/router"
        );
        for local in [
            "http://localhost:3627",
            "http://127.0.0.1:3627",
            "http://[::1]:3627",
        ] {
            assert_eq!(address(local).unwrap(), local);
        }
        for refused in [
            "http://192.168.1.4:3627",
            "http://localhost.example.com",
            "ftp://server",
            "https://",
        ] {
            assert!(address(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_malformed_fingerprint_is_not_ignored() {
        let target = Target {
            url: "https://server".into(),
            token: String::new(),
            fingerprint: Some("AB:CD".into()),
        };
        assert!(Client::new(&target).is_err());
    }
}
