//! Readings parsed from provider responses, and the account identity they
//! belong to.

use serde::{Deserialize, Serialize};

/// Whether an account is a flat-rate subscription or pay-as-you-go API usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    Subscription,
    Api,
}

impl AccountKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AccountKind::Subscription => "subscription",
            AccountKind::Api => "api",
        }
    }
}

/// A usage account: one provider family billed one way, and — when the
/// credentials tell logins apart — one login. Several LocalRouter providers
/// and proxied tools can feed the same account (Claude Code through the proxy
/// and a LocalRouter Claude provider share one Claude subscription; Codex
/// and a LocalRouter ChatGPT provider signed in to the same ChatGPT account
/// share one ChatGPT subscription).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AccountRef {
    /// Provider family, e.g. `anthropic`, `openai`, `github-copilot`.
    pub provider: String,
    pub kind: AccountKind,
    /// Which login of the family, when known: a [`login_tag`] of the
    /// provider's account id (ChatGPT's `chatgpt_account_id`). `None` when
    /// the request does not say; the tracker then uses the family's account.
    pub login: Option<String>,
}

impl AccountRef {
    pub fn new(provider: impl Into<String>, kind: AccountKind) -> Self {
        Self {
            provider: provider.into(),
            kind,
            login: None,
        }
    }

    pub fn subscription(provider: impl Into<String>) -> Self {
        Self::new(provider, AccountKind::Subscription)
    }

    pub fn api(provider: impl Into<String>) -> Self {
        Self::new(provider, AccountKind::Api)
    }

    /// The ChatGPT subscription of the ChatGPT account `account_id` (the
    /// `chatgpt_account_id` claim), or of an unknown one.
    pub fn chatgpt(account_id: Option<&str>) -> Self {
        Self {
            login: account_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(login_tag),
            ..Self::subscription("openai")
        }
    }

    /// The family's id, e.g. `anthropic:subscription`: the id of its first
    /// (or only) login.
    pub fn base_id(&self) -> String {
        format!("{}:{}", self.provider, self.kind.as_str())
    }

    /// Stable id: [`base_id`](Self::base_id), plus `:<login>` when the login
    /// is known. The tracker files a family's first login under the base id
    /// (so ids recorded before logins were told apart keep working) and
    /// further logins under this one; see `UsageTracker::account_id`.
    pub fn id(&self) -> String {
        match &self.login {
            Some(login) => format!("{}:{login}", self.base_id()),
            None => self.base_id(),
        }
    }

    /// Parse an id produced by [`AccountRef::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        let mut parts = id.splitn(3, ':');
        let provider = parts.next().filter(|p| !p.is_empty())?;
        let kind = match parts.next()? {
            "subscription" => AccountKind::Subscription,
            "api" => AccountKind::Api,
            _ => return None,
        };
        let login = match parts.next() {
            Some("") => return None,
            other => other.map(str::to_string),
        };
        Some(Self {
            login,
            ..Self::new(provider, kind)
        })
    }
}

/// A short, stable tag for a provider account id: the first 10 hex digits of
/// its FNV-1a hash. Account ids are opaque; the tag only tells logins apart
/// in ids and the state file without repeating the raw id there.
pub fn login_tag(account_id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in account_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")[..10].to_string()
}

/// Where a reading came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DataSource {
    /// Rate-limit headers on traffic through the HTTPS inspection proxy.
    ProxyHeaders,
    /// A usage response (e.g. Claude Code's `/usage`) seen by the proxy.
    ProxyUsageResponse,
    /// Rate-limit headers on LocalRouter's own provider calls.
    GatewayHeaders,
    /// LocalRouter asked a connected provider's usage endpoint.
    ProviderApi,
    /// LocalRouter asked the usage endpoint with a CLI tool's saved login.
    CliLogin,
}

/// A percentage-of-limit window (e.g. Claude's weekly cap).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowReading {
    /// Stable id: `five_hour`, `seven_day`, `seven_day_fable`, `monthly`, …
    pub id: String,
    /// Human label, e.g. "Weekly".
    pub label: String,
    /// Used share of the limit, 0–100 (may exceed 100 when over).
    pub used_percent: f64,
    /// When the window resets (unix seconds).
    pub resets_at: Option<i64>,
    /// Window length in seconds, when known.
    pub window_secs: Option<i64>,
}

/// A count-based limit from rate-limit headers (requests, tokens, …).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct QuotaReading {
    /// e.g. `requests`, `tokens`, `input_tokens`, `requests_day`.
    pub id: String,
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

/// Prepaid credit, balance or overage spend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CreditsReading {
    /// e.g. "Extra usage", "Credits", "Key limit".
    pub label: String,
    pub balance_usd: Option<f64>,
    pub limit_usd: Option<f64>,
    pub used_usd: Option<f64>,
    #[serde(default)]
    pub unlimited: bool,
    /// `USD` when the amounts are dollars; `None` for provider credit units.
    #[serde(default)]
    pub currency: Option<String>,
}

/// One usage-limit reset the account can use (a Codex reset credit, a
/// Claude banked grant, or Claude's weekly session reset).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResetOffer {
    /// The provider's id for it (Codex credit id, Claude grant id, or
    /// `session_reset` for Claude's weekly session reset).
    pub id: String,
    /// e.g. "Full reset (Weekly + 5 hr)".
    pub title: String,
    /// Uses left.
    pub count: u32,
    /// When it expires (unix seconds).
    pub expires_at: Option<i64>,
    /// Window ids it clears (`five_hour`, `seven_day`, …); empty when it
    /// clears every window.
    #[serde(default)]
    pub clears: Vec<String>,
    /// The provider says it can be used right now.
    pub usable_now: bool,
}

/// The usage-limit resets an account has.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResetInventory {
    /// Resets that can be used now.
    pub available: u32,
    /// The resets one by one, when the provider lists them (a count alone
    /// leaves this empty).
    #[serde(default)]
    pub offers: Vec<ResetOffer>,
}

impl ResetInventory {
    /// An inventory from listed offers; `available` counts the usable ones.
    pub fn from_offers(offers: Vec<ResetOffer>) -> Self {
        let available = offers
            .iter()
            .filter(|o| o.usable_now)
            .map(|o| o.count)
            .sum();
        Self { available, offers }
    }
}

/// Everything one response or usage endpoint told us about an account.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageReport {
    /// Raw plan identifier (e.g. `default_claude_max_20x`, `pro`).
    pub plan: Option<String>,
    pub windows: Vec<WindowReading>,
    pub quotas: Vec<QuotaReading>,
    pub credits: Option<CreditsReading>,
    /// Provider's own verdict: `allowed`, `allowed_warning`, `rejected`.
    pub status: Option<String>,
    /// Who the login belongs to (e.g. the ChatGPT account's email), to tell
    /// accounts of the same family apart in the UI. Not a reading by itself.
    pub login_label: Option<String>,
    /// Usage-limit resets the account has, when the response says.
    pub resets: Option<ResetInventory>,
}

impl UsageReport {
    pub fn is_empty(&self) -> bool {
        self.plan.is_none()
            && self.windows.is_empty()
            && self.quotas.is_empty()
            && self.credits.is_none()
            && self.status.is_none()
            && self.resets.is_none()
    }
}

/// Labels for the well-known window ids.
pub fn window_label(id: &str) -> String {
    match id {
        "five_hour" => "5-hour session".to_string(),
        "seven_day" => "Weekly".to_string(),
        "monthly" => "Monthly".to_string(),
        "extra_usage" => "Extra usage".to_string(),
        other => {
            if let Some(model) = other.strip_prefix("seven_day_") {
                format!("Weekly · {}", title_case(model))
            } else if let Some(model) = other.strip_prefix("five_hour_") {
                format!("5-hour · {}", title_case(model))
            } else {
                title_case(other)
            }
        }
    }
}

/// What a usage-limit reset is called after the limits it clears, as it
/// reads in running text: `Fable reset`, `weekly + 5-hour reset`,
/// `full reset` (every limit).
///
/// Claude's grants for the limit of its overage-included models
/// (`seven_day_overage_included`) are called Fable resets, as Claude Code
/// calls them.
pub fn reset_kind_name(clears: &[String]) -> String {
    if clears.is_empty() {
        return "full reset".to_string();
    }
    // Longest limit first, whatever order the provider listed them in.
    let rank = |id: &str| match id {
        "monthly" => 0,
        "seven_day" => 1,
        id if id.starts_with("seven_day_") => 2,
        "five_hour" => 4,
        _ => 3,
    };
    let mut ids: Vec<&String> = clears.iter().collect();
    ids.sort_by_key(|id| rank(id));
    ids.dedup();
    let names: Vec<String> = ids
        .into_iter()
        .map(|id| match id.as_str() {
            "five_hour" => "5-hour".to_string(),
            "seven_day" => "weekly".to_string(),
            "monthly" => "monthly".to_string(),
            "seven_day_overage_included" => "Fable".to_string(),
            other => match other.strip_prefix("seven_day_") {
                Some(model) => title_case(model),
                None => title_case(other),
            },
        })
        .collect();
    format!("{} reset", names.join(" + "))
}

/// Typical window lengths for well-known ids.
pub fn window_secs_for(id: &str) -> Option<i64> {
    if id == "five_hour" || id.starts_with("five_hour_") {
        Some(5 * 3600)
    } else if id == "seven_day" || id.starts_with("seven_day_") {
        Some(7 * 86_400)
    } else {
        None
    }
}

/// Rate-limit periods a quota id can end in, with their length.
const QUOTA_PERIODS: &[(&str, i64)] = &[
    ("second", 1),
    ("minute", 60),
    ("hour", 3_600),
    ("day", 86_400),
    ("month", 30 * 86_400),
];

/// A quota id (`<metric>[_<period>]`, e.g. `tokens_minute`) as its metric
/// and period length: `("tokens", Some(60))`. Ids without a period suffix
/// (`requests`) have no known period.
pub fn split_quota_id(id: &str) -> (&str, Option<i64>) {
    for (name, secs) in QUOTA_PERIODS {
        if let Some(metric) = id
            .strip_suffix(name)
            .and_then(|m| m.strip_suffix('_'))
            .filter(|m| !m.is_empty())
        {
            return (metric, Some(*secs));
        }
    }
    (id, None)
}

/// The name of a quota period (`minute` for 60 s), for labels.
pub fn period_name(secs: i64) -> Option<&'static str> {
    QUOTA_PERIODS
        .iter()
        .find(|(_, s)| *s == secs)
        .map(|(name, _)| *name)
}

/// The quota id for `metric` limited per `period` (`second`, `minute`,
/// `hour`, `day`, `month`).
pub fn quota_id(metric: &str, period: &str) -> String {
    format!("{metric}_{period}")
}

fn title_case(s: &str) -> String {
    s.split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Turn a free-form name into a window-id fragment (`Claude Fable` →
/// `claude_fable`).
pub fn id_fragment(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_id_round_trips() {
        let a = AccountRef::subscription("github-copilot");
        assert_eq!(a.id(), "github-copilot:subscription");
        assert_eq!(AccountRef::from_id(&a.id()), Some(a));
        assert_eq!(AccountRef::from_id("openai:other"), None);
        assert_eq!(AccountRef::from_id(":api"), None);
        assert_eq!(AccountRef::from_id("openai:subscription:"), None);
        let chatgpt = AccountRef::chatgpt(Some("acc-1"));
        assert_eq!(chatgpt.base_id(), "openai:subscription");
        assert_eq!(
            chatgpt.id(),
            format!("openai:subscription:{}", login_tag("acc-1"))
        );
        assert_eq!(AccountRef::from_id(&chatgpt.id()), Some(chatgpt));
    }

    #[test]
    fn chatgpt_logins_are_told_apart_by_account_id() {
        assert_eq!(
            AccountRef::chatgpt(Some("acc-1")),
            AccountRef::chatgpt(Some(" acc-1 "))
        );
        assert_ne!(
            AccountRef::chatgpt(Some("acc-1")),
            AccountRef::chatgpt(Some("acc-2"))
        );
        assert_eq!(
            AccountRef::chatgpt(None),
            AccountRef::subscription("openai")
        );
        assert_eq!(
            AccountRef::chatgpt(Some("")),
            AccountRef::subscription("openai")
        );
        // Stable across releases: ids land in settings and the state file.
        assert_eq!(login_tag("acc-1"), login_tag("acc-1"));
        assert_eq!(login_tag("acc-1").len(), 10);
        assert_eq!(login_tag(""), "cbf29ce484");
    }

    #[test]
    fn labels_for_known_and_scoped_windows() {
        assert_eq!(window_label("seven_day"), "Weekly");
        assert_eq!(window_label("seven_day_fable"), "Weekly · Fable");
        assert_eq!(window_label("codex_other_primary"), "Codex Other Primary");
        assert_eq!(window_secs_for("seven_day_opus"), Some(604_800));
        assert_eq!(window_secs_for("monthly"), None);
    }

    #[test]
    fn resets_are_named_after_what_they_clear() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(reset_kind_name(&[]), "full reset");
        assert_eq!(
            reset_kind_name(&ids(&["seven_day_overage_included"])),
            "Fable reset"
        );
        assert_eq!(
            reset_kind_name(&ids(&["seven_day", "five_hour"])),
            "weekly + 5-hour reset"
        );
        assert_eq!(
            reset_kind_name(&ids(&["five_hour", "seven_day"])),
            "weekly + 5-hour reset"
        );
        assert_eq!(reset_kind_name(&ids(&["five_hour"])), "5-hour reset");
        assert_eq!(reset_kind_name(&ids(&["seven_day_opus"])), "Opus reset");
        assert_eq!(reset_kind_name(&ids(&["extra_thing"])), "Extra Thing reset");
    }

    #[test]
    fn quota_ids_split_into_metric_and_period() {
        assert_eq!(split_quota_id("tokens_minute"), ("tokens", Some(60)));
        assert_eq!(split_quota_id("requests_day"), ("requests", Some(86_400)));
        assert_eq!(
            split_quota_id("input_tokens_second"),
            ("input_tokens", Some(1))
        );
        assert_eq!(split_quota_id("requests"), ("requests", None));
        assert_eq!(split_quota_id("input_tokens"), ("input_tokens", None));
        assert_eq!(split_quota_id("_day"), ("_day", None));
        assert_eq!(split_quota_id("day"), ("day", None));
        assert_eq!(period_name(3_600), Some("hour"));
        assert_eq!(period_name(7), None);
        assert_eq!(quota_id("tokens", "day"), "tokens_day");
    }

    #[test]
    fn id_fragment_normalizes() {
        assert_eq!(id_fragment("Claude Fable 5"), "claude_fable_5");
        assert_eq!(id_fragment("--x--"), "x");
    }
}
