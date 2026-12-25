//! Wire types shared by the server and the client.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// Changes when a client and server of different versions could not
/// understand each other.
pub const API_VERSION: u32 = 1;

/// `service` of [`Ping`].
pub const SERVICE: &str = "localrouter-control";

/// What every path of the API begins with.
pub const API_PATH: &str = "/control/v1/";
pub const PING_PATH: &str = "/control/v1/ping";
pub const INFO_PATH: &str = "/control/v1/info";
pub const INVOKE_PATH: &str = "/control/v1/invoke";
pub const EVENTS_PATH: &str = "/control/v1/events";
pub const GATEWAY_PATH: &str = "/control/v1/gateway";

/// Carries the token on gateway requests, whose `Authorization` header
/// belongs to the gateway. Accepted on every path.
pub const TOKEN_HEADER: &str = "x-localrouter-control-token";

/// First event of a stream, and the one sent while nothing happens.
pub const HEARTBEAT_EVENT: &str = "control:heartbeat";
/// Events were lost: whatever is on screen may be out of date.
pub const RESYNC_EVENT: &str = "control:resync";
/// Seconds between heartbeats, unless the UI asks for fewer of them.
pub const HEARTBEAT_SECS: u64 = 15;
/// The longest time between heartbeats a UI can ask for.
pub const MAX_HEARTBEAT_SECS: u64 = 300;

/// What a token allows.
///
/// The categories follow `AdminMcpAccess`, the grants of the built-in
/// management MCP server, so both remote surfaces mean the same by them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    /// Settings and status without credentials or traffic. Every token has it.
    Read,
    /// Recorded traffic, logs, metrics and usage.
    Monitor,
    /// Clients, strategies, MCP servers, skills and settings.
    Configuration,
    /// Providers and their credentials (write-only) and models.
    Providers,
    /// Answering approval requests.
    Intercept,
    /// Everything that runs programs or changes the host machine, and access
    /// to the control API itself.
    Manage,
    /// Commands that return credentials in plain text.
    Secrets,
}

impl Grant {
    pub const ALL: [Grant; 7] = [
        Grant::Read,
        Grant::Monitor,
        Grant::Configuration,
        Grant::Providers,
        Grant::Intercept,
        Grant::Manage,
        Grant::Secrets,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Grant::Read => "read",
            Grant::Monitor => "monitor",
            Grant::Configuration => "configuration",
            Grant::Providers => "providers",
            Grant::Intercept => "intercept",
            Grant::Manage => "manage",
            Grant::Secrets => "secrets",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|grant| grant.name() == name)
    }
}

/// Answer to `GET /ping`: enough to tell a LocalRouter server from
/// something else on the port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    pub service: String,
    pub api_version: u32,
}

/// Answer to `GET /info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub api_version: u32,
    /// Version of LocalRouter.
    pub version: String,
    /// The machine's host name.
    pub name: String,
    /// `"macos"`, `"windows"` or `"linux"`.
    pub os: String,
    /// Tells whether the server runs on the UI's machine: the same value
    /// there as here. `None` when the server cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// What the token used for this request allows.
    pub grants: Vec<Grant>,
}

/// Body of every error that is not the command's own.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

/// One line of the event stream. The payload is passed through as text.
#[derive(Debug, Serialize, Deserialize)]
pub struct ServerEvent {
    pub event: String,
    pub payload: Box<RawValue>,
}

impl ServerEvent {
    /// `payload_json` must be valid JSON; anything else becomes `null`.
    pub fn new(event: impl Into<String>, payload_json: String) -> Self {
        Self {
            event: event.into(),
            payload: RawValue::from_string(payload_json)
                .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("valid JSON")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_names_match_their_serialization() {
        for grant in Grant::ALL {
            let json = serde_json::to_string(&grant).unwrap();
            assert_eq!(json, format!("\"{}\"", grant.name()));
            assert_eq!(Grant::parse(grant.name()), Some(grant));
        }
        assert_eq!(Grant::parse("root"), None);
    }

    #[test]
    fn event_payloads_pass_through_unchanged() {
        let line =
            serde_json::to_string(&ServerEvent::new("a", r#"{"b":1.50}"#.to_string())).unwrap();
        assert_eq!(line, r#"{"event":"a","payload":{"b":1.50}}"#);
        let event: ServerEvent = serde_json::from_str(&line).unwrap();
        assert_eq!(event.payload.get(), r#"{"b":1.50}"#);
        assert_eq!(ServerEvent::new("a", "{".into()).payload.get(), "null");
    }
}
