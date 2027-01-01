//! Usage-limit windows as tray stats items: their panel value, their menu /
//! tooltip line, and automatically adding newly seen subscriptions to the
//! tray stats items.

use std::sync::Arc;

use chrono::TimeZone;
use lr_config::{ConfigManager, TraySource, TrayUsageShows};
use lr_usage::{
    AccountKind, ResetKindView, ResetPhase, UsageAccountView, UsageSnapshot, UsageTracker,
    UsageWindowView,
};

use crate::control::tray_graph::ResetBadge;
use crate::host::AppHandle;

/// A usage window's current reading, as shown by the tray.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitReading {
    /// e.g. "Claude Max 20x".
    pub account_title: String,
    pub window: UsageWindowView,
    /// The window's usage-reset mark.
    pub badge: Option<ResetBadge>,
}

/// The reset mark for one of an account's windows: available when the
/// account has a reset that clears that window, armed when LocalRouter will
/// also use it at the limit. A reset for another limit (a Fable reset on
/// the weekly bar) gives no mark.
pub fn reset_badge(account: &UsageAccountView, window: &str) -> Option<ResetBadge> {
    let clears = account
        .reset_kinds
        .iter()
        .any(|k| k.count > 0 && lr_usage::resets::clears_window(&k.clears, window));
    if !clears {
        return None;
    }
    let armed = account
        .reset_state
        .as_ref()
        .is_some_and(|s| s.auto && s.phase == ResetPhase::Armed);
    Some(if armed {
        ResetBadge::Armed
    } else {
        ResetBadge::Available
    })
}

impl LimitReading {
    /// Gauge fill, 0–1: the share used, or the share left. Empty once the
    /// window reset without a new reading.
    pub fn fill(&self, shows: TrayUsageShows) -> f32 {
        if self.window.stale {
            return 0.0;
        }
        let used = (self.window.used_percent / 100.0).clamp(0.0, 1.0);
        match shows {
            TrayUsageShows::Used => used as f32,
            TrayUsageShows::Remaining => (1.0 - used) as f32,
        }
    }

    /// Number-panel text: `45%` used or `55%` left, or `--` once the
    /// window reset.
    pub fn number(&self, shows: TrayUsageShows) -> String {
        if self.window.stale {
            "--".to_string()
        } else {
            match shows {
                TrayUsageShows::Used => format_percent(self.window.used_percent),
                TrayUsageShows::Remaining => format_remaining(self.window.used_percent),
            }
        }
    }
}

/// The reading for a `Usage` tray source, if the tracker has that window
/// (and the account is not hidden).
pub fn reading_for(snapshot: &UsageSnapshot, source: &TraySource) -> Option<LimitReading> {
    let TraySource::Usage { account, window } = source else {
        return None;
    };
    if !snapshot.enabled {
        return None;
    }
    let a = snapshot
        .accounts
        .iter()
        .find(|a| &a.id == account && !a.hidden)?;
    let w = a.windows.iter().find(|w| &w.id == window)?;
    Some(LimitReading {
        account_title: a.title.clone(),
        window: w.clone(),
        badge: reset_badge(a, &w.id),
    })
}

/// A used percentage for display, rounded *down* so a window with room left
/// never reads as 100%.
pub fn format_percent(used: f64) -> String {
    let p = used.max(0.0);
    format!("{}%", (p + 1e-6).floor() as i64)
}

/// The share left for a used percentage, as the complement of the
/// rounded-down used figure, so `45%` used and `55%` left always add up and
/// a window with room left never reads as `0%` left.
pub fn format_remaining(used: f64) -> String {
    let used = (used.max(0.0) + 1e-6).floor() as i64;
    format!("{}%", (100 - used).max(0))
}

/// A percentage of the window as the setting reports it: `45%` (used) or
/// `55% left`.
pub fn share(used: f64, shows: TrayUsageShows) -> String {
    match shows {
        TrayUsageShows::Used => format_percent(used),
        TrayUsageShows::Remaining => format!("{} left", format_remaining(used)),
    }
}

/// Tray menu / tooltip line for a usage item, e.g.
/// `A7D  Claude Max 20x · Weekly 45% · renews Tue 09:00 · on pace for 78%`.
pub fn usage_item_line(
    label: &str,
    reading: Option<&LimitReading>,
    shows: TrayUsageShows,
) -> String {
    match reading {
        Some(r) => format!(
            "{label}  {} · {}",
            r.account_title,
            window_line(&r.window, shows)
        ),
        None => format!("{label}  no data yet"),
    }
}

/// `Weekly 45% · renews Tue 09:00 · on pace for 78%`, or with `Remaining`
/// `Weekly 55% left · renews Tue 09:00 · on pace for 22% left`. "Renews"
/// is the window starting over; "reset" is kept for the resets one uses.
pub fn window_line(window: &UsageWindowView, shows: TrayUsageShows) -> String {
    if window.stale {
        return format!("{} renewed · waiting for new data", window.label);
    }
    let mut parts = vec![format!(
        "{} {}",
        window.label,
        share(window.used_percent, shows)
    )];
    if let Some(reset) = window
        .resets_at
        .and_then(|t| chrono::Local.timestamp_opt(t, 0).single())
    {
        parts.push(format!("renews {}", reset.format("%a %H:%M")));
    }
    if let Some(eta) = window
        .limit_eta
        .and_then(|t| chrono::Local.timestamp_opt(t, 0).single())
    {
        parts.push(format!("runs out ~{}", eta.format("%a %H:%M")));
    } else if let Some(projected) = window.projected_percent {
        parts.push(format!("on pace for {}", share(projected, shows)));
    }
    parts.join(" · ")
}

/// Subscription accounts the tray's Usage menu lists: shown, with limits.
pub fn menu_accounts(snapshot: &UsageSnapshot) -> Vec<&UsageAccountView> {
    if !snapshot.enabled {
        return Vec::new();
    }
    snapshot
        .accounts
        .iter()
        .filter(|a| a.kind == AccountKind::Subscription && !a.hidden && !a.windows.is_empty())
        .collect()
}

/// What a provider's subscriptions are called for short: `Claude`, `Codex`,
/// `Copilot`, else the provider's `label`.
pub fn family_name<'a>(provider: &str, label: &'a str) -> &'a str {
    match provider {
        "anthropic" => "Claude",
        "openai" => "Codex",
        "github-copilot" => "Copilot",
        _ => label,
    }
}

/// The short name an account goes by in the Usage row (`Claude`, `Codex`,
/// `Copilot`), with its login when the family has several.
pub fn short_name(account: &UsageAccountView, accounts: &[&UsageAccountView]) -> String {
    let base = family_name(&account.provider, &account.provider_label);
    let shared = accounts
        .iter()
        .filter(|a| a.provider == account.provider)
        .count()
        > 1;
    match (&account.login_label, shared) {
        (Some(login), true) => format!("{base} ({login})"),
        _ => base.to_string(),
    }
}

/// An account's fullest current window (the one closest to its limit).
fn fullest_window(account: &UsageAccountView) -> Option<&UsageWindowView> {
    account
        .windows
        .iter()
        .filter(|w| !w.stale)
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
}

/// The Usage row: `Usage  Claude 20% · Codex 10%`, each account at its
/// fullest window.
pub fn summary_line(snapshot: &UsageSnapshot, shows: TrayUsageShows) -> String {
    let accounts = menu_accounts(snapshot);
    let parts: Vec<String> = accounts
        .iter()
        .map(|a| {
            let value = fullest_window(a)
                .map(|w| share(w.used_percent, shows))
                .unwrap_or_else(|| "--".to_string());
            format!("{} {value}", short_name(a, &accounts))
        })
        .collect();
    if parts.is_empty() {
        "Usage".to_string()
    } else {
        format!("Usage    {}", parts.join(" · "))
    }
}

/// The account's windows the Usage menu lists: all but those that renewed
/// more than a whole window length ago without a newer reading (the
/// provider stopped reporting them).
pub fn menu_windows(account: &UsageAccountView, now: i64) -> Vec<&UsageWindowView> {
    const DEFAULT_WINDOW_SECS: i64 = 7 * 86_400;
    account
        .windows
        .iter()
        .filter(|w| {
            !w.stale
                || w.resets_at.is_none_or(|renewed| {
                    now - renewed <= w.window_secs.unwrap_or(DEFAULT_WINDOW_SECS)
                })
        })
        .collect()
}

/// `a` or `an` for `phrase` (by its first letter).
pub fn indefinite_article(phrase: &str) -> &'static str {
    match phrase.chars().next().map(|c| c.to_ascii_lowercase()) {
        Some('a' | 'e' | 'i' | 'o' | 'u') => "an",
        _ => "a",
    }
}

/// `phrase` with its first letter capitalized.
fn capitalized(phrase: &str) -> String {
    let mut chars = phrase.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A day and time for a menu line: `Tue 09:00` within six days (a weekday
/// alone is unambiguous), else `Mar 8`.
pub fn short_date(t: i64, now: i64) -> String {
    match chrono::Local.timestamp_opt(t, 0).single() {
        Some(d) if t - now < 6 * 86_400 => d.format("%a %H:%M").to_string(),
        Some(d) => d.format("%b %-d").to_string(),
        None => String::new(),
    }
}

/// The menu line for a kind of reset, and whether it can be used now:
/// `Use a Fable reset now · 3 left · until Mar 8`, or what holds it back
/// (`5-hour reset · usable at the limit`). `busy` while a reset is being
/// used for the account.
pub fn reset_kind_line(kind: &ResetKindView, busy: bool, now: i64) -> (String, bool) {
    let mut details = vec![format!("{} left", kind.count)];
    if let Some(t) = kind.expires_at {
        details.push(format!("until {}", short_date(t, now)));
    }
    let held_back = if !kind.usable_now {
        Some("usable at the limit")
    } else if kind.nothing_to_clear {
        Some("nothing to reset yet")
    } else {
        None
    };
    match held_back {
        Some(why) => (
            format!(
                "{} · {why} · {}",
                capitalized(&kind.name),
                details.join(" · ")
            ),
            false,
        ),
        None => (
            format!(
                "Use {} {} now · {}",
                indefinite_article(&kind.name),
                kind.name,
                details.join(" · ")
            ),
            !busy,
        ),
    }
}

/// Whether the menu offers the account's auto-reset switch: it has a reset,
/// or auto-reset is on (so it can be turned off).
pub fn shows_auto_reset(account: &UsageAccountView) -> bool {
    account
        .reset_state
        .as_ref()
        .is_some_and(|s| s.auto || account.reset_kinds.iter().any(|k| k.count > 0))
}

/// `Auto-reset at limit: On` / `Off`.
pub fn auto_reset_line(account: &UsageAccountView) -> String {
    let on = account.reset_state.as_ref().is_some_and(|s| s.auto);
    format!("Auto-reset at limit: {}", if on { "On" } else { "Off" })
}

/// What the account's reset guard is doing, when it is worth a line.
pub fn reset_status_line(account: &UsageAccountView) -> Option<String> {
    let state = account.reset_state.as_ref()?;
    let local = |t: i64| {
        chrono::Local
            .timestamp_opt(t, 0)
            .single()
            .map(|d| d.format("%H:%M").to_string())
            .unwrap_or_default()
    };
    match state.phase {
        ResetPhase::Redeeming => Some("Using a reset…".to_string()),
        ResetPhase::Grace => Some(format!(
            "Reset used {} · taking effect",
            state.last.as_ref().map(|e| local(e.at)).unwrap_or_default()
        )),
        ResetPhase::Spent if state.auto => {
            Some("Auto-reset waits for usage to recover".to_string())
        }
        _ => state
            .last
            .as_ref()
            .filter(|e| !e.ok)
            .map(|e| format!("Last reset failed: {}", e.outcome)),
    }
}

/// Everything the Usage menu shows, to tell when it needs rebuilding.
pub fn usage_menu_signature(snapshot: &UsageSnapshot, shows: TrayUsageShows, now: i64) -> String {
    let mut out = summary_line(snapshot, shows);
    for a in menu_accounts(snapshot) {
        out.push('\n');
        out.push_str(&a.title);
        for w in menu_windows(a, now) {
            out.push('|');
            out.push_str(&window_line(w, shows));
        }
        let busy = a
            .reset_state
            .as_ref()
            .is_some_and(|s| s.phase == ResetPhase::Redeeming);
        for kind in &a.reset_kinds {
            out.push_str(&format!("|{:?}", reset_kind_line(kind, busy, now)));
        }
        out.push_str(&format!(
            "|{:?}|{}|{}",
            reset_status_line(a),
            shows_auto_reset(a),
            auto_reset_line(a)
        ));
    }
    out
}

/// The window a newly seen subscription contributes to the tray: weekly
/// when it has one, else monthly, else its first window.
fn headline_window(windows: &[UsageWindowView]) -> Option<&UsageWindowView> {
    windows
        .iter()
        .find(|w| w.id == "seven_day")
        .or_else(|| windows.iter().find(|w| w.id == "monthly"))
        .or_else(|| windows.first())
}

/// `account|window` keys of subscriptions' headline windows that have not
/// been added to the tray yet.
pub fn pending_tray_items(
    snapshot: &UsageSnapshot,
    already_added: &[String],
) -> Vec<(String, String)> {
    if !snapshot.enabled {
        return Vec::new();
    }
    snapshot
        .accounts
        .iter()
        .filter(|a| a.kind == AccountKind::Subscription && !a.hidden)
        .filter_map(|a| {
            let w = headline_window(&a.windows)?;
            let key = format!("{}|{}", a.id, w.id);
            (!already_added.contains(&key)).then(|| (a.id.clone(), w.id.clone()))
        })
        .collect()
}

/// Add newly seen subscriptions' headline windows to the tray stats items,
/// once each (a removed item stays removed).
pub async fn sync_tray_items(app: &AppHandle) {
    let (Some(tracker), Some(config_manager)) = (
        app.try_state::<Arc<UsageTracker>>(),
        app.try_state::<ConfigManager>(),
    ) else {
        return;
    };
    let pending = pending_tray_items(
        &tracker.snapshot(),
        &config_manager.get().usage_tracking.tray_items_added,
    );
    if pending.is_empty() {
        return;
    }
    let updated = config_manager.update(|cfg| {
        for (account, window) in &pending {
            cfg.ui.tray_stats.on_usage_window_seen(account, window);
            let key = format!("{account}|{window}");
            if !cfg.usage_tracking.tray_items_added.contains(&key) {
                cfg.usage_tracking.tray_items_added.push(key);
            }
        }
    });
    if let Err(e) = updated {
        tracing::warn!("Failed to add usage windows to the tray: {}", e);
        return;
    }
    if let Err(e) = config_manager.save().await {
        tracing::warn!("Failed to save tray usage items: {}", e);
    }
    // Keep the tracker's copy of the usage settings current.
    tracker.set_config(config_manager.get().usage_tracking);
    if let Some(tray) = app.try_state::<Arc<crate::control::tray_graph_manager::TrayGraphManager>>()
    {
        tray.update_config(config_manager.get().ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_usage::{DataSource, PaceStatus, UsageSpendView};

    fn window(id: &str, used: f64, stale: bool) -> UsageWindowView {
        UsageWindowView {
            id: id.into(),
            label: "Weekly".into(),
            used_percent: used,
            resets_at: Some(2_000_000_000),
            window_secs: Some(604_800),
            updated_at: 0,
            source: DataSource::ProxyHeaders,
            stale,
            elapsed_fraction: Some(0.5),
            projected_percent: Some(used * 2.0),
            limit_eta: None,
            pace: PaceStatus::Ok,
            slots: vec![],
            current_slot: 0,
            slot_secs: None,
            slots_basis: None,
            api_equivalent_usd: None,
            plan_share_usd: None,
            history: vec![],
        }
    }

    fn account(id: &str, kind: AccountKind, windows: Vec<UsageWindowView>) -> UsageAccountView {
        UsageAccountView {
            id: id.into(),
            provider: "anthropic".into(),
            provider_label: "Anthropic".into(),
            kind,
            title: "Claude Max 20x".into(),
            login_label: None,
            plan: None,
            plan_label: None,
            monthly_price_usd: None,
            plan_overridden: false,
            status: None,
            sources: vec![],
            first_seen: 0,
            last_seen: 0,
            hidden: false,
            windows,
            quotas: vec![],
            credits: None,
            reports_limits: true,
            spend: UsageSpendView::default(),
            value_multiplier: None,
            resets: None,
            reset_kinds: vec![],
            reset_state: None,
        }
    }

    fn kind(name: &str, clears: &[&str], count: u32) -> ResetKindView {
        ResetKindView {
            name: name.into(),
            count,
            expires_at: None,
            usable_now: true,
            offer_id: Some(format!("{name}-1")),
            clears: clears.iter().map(|c| c.to_string()).collect(),
            windows: vec![],
            nothing_to_clear: false,
        }
    }

    fn reset_state(auto: bool, phase: ResetPhase) -> lr_usage::ResetStateView {
        lr_usage::ResetStateView {
            phase,
            auto,
            grace_until: None,
            last: None,
        }
    }

    #[test]
    fn a_bar_is_marked_only_by_resets_that_clear_it() {
        let mut a = account(
            "anthropic:subscription",
            AccountKind::Subscription,
            vec![
                window("seven_day", 40.0, false),
                window("seven_day_fable", 0.0, false),
            ],
        );
        a.reset_state = Some(reset_state(false, ResetPhase::Armed));
        // Fable resets: no mark on the weekly bar (nor on the Fable bar,
        // whose id is not the limit they name).
        a.reset_kinds = vec![kind("Fable reset", &["seven_day_overage_included"], 3)];
        assert_eq!(reset_badge(&a, "seven_day"), None);
        assert_eq!(reset_badge(&a, "seven_day_fable"), None);
        assert_eq!(
            reset_badge(&a, "seven_day_overage_included"),
            Some(ResetBadge::Available)
        );
        // A weekly reset marks the weekly bars; armed once auto-reset is on.
        a.reset_kinds.push(kind("weekly reset", &["seven_day"], 1));
        assert_eq!(reset_badge(&a, "seven_day"), Some(ResetBadge::Available));
        assert_eq!(
            reset_badge(&a, "seven_day_fable"),
            Some(ResetBadge::Available)
        );
        assert_eq!(reset_badge(&a, "five_hour"), None);
        a.reset_state = Some(reset_state(true, ResetPhase::Armed));
        assert_eq!(reset_badge(&a, "seven_day"), Some(ResetBadge::Armed));
        // Not armed while waiting for usage to recover.
        a.reset_state = Some(reset_state(true, ResetPhase::Spent));
        assert_eq!(reset_badge(&a, "seven_day"), Some(ResetBadge::Available));
        // Used up: no mark.
        a.reset_kinds = vec![kind("full reset", &[], 0)];
        assert_eq!(reset_badge(&a, "seven_day"), None);
        let snap = snapshot(vec![a]);
        let reading = reading_for(&snap, &usage("anthropic:subscription", "seven_day")).unwrap();
        assert_eq!(reading.badge, None);
    }

    #[test]
    fn window_lines_say_renews_and_drop_windows_no_longer_reported() {
        let mut w = window("seven_day", 45.0, false);
        let line = window_line(&w, TrayUsageShows::Used);
        assert!(line.starts_with("Weekly 45% · renews "), "{line}");
        assert!(line.contains("on pace for 90%"), "{line}");
        w.limit_eta = Some(1_999_000_000);
        assert!(window_line(&w, TrayUsageShows::Used).contains(" · runs out ~"));
        w.stale = true;
        assert_eq!(
            window_line(&w, TrayUsageShows::Used),
            "Weekly renewed · waiting for new data"
        );

        let renewed = 2_000_000_000; // `window()`'s resets_at
        let a = account(
            "anthropic:subscription",
            AccountKind::Subscription,
            vec![
                window("seven_day", 10.0, false),
                window("seven_day_oi", 0.0, true),
            ],
        );
        let ids = |now: i64| -> Vec<String> {
            menu_windows(&a, now).iter().map(|w| w.id.clone()).collect()
        };
        // Renewed within a window length: still listed as renewed.
        assert_eq!(ids(renewed + 86_400), vec!["seven_day", "seven_day_oi"]);
        // A whole week later with no new reading: no longer reported.
        assert_eq!(ids(renewed + 604_801), vec!["seven_day"]);
    }

    #[test]
    fn reset_kind_lines_name_the_reset_and_what_holds_it_back() {
        let now = 1_000_000;
        let mut fable = kind("Fable reset", &["seven_day_overage_included"], 3);
        fable.expires_at = Some(now + 3_600);
        let (line, enabled) = reset_kind_line(&fable, false, now);
        assert!(
            line.starts_with("Use a Fable reset now · 3 left · until "),
            "{line}"
        );
        assert!(enabled);
        // Not while a reset is being used.
        assert!(!reset_kind_line(&fable, true, now).1);
        let opus = kind("Opus reset", &["seven_day_opus"], 1);
        assert_eq!(
            reset_kind_line(&opus, false, now).0,
            "Use an Opus reset now · 1 left"
        );
        let mut session = kind("5-hour reset", &["five_hour"], 1);
        session.usable_now = false;
        assert_eq!(
            reset_kind_line(&session, false, now),
            (
                "5-hour reset · usable at the limit · 1 left".to_string(),
                false
            )
        );
        let mut full = kind("full reset", &[], 2);
        full.nothing_to_clear = true;
        assert_eq!(
            reset_kind_line(&full, false, now),
            (
                "Full reset · nothing to reset yet · 2 left".to_string(),
                false
            )
        );
    }

    #[test]
    fn auto_reset_is_offered_with_a_reset_or_while_on() {
        let mut a = account(
            "openai:subscription",
            AccountKind::Subscription,
            vec![window("seven_day", 10.0, false)],
        );
        // No reset support: never.
        assert!(!shows_auto_reset(&a));
        a.reset_state = Some(reset_state(false, ResetPhase::Armed));
        assert!(!shows_auto_reset(&a), "no resets, auto off");
        a.reset_state = Some(reset_state(true, ResetPhase::Armed));
        assert!(shows_auto_reset(&a), "on: can be turned off");
        assert_eq!(auto_reset_line(&a), "Auto-reset at limit: On");
        a.reset_state = Some(reset_state(false, ResetPhase::Armed));
        a.reset_kinds = vec![kind("full reset", &[], 1)];
        assert!(shows_auto_reset(&a));
        assert_eq!(auto_reset_line(&a), "Auto-reset at limit: Off");
    }

    fn snapshot(accounts: Vec<UsageAccountView>) -> UsageSnapshot {
        UsageSnapshot {
            enabled: true,
            generated_at: 0,
            accounts,
        }
    }

    fn usage(account: &str, window: &str) -> TraySource {
        TraySource::Usage {
            account: account.into(),
            window: window.into(),
        }
    }

    #[test]
    fn readings_fill_and_number() {
        let snap = snapshot(vec![account(
            "anthropic:subscription",
            AccountKind::Subscription,
            vec![
                window("seven_day", 45.9, false),
                window("five_hour", 99.0, true),
            ],
        )]);
        let used = TrayUsageShows::Used;
        let left = TrayUsageShows::Remaining;
        let week = reading_for(&snap, &usage("anthropic:subscription", "seven_day")).unwrap();
        assert!((week.fill(used) - 0.459).abs() < 1e-6);
        assert!((week.fill(left) - 0.541).abs() < 1e-6);
        assert_eq!(week.number(used), "45%");
        assert_eq!(week.number(left), "55%");
        let five = reading_for(&snap, &usage("anthropic:subscription", "five_hour")).unwrap();
        assert_eq!(five.fill(used), 0.0);
        assert_eq!(five.fill(left), 0.0);
        assert_eq!(five.number(left), "--");
        assert!(reading_for(&snap, &usage("openai:subscription", "seven_day")).is_none());
        assert!(reading_for(&snap, &TraySource::All).is_none());
        assert!(usage_item_line("A7D", Some(&week), used)
            .starts_with("A7D  Claude Max 20x · Weekly 45%"));
        assert!(usage_item_line("A7D", Some(&week), left)
            .starts_with("A7D  Claude Max 20x · Weekly 55% left"));
        assert_eq!(usage_item_line("O7D", None, left), "O7D  no data yet");
    }

    #[test]
    fn hidden_and_disabled_have_no_reading() {
        let mut a = account(
            "anthropic:subscription",
            AccountKind::Subscription,
            vec![window("seven_day", 10.0, false)],
        );
        a.hidden = true;
        let snap = snapshot(vec![a]);
        assert!(reading_for(&snap, &usage("anthropic:subscription", "seven_day")).is_none());
        let mut off = snapshot(vec![account(
            "anthropic:subscription",
            AccountKind::Subscription,
            vec![window("seven_day", 10.0, false)],
        )]);
        off.enabled = false;
        assert!(reading_for(&off, &usage("anthropic:subscription", "seven_day")).is_none());
    }

    #[test]
    fn pending_items_are_headline_windows_of_new_subscriptions() {
        let snap = snapshot(vec![
            account(
                "anthropic:subscription",
                AccountKind::Subscription,
                vec![
                    window("five_hour", 1.0, false),
                    window("seven_day", 2.0, false),
                ],
            ),
            account(
                "github-copilot:subscription",
                AccountKind::Subscription,
                vec![window("monthly", 3.0, false)],
            ),
            account(
                "openai:api",
                AccountKind::Api,
                vec![window("seven_day", 1.0, false)],
            ),
            account("groq:subscription", AccountKind::Subscription, vec![]),
        ]);
        assert_eq!(
            pending_tray_items(&snap, &[]),
            vec![
                (
                    "anthropic:subscription".to_string(),
                    "seven_day".to_string()
                ),
                (
                    "github-copilot:subscription".to_string(),
                    "monthly".to_string()
                ),
            ]
        );
        let added = vec!["anthropic:subscription|seven_day".to_string()];
        assert_eq!(
            pending_tray_items(&snap, &added),
            vec![(
                "github-copilot:subscription".to_string(),
                "monthly".to_string()
            )]
        );
    }

    #[test]
    fn percent_rounds_down() {
        assert_eq!(format_percent(99.99), "99%");
        assert_eq!(format_percent(-1.0), "0%");
        assert_eq!(format_percent(100.0), "100%");
        // Remaining is the complement of the rounded-down used figure
        assert_eq!(format_remaining(99.99), "1%");
        assert_eq!(format_remaining(0.0), "100%");
        assert_eq!(format_remaining(45.9), "55%");
        assert_eq!(format_remaining(120.0), "0%");
    }
}
