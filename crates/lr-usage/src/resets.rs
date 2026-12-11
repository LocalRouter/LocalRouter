//! Usage-limit resets: using one (by hand or automatically at the limit)
//! and what requests that hit the limit meanwhile are answered with.
//!
//! One guard per account, so at most one reset is ever being used for it:
//!
//! - **Armed** — a request that hits the usage limit uses a reset when the
//!   account has automatic resets on and a reset that clears the limiting
//!   window. That request, and every one that hits the limit until the
//!   reset settles, is answered with a retryable error.
//! - **Redeeming** — the reset request is in flight (exactly one).
//! - **Grace** — the reset was used; for `reset_grace_secs` usage-limit
//!   errors still get the retryable answer while it reaches the provider's
//!   servers.
//! - **Spent** — usage-limit errors pass through unchanged, and no reset is
//!   used, until the account was seen with at least
//!   `reset_rearm_remaining_percent` of its limit left again. That keeps a
//!   reset that did not take (or one that ran out) from being followed by
//!   another for the same exhaustion.
//!
//! LocalRouter never holds or replays a request: the client's own retry
//! brings it back, and the client's own model selection decides where.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::bodies::CLAUDE_SESSION_RESET_ID;
use crate::tracker::{now_secs, UsageTracker};
use crate::types::{AccountRef, ResetInventory, ResetOffer};

/// `Retry-After` on the retryable answer. Codex and Claude Code both wait
/// exactly this long between their retries (Claude Code gives up on one
/// above 60 s; Codex retries 5xx only).
pub const RETRY_AFTER_SECS: u64 = 10;

/// What a request that hit the usage limit is answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitVerdict {
    /// Forward the provider's usage-limit error unchanged.
    PassThrough,
    /// Answer with a retryable error (see [`retryable_response`]).
    Retryable { retry_after_secs: u64 },
}

/// A response that says the account hit its usage limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitHit {
    /// The window that is exhausted (`five_hour`, `seven_day`, …), when the
    /// response says.
    pub window: Option<String>,
}

/// How a reset request ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedeemOutcome {
    /// The limit was reset.
    Reset,
    /// Nothing needed resetting (not at the limit, already reset): the
    /// account is usable, and no reset was spent.
    NotNeeded(String),
    /// The provider refused: no reset left, not eligible, cooling down.
    Refused(String),
    /// The request failed (network, login, unexpected answer).
    Failed(String),
}

impl RedeemOutcome {
    fn usable(&self) -> bool {
        matches!(self, RedeemOutcome::Reset | RedeemOutcome::NotNeeded(_))
    }

    fn describe(&self) -> String {
        match self {
            RedeemOutcome::Reset => "reset".to_string(),
            RedeemOutcome::NotNeeded(why)
            | RedeemOutcome::Refused(why)
            | RedeemOutcome::Failed(why) => why.clone(),
        }
    }
}

/// Uses a reset with the provider. Implemented by the app, which holds the
/// logins.
#[async_trait::async_trait]
pub trait ResetExecutor: Send + Sync {
    /// Use `offer` (or the provider's default when `None`) for `account`.
    /// `request_id` is the idempotency key of this one use.
    async fn redeem(
        &self,
        account: &AccountRef,
        offer: Option<&ResetOffer>,
        request_id: &str,
    ) -> RedeemOutcome;

    /// Called after a reset settled, to read the account's usage again.
    fn after_redeem(&self, _account: &AccountRef) {}
}

/// Who asked for a reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetTrigger {
    Manual,
    Auto,
}

/// The last reset used for an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResetEvent {
    /// Unix seconds.
    pub at: i64,
    pub trigger: ResetTrigger,
    /// The reset took (or nothing needed resetting).
    pub ok: bool,
    /// `reset`, or the provider's / LocalRouter's reason.
    pub outcome: String,
}

/// Where an account's guard is (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetPhase {
    Armed,
    Redeeming,
    Grace,
    Spent,
}

#[derive(Debug, Clone)]
pub(crate) struct Guard {
    phase: ResetPhase,
    /// End of the grace period (unix seconds).
    grace_until: i64,
    /// When the last reset settled; readings from before do not re-arm.
    settled_at: i64,
    /// A reading since then showed enough of the limit left.
    rearm_seen: bool,
    last: Option<ResetEvent>,
}

impl Default for Guard {
    fn default() -> Self {
        Self {
            phase: ResetPhase::Armed,
            grace_until: 0,
            settled_at: 0,
            rearm_seen: false,
            last: None,
        }
    }
}

impl Guard {
    /// Leave the grace period once it is over.
    fn tick(&mut self, now: i64) {
        if self.phase == ResetPhase::Grace && now >= self.grace_until {
            self.phase = if self.rearm_seen {
                ResetPhase::Armed
            } else {
                ResetPhase::Spent
            };
        }
    }

    /// A reading at `now` with `max_used` percent used on the account's
    /// fullest window.
    fn observe(&mut self, max_used: f64, now: i64, rearm_remaining: f64) {
        if !matches!(self.phase, ResetPhase::Grace | ResetPhase::Spent) || now < self.settled_at {
            return;
        }
        if 100.0 - max_used >= rearm_remaining {
            self.rearm_seen = true;
            if self.phase == ResetPhase::Spent {
                self.phase = ResetPhase::Armed;
            }
        }
    }
}

/// The reset state the UI shows for an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResetStateView {
    pub phase: ResetPhase,
    /// Automatic resets are on for the account.
    pub auto: bool,
    /// End of the grace period, while in it (unix seconds).
    pub grace_until: Option<i64>,
    pub last: Option<ResetEvent>,
}

/// Whether `offer` clears the limit on `window`: it clears every window,
/// names this one, or clears the weekly limit and `window` is a
/// model-scoped weekly one (`seven_day_<model>`). Ids are compared exactly:
/// a reset for one model's limit never counts for another window.
pub fn offer_clears(offer: &ResetOffer, window: &str) -> bool {
    clears_window(&offer.clears, window)
}

/// [`offer_clears`] for a reset that clears `clears`.
pub fn clears_window(clears: &[String], window: &str) -> bool {
    clears.is_empty()
        || clears.iter().any(|c| c == window)
        || (window.starts_with("seven_day_") && clears.iter().any(|c| c == "seven_day"))
}

/// Whether `offer` helps whatever limit was reached: it clears every window
/// or the weekly one. Used when the limit is not known.
fn offer_is_broad(offer: &ResetOffer) -> bool {
    offer.clears.is_empty() || offer.clears.iter().any(|c| c == "seven_day")
}

/// The offer to use for a limit on `window`: one usable now that clears it,
/// preferring the free weekly session reset, then the one expiring first.
/// With no window known, only a reset that clears the weekly limit (or every
/// limit) qualifies, so a reset for one model's limit is never spent on it.
pub fn choose_offer<'a>(
    inventory: &'a ResetInventory,
    window: Option<&str>,
) -> Option<&'a ResetOffer> {
    let clears = |o: &ResetOffer| match window {
        None => offer_is_broad(o),
        Some(w) => offer_clears(o, w),
    };
    inventory
        .offers
        .iter()
        .filter(|o| o.count > 0 && clears(o))
        .min_by_key(|o| {
            (
                !o.usable_now,
                o.id != CLAUDE_SESSION_RESET_ID,
                o.expires_at.unwrap_or(i64::MAX),
            )
        })
}

/// Whether `inventory` has a reset for a limit on `window`. A count without
/// a list (Codex's usage endpoint) is a reset that clears every window.
fn has_reset_for(inventory: &ResetInventory, window: Option<&str>) -> bool {
    if inventory.offers.is_empty() {
        return inventory.available > 0;
    }
    choose_offer(inventory, window).is_some()
}

/// A body-less description of the retryable answer for `account`'s
/// provider: status, content type and JSON body. Codex and Claude Code both
/// retry a 503 that carries `Retry-After`; a 429 they do not (Claude Code
/// never does for subscription logins), and an "overloaded" error sends
/// Claude Code down its fallback-model path.
pub fn retryable_response(account: &AccountRef) -> (u16, &'static str, Vec<u8>) {
    const MESSAGE: &str =
        "LocalRouter used a usage-limit reset for this account; it is taking effect, retry shortly";
    let body = if account.provider == "anthropic" {
        serde_json::json!({"type": "error", "error": {"type": "api_error", "message": MESSAGE}})
    } else {
        serde_json::json!({"error": {"type": "server_error", "message": MESSAGE}})
    };
    (503, "application/json", body.to_string().into_bytes())
}

/// The retryable answer as a Responses websocket error event (Codex retries
/// a wrapped 5xx that carries `retry-after`).
pub fn retryable_ws_event(account: &AccountRef, retry_after_secs: u64) -> String {
    let (status, _, body) = retryable_response(account);
    let mut event: serde_json::Value =
        serde_json::from_slice(&body).unwrap_or_else(|_| serde_json::json!({}));
    event["type"] = "error".into();
    event["status"] = status.into();
    event["headers"] = serde_json::json!({"retry-after": retry_after_secs.to_string()});
    event.to_string()
}

/// Whether a response could be a usage-limit hit worth reading the body of:
/// a 429 for a subscription whose provider has resets.
pub fn may_be_limit_hit(account: &AccountRef, status: u16) -> bool {
    status == 429 && supports_resets(account)
}

/// Accounts whose provider offers usage-limit resets.
pub fn supports_resets(account: &AccountRef) -> bool {
    account.kind == crate::types::AccountKind::Subscription
        && matches!(account.provider.as_str(), "anthropic" | "openai")
}

/// Whether a response is a usage-limit hit for `account`. Claude says so in
/// its unified rate-limit headers (a 429 without them is ordinary
/// throttling); ChatGPT in the error body's `type`.
pub fn detect_limit_hit(
    account: &AccountRef,
    status: u16,
    headers: &http::HeaderMap,
    body: &[u8],
) -> Option<LimitHit> {
    if !may_be_limit_hit(account, status) {
        return None;
    }
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase())
    };
    match account.provider.as_str() {
        "anthropic" => (header("anthropic-ratelimit-unified-status").as_deref()
            == Some("rejected"))
        .then(|| LimitHit {
            window: header("anthropic-ratelimit-unified-representative-claim")
                .filter(|w| !w.is_empty()),
        }),
        "openai" => {
            let json: serde_json::Value = serde_json::from_slice(body).ok()?;
            (json.pointer("/error/type").and_then(|v| v.as_str()) == Some("usage_limit_reached"))
                .then_some(LimitHit { window: None })
        }
        _ => None,
    }
}

impl UsageTracker {
    /// Install the app's reset executor (it holds the logins).
    pub fn set_reset_executor(&self, executor: Arc<dyn ResetExecutor>) {
        *self.reset_executor.write() = Some(executor);
    }

    /// How a request for `account` that hit the usage limit is answered;
    /// uses a reset when the account has automatic resets on and the guard
    /// is armed. Never waits.
    pub fn on_limit_hit(self: &Arc<Self>, account: &AccountRef, hit: &LimitHit) -> LimitVerdict {
        self.on_limit_hit_at(account, hit, now_secs())
    }

    pub(crate) fn on_limit_hit_at(
        self: &Arc<Self>,
        account: &AccountRef,
        hit: &LimitHit,
        now: i64,
    ) -> LimitVerdict {
        if !self.is_enabled() || !supports_resets(account) {
            return LimitVerdict::PassThrough;
        }
        let key = self.account_id(account);
        let config = self.config();
        let retryable = LimitVerdict::Retryable {
            retry_after_secs: RETRY_AFTER_SECS,
        };
        let offer = {
            let mut guards = self.reset_guards.lock();
            let guard = guards.entry(key.clone()).or_default();
            guard.tick(now);
            match guard.phase {
                ResetPhase::Redeeming | ResetPhase::Grace => return retryable,
                ResetPhase::Spent => return LimitVerdict::PassThrough,
                ResetPhase::Armed => {}
            }
            if !config.auto_reset_accounts.contains(&key) || self.reset_executor.read().is_none() {
                return LimitVerdict::PassThrough;
            }
            let inventory = self.reset_inventory(&key);
            let Some(inventory) = inventory.filter(|inv| has_reset_for(inv, hit.window.as_deref()))
            else {
                return LimitVerdict::PassThrough;
            };
            guard.phase = ResetPhase::Redeeming;
            choose_offer(&inventory, hit.window.as_deref()).cloned()
        };
        let tracker = self.clone();
        let account = account.clone();
        tokio::spawn(async move {
            tracker
                .run_redeem(&key, &account, offer, ResetTrigger::Auto)
                .await;
        });
        self.mark_changed();
        retryable
    }

    /// Use a reset for `account_id` now (the user asked). `offer_id` picks
    /// one; `None` takes the best one that clears the weekly limit (or the
    /// provider's default when it gave a count only), and refuses when the
    /// account only lists resets for narrower limits.
    pub async fn redeem_now(
        self: &Arc<Self>,
        account_id: &str,
        offer_id: Option<&str>,
    ) -> Result<ResetEvent, String> {
        let account = self
            .account_ref(account_id)
            .ok_or_else(|| format!("Unknown usage account {account_id}"))?;
        if !supports_resets(&account) {
            return Err("This account has no usage-limit resets".to_string());
        }
        if self.reset_executor.read().is_none() {
            return Err("Usage resets are not available".to_string());
        }
        let inventory = self.reset_inventory(account_id).unwrap_or_default();
        let offer = match offer_id {
            Some(id) => Some(
                inventory
                    .offers
                    .iter()
                    .find(|o| o.id == id)
                    .cloned()
                    .ok_or_else(|| "That reset is no longer available".to_string())?,
            ),
            None => {
                let best = choose_offer(&inventory, None).cloned();
                if best.is_none() && !inventory.offers.is_empty() {
                    return Err(
                        "None of this account's resets clears the weekly limit; choose one"
                            .to_string(),
                    );
                }
                best
            }
        };
        {
            let mut guards = self.reset_guards.lock();
            let guard = guards.entry(account_id.to_string()).or_default();
            guard.tick(now_secs());
            if guard.phase == ResetPhase::Redeeming {
                return Err("A reset is already being used for this account".to_string());
            }
            guard.phase = ResetPhase::Redeeming;
        }
        self.mark_changed();
        Ok(self
            .run_redeem(account_id, &account, offer, ResetTrigger::Manual)
            .await)
    }

    async fn run_redeem(
        &self,
        key: &str,
        account: &AccountRef,
        offer: Option<ResetOffer>,
        trigger: ResetTrigger,
    ) -> ResetEvent {
        let executor = self.reset_executor.read().clone();
        let request_id = uuid::Uuid::new_v4().to_string();
        let outcome = match &executor {
            Some(e) => e.redeem(account, offer.as_ref(), &request_id).await,
            None => RedeemOutcome::Failed("Usage resets are not available".to_string()),
        };
        let event = self.settle_redeem(key, offer.as_ref(), &outcome, trigger, now_secs());
        match &outcome {
            RedeemOutcome::Reset | RedeemOutcome::NotNeeded(_) => {
                tracing::info!("Usage reset for {key} ({trigger:?}): {}", event.outcome)
            }
            _ => tracing::warn!(
                "Usage reset for {key} ({trigger:?}) failed: {}",
                event.outcome
            ),
        }
        if let Some(e) = executor {
            e.after_redeem(account);
        }
        event
    }

    /// Record how a reset ended and move the guard on.
    pub(crate) fn settle_redeem(
        &self,
        key: &str,
        offer: Option<&ResetOffer>,
        outcome: &RedeemOutcome,
        trigger: ResetTrigger,
        now: i64,
    ) -> ResetEvent {
        let grace = self.config().reset_grace_secs as i64;
        let event = ResetEvent {
            at: now,
            trigger,
            ok: outcome.usable(),
            outcome: outcome.describe(),
        };
        {
            let mut guards = self.reset_guards.lock();
            let guard = guards.entry(key.to_string()).or_default();
            guard.settled_at = now;
            guard.rearm_seen = false;
            guard.last = Some(event.clone());
            if outcome.usable() {
                guard.phase = ResetPhase::Grace;
                guard.grace_until = now + grace;
            } else {
                guard.phase = ResetPhase::Spent;
            }
        }
        if *outcome == RedeemOutcome::Reset {
            self.spend_reset(key, offer.map(|o| o.id.as_str()));
        }
        self.mark_changed();
        event
    }

    /// A reading for `key` with `max_used` percent used on its fullest
    /// window: re-arms the guard when enough of the limit is left.
    pub(crate) fn observe_for_resets(&self, key: &str, max_used: f64, now: i64) {
        let rearm = self.config().reset_rearm_remaining_percent;
        if let Some(guard) = self.reset_guards.lock().get_mut(key) {
            guard.tick(now);
            guard.observe(max_used, now, rearm);
        }
    }

    /// The reset state of `key`, for the UI.
    pub(crate) fn reset_state_view(&self, key: &str, now: i64, auto: bool) -> ResetStateView {
        let mut guards = self.reset_guards.lock();
        let guard = guards.get_mut(key);
        match guard {
            Some(g) => {
                g.tick(now);
                ResetStateView {
                    phase: g.phase,
                    auto,
                    grace_until: (g.phase == ResetPhase::Grace).then_some(g.grace_until),
                    last: g.last.clone(),
                }
            }
            None => ResetStateView {
                phase: ResetPhase::Armed,
                auto,
                grace_until: None,
                last: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AccountKind, UsageReport, WindowReading};
    use lr_config::UsageTrackingConfig;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn offer(id: &str, clears: &[&str], usable: bool, expires: Option<i64>) -> ResetOffer {
        ResetOffer {
            id: id.into(),
            title: id.into(),
            count: 1,
            expires_at: expires,
            clears: clears.iter().map(|s| s.to_string()).collect(),
            usable_now: usable,
        }
    }

    #[test]
    fn offers_are_chosen_by_window_then_preference() {
        let inv = ResetInventory::from_offers(vec![
            offer("grant-late", &["seven_day"], true, Some(300)),
            offer("grant-early", &[], true, Some(200)),
            offer(CLAUDE_SESSION_RESET_ID, &["five_hour"], true, None),
        ]);
        assert_eq!(
            choose_offer(&inv, Some("five_hour")).unwrap().id,
            CLAUDE_SESSION_RESET_ID
        );
        assert_eq!(
            choose_offer(&inv, Some("seven_day")).unwrap().id,
            "grant-early"
        );
        assert_eq!(
            choose_offer(&inv, Some("seven_day_opus")).unwrap().id,
            "grant-early"
        );
        let session_only = ResetInventory::from_offers(vec![offer(
            CLAUDE_SESSION_RESET_ID,
            &["five_hour"],
            true,
            None,
        )]);
        assert!(choose_offer(&session_only, Some("seven_day")).is_none());
        assert!(!has_reset_for(&session_only, Some("seven_day")));
        let count_only = ResetInventory {
            available: 2,
            offers: vec![],
        };
        assert!(has_reset_for(&count_only, Some("seven_day")));
        assert!(!has_reset_for(&ResetInventory::default(), None));
    }

    #[test]
    fn model_resets_only_clear_their_own_limit() {
        let fable = offer("fable", &["seven_day_overage_included"], true, Some(100));
        assert!(offer_clears(&fable, "seven_day_overage_included"));
        assert!(!offer_clears(&fable, "seven_day"));
        assert!(!offer_clears(&fable, "seven_day_fable"));
        assert!(!offer_clears(&fable, "five_hour"));
        let weekly = offer("weekly", &["seven_day"], true, None);
        assert!(offer_clears(&weekly, "seven_day"));
        assert!(offer_clears(&weekly, "seven_day_opus"));
        assert!(!offer_clears(&weekly, "five_hour"));
        assert!(offer_clears(&offer("all", &[], true, None), "monthly"));

        let inv = ResetInventory::from_offers(vec![fable.clone()]);
        assert_eq!(
            choose_offer(&inv, Some("seven_day_overage_included"))
                .unwrap()
                .id,
            "fable"
        );
        // A hit on another limit, or on an unknown one, never spends it.
        assert!(choose_offer(&inv, Some("seven_day")).is_none());
        assert!(choose_offer(&inv, None).is_none());
        assert!(!has_reset_for(&inv, None));
        // With a broad reset listed too, the unknown limit takes that one.
        let both = ResetInventory::from_offers(vec![
            fable,
            offer("weekly", &["seven_day", "five_hour"], true, Some(900)),
        ]);
        assert_eq!(choose_offer(&both, None).unwrap().id, "weekly");
    }

    #[tokio::test]
    async fn reset_now_without_a_choice_never_spends_a_model_reset() {
        let tracker = Arc::new(UsageTracker::new(UsageTrackingConfig::default()));
        let account = AccountRef::subscription("anthropic");
        tracker.apply(
            &account,
            &UsageReport {
                windows: vec![window(100.0)],
                resets: Some(ResetInventory::from_offers(vec![offer(
                    "fable",
                    &["seven_day_overage_included"],
                    true,
                    None,
                )])),
                ..Default::default()
            },
            crate::types::DataSource::ProviderApi,
        );
        let executor = Arc::new(CountingExecutor {
            calls: AtomicUsize::new(0),
            outcome: RedeemOutcome::Reset,
            delay_ms: 0,
        });
        tracker.set_reset_executor(executor.clone());
        let key = account.id();
        assert!(tracker.redeem_now(&key, None).await.is_err());
        assert_eq!(executor.calls.load(Ordering::SeqCst), 0);
        // Picking it explicitly uses it.
        let event = tracker.redeem_now(&key, Some("fable")).await.unwrap();
        assert!(event.ok);
        assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> http::HeaderMap {
        let mut h = http::HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn limit_hits_are_detected_structurally() {
        let claude = AccountRef::subscription("anthropic");
        let rejected = headers(&[
            ("anthropic-ratelimit-unified-status", "rejected"),
            (
                "anthropic-ratelimit-unified-representative-claim",
                "five_hour",
            ),
        ]);
        assert_eq!(
            detect_limit_hit(&claude, 429, &rejected, b""),
            Some(LimitHit {
                window: Some("five_hour".into())
            })
        );
        // Ordinary throttling: no unified status.
        assert_eq!(detect_limit_hit(&claude, 429, &headers(&[]), b""), None);
        assert_eq!(detect_limit_hit(&claude, 500, &rejected, b""), None);
        // API keys have no resets.
        assert_eq!(
            detect_limit_hit(&AccountRef::api("anthropic"), 429, &rejected, b""),
            None
        );

        let chatgpt = AccountRef::chatgpt(None);
        let usage = br#"{"error":{"type":"usage_limit_reached","resets_at":1}}"#;
        assert_eq!(
            detect_limit_hit(&chatgpt, 429, &headers(&[]), usage),
            Some(LimitHit { window: None })
        );
        let route = br#"{"error":{"type":"route_rate_limit_exceeded"}}"#;
        assert_eq!(detect_limit_hit(&chatgpt, 429, &headers(&[]), route), None);
        assert_eq!(
            detect_limit_hit(&chatgpt, 429, &headers(&[]), b"nope"),
            None
        );
    }

    #[test]
    fn retryable_answers_are_503_in_the_providers_error_shape() {
        let (status, ct, body) = retryable_response(&AccountRef::subscription("anthropic"));
        assert_eq!((status, ct), (503, "application/json"));
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"]["type"], "api_error");
        let (status, _, body) = retryable_response(&AccountRef::chatgpt(None));
        assert_eq!(status, 503);
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"]["type"], "server_error");
        assert!(v["error"].get("code").is_none());
        let ws: serde_json::Value =
            serde_json::from_str(&retryable_ws_event(&AccountRef::chatgpt(None), 10)).unwrap();
        assert_eq!(ws["type"], "error");
        assert_eq!(ws["status"], 503);
        assert_eq!(ws["headers"]["retry-after"], "10");
        assert_eq!(ws["error"]["type"], "server_error");
        // The original wrapped event is detected as a hit.
        let original = br#"{"type":"error","status":429,"error":{"type":"usage_limit_reached"}}"#;
        assert!(detect_limit_hit(
            &AccountRef::chatgpt(None),
            429,
            &http::HeaderMap::new(),
            original
        )
        .is_some());
    }

    struct CountingExecutor {
        calls: AtomicUsize,
        outcome: RedeemOutcome,
        delay_ms: u64,
    }

    #[async_trait::async_trait]
    impl ResetExecutor for CountingExecutor {
        async fn redeem(&self, _: &AccountRef, _: Option<&ResetOffer>, _: &str) -> RedeemOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            self.outcome.clone()
        }
    }

    fn tracker_with(
        auto: bool,
        available: u32,
        outcome: RedeemOutcome,
    ) -> (Arc<UsageTracker>, Arc<CountingExecutor>) {
        let config = UsageTrackingConfig {
            auto_reset_accounts: if auto {
                vec!["openai:subscription".into()]
            } else {
                vec![]
            },
            ..Default::default()
        };
        let tracker = Arc::new(UsageTracker::new(config));
        tracker.apply(
            &AccountRef::chatgpt(None),
            &UsageReport {
                windows: vec![window(100.0)],
                resets: Some(ResetInventory {
                    available,
                    offers: vec![],
                }),
                ..Default::default()
            },
            crate::types::DataSource::ProviderApi,
        );
        let executor = Arc::new(CountingExecutor {
            calls: AtomicUsize::new(0),
            outcome,
            delay_ms: 50,
        });
        tracker.set_reset_executor(executor.clone());
        (tracker, executor)
    }

    fn window(used: f64) -> WindowReading {
        WindowReading {
            id: "codex_secondary".into(),
            label: "Weekly".into(),
            used_percent: used,
            resets_at: None,
            window_secs: Some(604_800),
        }
    }

    const HIT: LimitHit = LimitHit { window: None };
    const RETRY: LimitVerdict = LimitVerdict::Retryable {
        retry_after_secs: RETRY_AFTER_SECS,
    };

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_limit_hits_use_exactly_one_reset() {
        let (tracker, executor) = tracker_with(true, 1, RedeemOutcome::Reset);
        let account = AccountRef::chatgpt(None);
        let mut tasks = Vec::new();
        for _ in 0..100 {
            let t = tracker.clone();
            let a = account.clone();
            tasks.push(tokio::spawn(async move { t.on_limit_hit(&a, &HIT) }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap(), RETRY);
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
        // The spent reset is gone from the inventory.
        assert_eq!(
            tracker
                .reset_inventory("openai:subscription")
                .unwrap()
                .available,
            0
        );
        // Still in grace: retryable.
        assert_eq!(tracker.on_limit_hit(&account, &HIT), RETRY);
    }

    #[tokio::test]
    async fn grace_ends_in_pass_through_until_usage_recovers() {
        let (tracker, executor) = tracker_with(true, 2, RedeemOutcome::Reset);
        let account = AccountRef::chatgpt(None);
        let key = "openai:subscription";
        assert_eq!(tracker.on_limit_hit_at(&account, &HIT, 1_000), RETRY);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
        let settled = tracker.reset_guards.lock().get(key).unwrap().settled_at;
        // Within the grace period: retryable, no second reset.
        assert_eq!(tracker.on_limit_hit_at(&account, &HIT, settled + 30), RETRY);
        // After it, with no recovery seen: passed through, no reset used.
        assert_eq!(
            tracker.on_limit_hit_at(&account, &HIT, settled + 61),
            LimitVerdict::PassThrough
        );
        // A reading still near the limit does not re-arm.
        tracker.observe_for_resets(key, 95.0, settled + 70);
        assert_eq!(
            tracker.on_limit_hit_at(&account, &HIT, settled + 71),
            LimitVerdict::PassThrough
        );
        // Usage back with ≥10% left re-arms: the next hit uses a reset.
        tracker.observe_for_resets(key, 85.0, settled + 80);
        assert_eq!(tracker.on_limit_hit_at(&account, &HIT, settled + 90), RETRY);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(executor.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn recovery_seen_during_grace_re_arms_after_it() {
        let (tracker, _executor) = tracker_with(true, 2, RedeemOutcome::Reset);
        let key = "openai:subscription";
        tracker.settle_redeem(key, None, &RedeemOutcome::Reset, ResetTrigger::Auto, 1_000);
        // Readings from before the reset settled do not count.
        tracker.observe_for_resets(key, 0.0, 999);
        assert_eq!(
            tracker.reset_state_view(key, 1_061, true).phase,
            ResetPhase::Spent
        );
        tracker.settle_redeem(key, None, &RedeemOutcome::Reset, ResetTrigger::Auto, 2_000);
        tracker.observe_for_resets(key, 0.0, 2_010);
        assert_eq!(
            tracker.reset_state_view(key, 2_030, true).phase,
            ResetPhase::Grace
        );
        assert_eq!(
            tracker.reset_state_view(key, 2_061, true).phase,
            ResetPhase::Armed
        );
    }

    #[tokio::test]
    async fn refused_reset_passes_through_and_waits_for_recovery() {
        let (tracker, executor) = tracker_with(true, 1, RedeemOutcome::Refused("no_credit".into()));
        let account = AccountRef::chatgpt(None);
        assert_eq!(tracker.on_limit_hit(&account, &HIT), RETRY);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(
            tracker.on_limit_hit(&account, &HIT),
            LimitVerdict::PassThrough
        );
        assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
        let view = tracker.reset_state_view("openai:subscription", now_secs(), true);
        assert_eq!(view.phase, ResetPhase::Spent);
        assert_eq!(view.last.unwrap().outcome, "no_credit");
    }

    #[tokio::test]
    async fn without_auto_or_resets_nothing_is_used() {
        let (tracker, executor) = tracker_with(false, 1, RedeemOutcome::Reset);
        let account = AccountRef::chatgpt(None);
        assert_eq!(
            tracker.on_limit_hit(&account, &HIT),
            LimitVerdict::PassThrough
        );
        let (tracker2, executor2) = tracker_with(true, 0, RedeemOutcome::Reset);
        assert_eq!(
            tracker2.on_limit_hit(&account, &HIT),
            LimitVerdict::PassThrough
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(executor.calls.load(Ordering::SeqCst), 0);
        assert_eq!(executor2.calls.load(Ordering::SeqCst), 0);
        // API accounts never get one.
        assert_eq!(
            tracker.on_limit_hit(&AccountRef::new("openai", AccountKind::Api), &HIT),
            LimitVerdict::PassThrough
        );
    }

    #[tokio::test]
    async fn manual_and_auto_cannot_both_spend() {
        let (tracker, executor) = tracker_with(true, 2, RedeemOutcome::Reset);
        let account = AccountRef::chatgpt(None);
        let manual = {
            let t = tracker.clone();
            tokio::spawn(async move { t.redeem_now("openai:subscription", None).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        // Auto sees the manual reset in flight: retryable, no second use.
        assert_eq!(tracker.on_limit_hit(&account, &HIT), RETRY);
        // A second manual request is refused while one runs.
        assert!(tracker
            .redeem_now("openai:subscription", None)
            .await
            .is_err());
        let event = manual.await.unwrap().unwrap();
        assert!(event.ok);
        assert_eq!(event.trigger, ResetTrigger::Manual);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
    }
}
