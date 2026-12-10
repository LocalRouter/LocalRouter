//! Usage endpoint clients. Each takes a credential and returns a parsed
//! report; callers decide when (and whether) to ask.

use std::time::Duration;

use serde_json::Value;

use crate::bodies;
use crate::resets::RedeemOutcome;
use crate::types::{ResetInventory, UsageReport};

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// The usage request that also lists Claude's usage-limit resets (banked
/// grants and the weekly session reset), as Claude Code asks it.
const CLAUDE_USAGE_WITH_RESETS_URL: &str =
    "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&at_wall=1&skip_spend=1";
const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const CLAUDE_API_BASE: &str = "https://api.anthropic.com";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_RESET_CREDITS_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const CODEX_RESET_CONSUME_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume";
/// Claude Code version sent with reset requests until one is seen on proxied
/// Claude Code traffic (Claude serves reset data to recent CLI versions).
const CLAUDE_CLI_FALLBACK_VERSION: &str = "2.1.341";

static CLAUDE_CLI_VERSION: parking_lot::RwLock<Option<String>> = parking_lot::RwLock::new(None);

/// Remember the Claude Code version from a proxied request's User-Agent
/// (`claude-cli/2.1.341 (external, cli)`).
pub fn note_claude_cli_user_agent(user_agent: &str) {
    let Some(rest) = user_agent.strip_prefix("claude-cli/") else {
        return;
    };
    let version: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect();
    if version.is_empty() || version.len() > 32 {
        return;
    }
    let current = CLAUDE_CLI_VERSION.read().clone();
    if current.as_deref() != Some(version.as_str()) {
        *CLAUDE_CLI_VERSION.write() = Some(version);
    }
}

fn claude_cli_user_agent() -> String {
    let version = CLAUDE_CLI_VERSION
        .read()
        .clone()
        .unwrap_or_else(|| CLAUDE_CLI_FALLBACK_VERSION.to_string());
    format!("claude-cli/{version} (external, cli)")
}
const COPILOT_USER_URL: &str = "https://api.github.com/copilot_internal/user";

#[derive(Debug, Clone, PartialEq)]
pub enum FetchError {
    /// The credential was rejected (expired, revoked, or lacks the scope).
    Unauthorized,
    /// The endpoint throttled us; retry after this many seconds if given.
    RateLimited(Option<u64>),
    Http(u16),
    Network(String),
    /// The body was not a usage response.
    Unrecognized,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Unauthorized => write!(f, "login rejected"),
            FetchError::RateLimited(Some(s)) => write!(f, "rate limited (retry in {s}s)"),
            FetchError::RateLimited(None) => write!(f, "rate limited"),
            FetchError::Http(code) => write!(f, "HTTP {code}"),
            FetchError::Network(e) => write!(f, "network error: {e}"),
            FetchError::Unrecognized => write!(f, "unrecognized response"),
        }
    }
}

/// A plain client for usage polls (no provider middleware, so polls are not
/// mistaken for model traffic).
///
/// Never proxied: the process may inherit `HTTPS_PROXY` pointing at a
/// LocalRouter HTTPS proxy, and polls must go straight to the provider.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .user_agent(concat!("LocalRouter/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default()
}

async fn get_json(req: reqwest::RequestBuilder) -> Result<Value, FetchError> {
    let resp = req
        .send()
        .await
        .map_err(|e| FetchError::Network(e.to_string()))?;
    json_body(resp).await
}

/// A usage endpoint's response as JSON, or the error its status means.
/// Shared with providers that ask their usage endpoint through their own
/// HTTP client.
pub async fn json_body(resp: reqwest::Response) -> Result<Value, FetchError> {
    check_status(resp.status().as_u16(), resp.headers())?;
    resp.json::<Value>()
        .await
        .map_err(|_| FetchError::Unrecognized)
}

/// The error an unsuccessful usage-endpoint status means.
pub fn check_status(status: u16, headers: &http::HeaderMap) -> Result<(), FetchError> {
    match status {
        200..=299 => Ok(()),
        401 | 403 => Err(FetchError::Unauthorized),
        429 => {
            let retry = headers
                .get(http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| parse_retry_after(v, chrono::Utc::now().timestamp()));
            Err(FetchError::RateLimited(retry))
        }
        other => Err(FetchError::Http(other)),
    }
}

/// `Retry-After` as delay-seconds or an HTTP-date, in seconds from `now`.
pub fn parse_retry_after(value: &str, now: i64) -> Option<u64> {
    let v = value.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(secs);
    }
    let at = chrono::DateTime::parse_from_rfc2822(v).ok()?.timestamp();
    Some((at - now).max(0) as u64)
}

fn claude_request(builder: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    builder
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("Accept", "application/json")
        .header(reqwest::header::USER_AGENT, claude_cli_user_agent())
        .header("x-app", "cli")
}

/// Claude subscription usage (`/api/oauth/usage`) with a Claude OAuth token,
/// with the account's usage-limit resets. A login the reset data is refused
/// to still gets its usage.
pub async fn fetch_claude_usage(
    client: &reqwest::Client,
    token: &str,
) -> Result<UsageReport, FetchError> {
    let body = match get_json(claude_request(
        client.get(CLAUDE_USAGE_WITH_RESETS_URL),
        token,
    ))
    .await
    {
        Err(FetchError::Http(400 | 404) | FetchError::Unauthorized) => {
            get_json(claude_request(client.get(CLAUDE_USAGE_URL), token)).await?
        }
        other => other?,
    };
    bodies::parse_claude_usage(&body).ok_or(FetchError::Unrecognized)
}

/// The organization a Claude OAuth login belongs to (resets are used per
/// organization).
pub async fn fetch_claude_organization(
    client: &reqwest::Client,
    token: &str,
) -> Result<String, FetchError> {
    let body = get_json(claude_request(client.get(CLAUDE_PROFILE_URL), token)).await?;
    body.pointer("/organization/uuid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or(FetchError::Unrecognized)
}

/// Use one Claude usage-limit reset: the weekly session reset
/// (`session_reset`) or a banked grant by id.
pub async fn redeem_claude_reset(
    client: &reqwest::Client,
    token: &str,
    organization: &str,
    offer_id: &str,
    request_id: &str,
) -> RedeemOutcome {
    let body = if offer_id == bodies::CLAUDE_SESSION_RESET_ID {
        serde_json::json!({"program": "juniper_tide"})
    } else {
        serde_json::json!({
            "program": "cedar_ember",
            "grant_id": offer_id,
            "request_id": request_id,
        })
    };
    let url = format!(
        "{CLAUDE_API_BASE}/api/organizations/{}/reset_rate_limits",
        url_segment(organization)
    );
    let result = post_json(
        claude_request(client.post(url), token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body),
    )
    .await;
    match result {
        Ok(v) => claude_redeem_outcome(&v),
        Err(e) => RedeemOutcome::Failed(e.to_string()),
    }
}

/// The outcome a Claude `reset_rate_limits` answer means.
pub fn claude_redeem_outcome(body: &Value) -> RedeemOutcome {
    match body.get("result").and_then(Value::as_str) {
        Some("reset") => RedeemOutcome::Reset,
        Some(r @ ("not_limited" | "already_used")) => RedeemOutcome::NotNeeded(r.to_string()),
        Some(r @ ("cooldown" | "ineligible" | "unavailable")) => {
            RedeemOutcome::Refused(r.to_string())
        }
        Some(other) => RedeemOutcome::Refused(other.to_string()),
        None => RedeemOutcome::Failed("unrecognized response".to_string()),
    }
}

/// ChatGPT usage-limit reset credits, one by one.
pub async fn fetch_codex_reset_credits(
    client: &reqwest::Client,
    token: &str,
    account_id: Option<&str>,
) -> Result<ResetInventory, FetchError> {
    let body = get_json(codex_request(
        client.get(CODEX_RESET_CREDITS_URL),
        token,
        account_id,
    ))
    .await?;
    bodies::parse_codex_reset_credits(&body).ok_or(FetchError::Unrecognized)
}

/// Use one ChatGPT usage-limit reset credit (`credit_id`, or the one the
/// server picks). `request_id` makes the use idempotent.
pub async fn redeem_codex_reset(
    client: &reqwest::Client,
    token: &str,
    account_id: Option<&str>,
    credit_id: Option<&str>,
    request_id: &str,
) -> RedeemOutcome {
    let mut body = serde_json::json!({"redeem_request_id": request_id});
    if let Some(id) = credit_id {
        body["credit_id"] = Value::String(id.to_string());
    }
    let result = post_json(
        codex_request(client.post(CODEX_RESET_CONSUME_URL), token, account_id)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body),
    )
    .await;
    match result {
        Ok(v) => codex_redeem_outcome(&v),
        Err(e) => RedeemOutcome::Failed(e.to_string()),
    }
}

/// The outcome a ChatGPT reset-credit `consume` answer means.
pub fn codex_redeem_outcome(body: &Value) -> RedeemOutcome {
    match body.get("code").and_then(Value::as_str) {
        Some("reset") => RedeemOutcome::Reset,
        Some(c @ ("nothing_to_reset" | "already_redeemed")) => {
            RedeemOutcome::NotNeeded(c.to_string())
        }
        Some(other) => RedeemOutcome::Refused(other.to_string()),
        None => RedeemOutcome::Failed("unrecognized response".to_string()),
    }
}

fn codex_request(
    builder: reqwest::RequestBuilder,
    token: &str,
    account_id: Option<&str>,
) -> reqwest::RequestBuilder {
    let mut req = builder
        .bearer_auth(token)
        .header("Accept", "application/json");
    if let Some(id) = account_id.filter(|s| !s.is_empty()) {
        req = req.header("ChatGPT-Account-Id", id);
    }
    req
}

async fn post_json(req: reqwest::RequestBuilder) -> Result<Value, FetchError> {
    get_json(req).await
}

/// `s` with everything but unreserved URL characters percent-encoded.
fn url_segment(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// ChatGPT subscription usage (`/backend-api/wham/usage`).
pub async fn fetch_codex_usage(
    client: &reqwest::Client,
    token: &str,
    account_id: Option<&str>,
) -> Result<UsageReport, FetchError> {
    let body = get_json(codex_request(
        client.get(CODEX_USAGE_URL),
        token,
        account_id,
    ))
    .await?;
    bodies::parse_codex_usage(&body, crate::tracker::now_secs()).ok_or(FetchError::Unrecognized)
}

/// GitHub Copilot quotas (`copilot_internal/user`) with the GitHub OAuth token.
pub async fn fetch_copilot_usage(
    client: &reqwest::Client,
    github_token: &str,
) -> Result<UsageReport, FetchError> {
    let body = get_json(
        client
            .get(COPILOT_USER_URL)
            .header("Authorization", format!("token {github_token}"))
            .header("Accept", "application/json")
            .header("X-Github-Api-Version", "2025-04-01"),
    )
    .await?;
    bodies::parse_copilot_user(&body).ok_or(FetchError::Unrecognized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_seconds_and_http_date() {
        assert_eq!(parse_retry_after(" 120 ", 0), Some(120));
        let now = chrono::DateTime::parse_from_rfc2822("Sat, 10 Oct 2026 12:00:00 GMT")
            .unwrap()
            .timestamp();
        assert_eq!(
            parse_retry_after("Sat, 10 Oct 2026 12:05:00 GMT", now),
            Some(300)
        );
        assert_eq!(
            parse_retry_after("Sat, 10 Oct 2026 11:00:00 GMT", now),
            Some(0)
        );
        assert_eq!(parse_retry_after("soon", now), None);
    }

    #[test]
    fn redeem_answers() {
        use serde_json::json;
        assert_eq!(
            codex_redeem_outcome(&json!({"code":"reset","windows_reset":2})),
            RedeemOutcome::Reset
        );
        assert_eq!(
            codex_redeem_outcome(&json!({"code":"nothing_to_reset"})),
            RedeemOutcome::NotNeeded("nothing_to_reset".into())
        );
        assert_eq!(
            codex_redeem_outcome(&json!({"code":"no_credit"})),
            RedeemOutcome::Refused("no_credit".into())
        );
        assert!(matches!(
            codex_redeem_outcome(&json!({})),
            RedeemOutcome::Failed(_)
        ));
        assert_eq!(
            claude_redeem_outcome(&json!({"result":"reset","resets_left":0})),
            RedeemOutcome::Reset
        );
        assert_eq!(
            claude_redeem_outcome(&json!({"result":"not_limited"})),
            RedeemOutcome::NotNeeded("not_limited".into())
        );
        assert_eq!(
            claude_redeem_outcome(&json!({"result":"cooldown"})),
            RedeemOutcome::Refused("cooldown".into())
        );
        assert_eq!(
            claude_redeem_outcome(&json!({"result":"something_new"})),
            RedeemOutcome::Refused("something_new".into())
        );
    }

    #[test]
    fn claude_cli_version_comes_from_traffic() {
        note_claude_cli_user_agent("curl/8");
        note_claude_cli_user_agent("claude-cli/2.9.1 (external, cli)");
        assert_eq!(claude_cli_user_agent(), "claude-cli/2.9.1 (external, cli)");
        assert_eq!(url_segment("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn status_errors() {
        let mut h = http::HeaderMap::new();
        assert_eq!(check_status(200, &h), Ok(()));
        assert_eq!(check_status(401, &h), Err(FetchError::Unauthorized));
        assert_eq!(check_status(403, &h), Err(FetchError::Unauthorized));
        assert_eq!(check_status(500, &h), Err(FetchError::Http(500)));
        assert_eq!(check_status(429, &h), Err(FetchError::RateLimited(None)));
        h.insert("retry-after", "30".parse().unwrap());
        assert_eq!(
            check_status(429, &h),
            Err(FetchError::RateLimited(Some(30)))
        );
    }
}
