//! A strategy's rate limits: whether one more request fits, and when one
//! will if it does not. Shared by the router and the app's proxies, so a
//! strategy is limited (and its `Retry-After` computed) the same way
//! whichever way a client reaches it.
//!
//! A strategy's completed usage is its `llm_strategy:<id>` metrics rows; the
//! requests it has admitted but not finished are held as in-flight
//! reservations ([`crate::rate_limit::RateLimiterManager::strategy_in_flight`]).
//! A new request is projected at one request plus the strategy's average
//! tokens and cost. Nothing is known about how its tokens divide into input
//! and output, so those two limits refuse once the recorded usage has
//! reached them.

use lr_config::{RateLimitTimeWindow, RateLimitType, Strategy};
use lr_monitoring::metrics::MetricsCollector;
use lr_monitoring::storage::UsageSums;
use lr_types::AppError;

use crate::rate_limit::ReservedUsage;

/// Whether one more request fits a limit, given the usage recorded in its
/// window.
type Fits = dyn Fn(&UsageSums) -> bool;

/// A strategy limit that refused a request.
#[derive(Debug, Clone, PartialEq)]
pub struct StrategyLimitDenial {
    /// What is limited: `requests`, `tokens`, `input tokens`,
    /// `output tokens` or `cost`.
    pub limit: &'static str,
    pub window: RateLimitTimeWindow,
    /// When the request would fit, as far as recorded usage leaving the
    /// window decides it (see [`MetricsCollector::strategy_retry_after`]):
    /// requests still in flight are counted as usage recorded now. At
    /// least 1.
    pub retry_after_secs: u64,
}

impl StrategyLimitDenial {
    /// `minute`, `hour` or `day`.
    pub fn window_name(&self) -> &'static str {
        match self.window {
            RateLimitTimeWindow::Minute => "minute",
            RateLimitTimeWindow::Hour => "hour",
            RateLimitTimeWindow::Day => "day",
        }
    }

    /// The router's error for this refusal (a 429 with `Retry-After`).
    pub fn into_error(self) -> AppError {
        AppError::StrategyRateLimited {
            limit: self.limit.to_owned(),
            window: self.window_name().to_owned(),
            retry_after_secs: self.retry_after_secs,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Checks made on this thread, each of which queries the metrics.
    pub(crate) static CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether one more request fits every enabled limit of `strategy`, given
/// recorded metrics, the requests in flight, and the averages a new request
/// is projected at. A refusal names the limit that frees last: the request
/// fits only once every limit has room.
pub fn check(
    metrics: &MetricsCollector,
    strategy: &Strategy,
    avg_tokens: f64,
    avg_cost: f64,
    in_flight: &ReservedUsage,
) -> Result<(), StrategyLimitDenial> {
    #[cfg(test)]
    CHECKS.with(|checks| checks.set(checks.get() + 1));
    let in_flight_requests = in_flight.requests as f64;
    let in_flight_tokens = in_flight
        .input_tokens
        .saturating_add(in_flight.output_tokens) as f64;
    let in_flight_cost = in_flight.cost_usd.unwrap_or(0.0);
    let mut denial: Option<StrategyLimitDenial> = None;
    for limit in &strategy.rate_limits {
        if !limit.enabled {
            continue;
        }
        let max = limit.value;
        let (label, fits): (&'static str, Box<Fits>) = match limit.limit_type {
            RateLimitType::Requests => (
                "requests",
                Box::new(move |used| used.requests as f64 + in_flight_requests + 1.0 <= max),
            ),
            RateLimitType::TotalTokens => (
                "tokens",
                Box::new(move |used| used.tokens() as f64 + in_flight_tokens + avg_tokens <= max),
            ),
            RateLimitType::InputTokens => (
                "input tokens",
                Box::new(move |used| (used.input_tokens as f64) < max),
            ),
            RateLimitType::OutputTokens => (
                "output tokens",
                Box::new(move |used| (used.output_tokens as f64) < max),
            ),
            // Free models add nothing, so they never fill a cost limit; once
            // paid ones have, it holds for every request of the strategy.
            RateLimitType::Cost => (
                "cost",
                Box::new(move |used| used.cost_usd + in_flight_cost + avg_cost <= max),
            ),
        };
        let window_secs = limit.time_window.to_seconds();
        let used = metrics.strategy_usage(&strategy.id, window_secs);
        if fits(&used) {
            continue;
        }
        tracing::warn!(
            "Strategy rate limit reached: {label} per {:?} (recorded: {used:?}, limit: {max:.2})",
            limit.time_window,
        );
        let retry_after_secs = metrics.strategy_retry_after(&strategy.id, window_secs, &fits);
        if denial
            .as_ref()
            .is_none_or(|d| retry_after_secs > d.retry_after_secs)
        {
            denial = Some(StrategyLimitDenial {
                limit: label,
                window: limit.time_window,
                retry_after_secs,
            });
        }
    }
    denial.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_monitoring::metrics::RequestMetrics;
    use std::sync::Arc;

    fn collector(dir: &std::path::Path) -> MetricsCollector {
        MetricsCollector::new(Arc::new(
            lr_monitoring::storage::MetricsDatabase::new(dir.join("metrics.db")).unwrap(),
        ))
    }

    fn strategy(limits: &[(RateLimitType, f64, RateLimitTimeWindow)]) -> Strategy {
        let mut strategy = Strategy::new("limited".into());
        strategy.rate_limits = limits
            .iter()
            .map(
                |(limit_type, value, time_window)| lr_config::StrategyRateLimit {
                    limit_type: *limit_type,
                    value: *value,
                    time_window: *time_window,
                    enabled: true,
                },
            )
            .collect();
        strategy
    }

    fn record(metrics: &MetricsCollector, strategy: &Strategy, ago_secs: i64) {
        record_usage(metrics, strategy, ago_secs, (100, 0), 0.0);
    }

    /// Record a request that used `tokens` (input, output) and cost `cost`.
    fn record_usage(
        metrics: &MetricsCollector,
        strategy: &Strategy,
        ago_secs: i64,
        tokens: (u64, u64),
        cost_usd: f64,
    ) {
        metrics.record_success_at(
            &RequestMetrics {
                api_key_name: "client",
                provider: "p",
                model: "m",
                strategy_id: &strategy.id,
                input_tokens: tokens.0,
                output_tokens: tokens.1,
                cost_usd,
                latency_ms: 1,
            },
            chrono::Utc::now() - chrono::Duration::seconds(ago_secs),
        );
    }

    #[test]
    fn a_request_within_every_limit_fits() {
        let dir = tempfile::tempdir().unwrap();
        let metrics = collector(dir.path());
        let strategy = strategy(&[(RateLimitType::Requests, 2.0, RateLimitTimeWindow::Day)]);
        record(&metrics, &strategy, 10);
        assert_eq!(
            check(&metrics, &strategy, 100.0, 0.0, &ReservedUsage::default()),
            Ok(())
        );
        // An in-flight request takes the last place.
        let in_flight = ReservedUsage {
            requests: 1,
            ..Default::default()
        };
        assert!(check(&metrics, &strategy, 100.0, 0.0, &in_flight).is_err());
    }

    /// A daily request limit filled a few hours ago answers with hours,
    /// not a fixed minute; the limit that frees last decides.
    #[test]
    fn a_daily_limit_answers_when_its_oldest_request_leaves_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let metrics = collector(dir.path());
        let strategy = strategy(&[
            (RateLimitType::Requests, 2.0, RateLimitTimeWindow::Day),
            (RateLimitType::Requests, 5.0, RateLimitTimeWindow::Minute),
        ]);
        record(&metrics, &strategy, 3 * 3_600);
        record(&metrics, &strategy, 2 * 3_600);
        let denial = check(&metrics, &strategy, 100.0, 0.0, &ReservedUsage::default())
            .expect_err("the daily limit is full");
        assert_eq!(denial.limit, "requests");
        assert_eq!(denial.window, RateLimitTimeWindow::Day);
        // The older request leaves the window 21 hours from now (to the
        // minute it was recorded in, plus that minute).
        let expected = 21 * 3_600;
        assert!(
            (expected - 60..=expected + 60).contains(&(denial.retry_after_secs as i64)),
            "{}",
            denial.retry_after_secs
        );
        assert!(matches!(
            denial.clone().into_error(),
            AppError::StrategyRateLimited { ref limit, ref window, retry_after_secs }
                if limit == "requests" && window == "day" && retry_after_secs == denial.retry_after_secs
        ));
    }

    /// Requests in flight become recorded usage that stays a whole window:
    /// when they alone fill a limit, the answer is a whole window.
    #[test]
    fn in_flight_requests_free_a_whole_window_from_now() {
        let dir = tempfile::tempdir().unwrap();
        let metrics = collector(dir.path());
        let strategy = strategy(&[(RateLimitType::Requests, 1.0, RateLimitTimeWindow::Hour)]);
        let in_flight = ReservedUsage {
            requests: 1,
            ..Default::default()
        };
        let denial = check(&metrics, &strategy, 100.0, 0.0, &in_flight).unwrap_err();
        assert!(
            (3_600..=3_660).contains(&denial.retry_after_secs),
            "{}",
            denial.retry_after_secs
        );
    }

    #[test]
    fn token_limits_project_the_average_and_free_cost_is_not_limited() {
        let dir = tempfile::tempdir().unwrap();
        let metrics = collector(dir.path());
        let strategy = strategy(&[
            (
                RateLimitType::TotalTokens,
                250.0,
                RateLimitTimeWindow::Minute,
            ),
            (RateLimitType::Cost, 0.0, RateLimitTimeWindow::Minute),
        ]);
        record(&metrics, &strategy, 0);
        // 100 recorded + 100 projected fits; 200 projected does not.
        assert_eq!(
            check(&metrics, &strategy, 100.0, 0.0, &ReservedUsage::default()),
            Ok(())
        );
        let denial = check(&metrics, &strategy, 200.0, 0.0, &ReservedUsage::default()).unwrap_err();
        assert_eq!(denial.limit, "tokens");
        assert!((1..=120).contains(&denial.retry_after_secs));
        // A disabled limit never refuses.
        let mut disabled = strategy.clone();
        disabled.rate_limits[0].enabled = false;
        assert_eq!(
            check(&metrics, &disabled, 200.0, 0.0, &ReservedUsage::default()),
            Ok(())
        );
    }

    /// A cost limit that is spent holds, however long ago the last paid
    /// request was: the average cost of recent requests is then 0.
    #[test]
    fn a_spent_cost_limit_holds_when_recent_requests_cost_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let metrics = collector(dir.path());
        let strategy = strategy(&[(RateLimitType::Cost, 5.0, RateLimitTimeWindow::Day)]);
        let check_now = || {
            let (tokens, cost) = metrics.get_pre_estimate_for_strategy(&strategy.id, 10);
            assert_eq!(cost, 0.0);
            check(&metrics, &strategy, tokens, cost, &ReservedUsage::default())
        };
        assert_eq!(check_now(), Ok(()), "nothing is spent yet");

        record_usage(&metrics, &strategy, 11 * 60, (100, 0), 6.0);
        let denial = check_now().expect_err("$6 of $5 are spent");
        assert_eq!(denial.limit, "cost");
        let expected = 24 * 3_600 - 11 * 60;
        assert!(
            (expected - 60..=expected + 60).contains(&(denial.retry_after_secs as i64)),
            "{}",
            denial.retry_after_secs
        );

        // Nor does a free request in between open it again.
        record_usage(&metrics, &strategy, 60, (100, 0), 0.0);
        assert_eq!(check_now().unwrap_err().limit, "cost");
    }

    #[test]
    fn input_and_output_token_limits_hold_once_reached() {
        let dir = tempfile::tempdir().unwrap();
        let metrics = collector(dir.path());
        for (tokens, full, open, label) in [
            (
                (0, 100),
                RateLimitType::OutputTokens,
                RateLimitType::InputTokens,
                "output tokens",
            ),
            (
                (100, 0),
                RateLimitType::InputTokens,
                RateLimitType::OutputTokens,
                "input tokens",
            ),
        ] {
            let limited =
                |limit_type, value| strategy(&[(limit_type, value, RateLimitTimeWindow::Day)]);
            let mut strategy = limited(full, 100.0);
            record_usage(&metrics, &strategy, 60, tokens, 0.0);
            let check_now = |strategy: &Strategy| {
                check(&metrics, strategy, 1000.0, 0.0, &ReservedUsage::default())
            };
            let denial = check_now(&strategy).unwrap_err();
            assert_eq!(denial.limit, label);
            assert!(denial.retry_after_secs > 23 * 3_600);

            strategy.rate_limits = limited(full, 101.0).rate_limits;
            assert_eq!(check_now(&strategy), Ok(()), "room is left");
            strategy.rate_limits = limited(open, 100.0).rate_limits;
            assert_eq!(check_now(&strategy), Ok(()), "the other kind is unused");
        }
    }
}
