//! Metrics collection with SQLite persistence
//!
//! Tracks usage metrics with progressive aggregation:
//! - Per-minute: Last 24 hours
//! - Per-hour: Last 7 days

//! - Per-day: Last 90 days

use chrono::{DateTime, Duration, DurationRound, Utc};
use lr_types::RecordedRequest;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::graphs::TimeRange;
use super::mcp_metrics::McpMetricsCollector;
use super::storage::{MetricRow, MetricsDatabase};
use super::traffic::{self, LiveTraffic, TrafficTimeline, LLM_GLOBAL, MCP_GLOBAL};

/// Aggregated feature statistics from the metrics database
#[derive(Debug, Clone, Default)]
pub struct FeatureStatsTotals {
    pub routellm_strong: u64,
    pub routellm_weak: u64,
    pub json_repairs: u64,
    pub compression_tokens_saved: u64,
    pub compression_cost_saved_micros: u64,
    pub context_mgmt_tokens_saved: u64,
}

/// Request metrics for recording
#[derive(Debug, Clone)]
pub struct RequestMetrics<'a> {
    pub api_key_name: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub strategy_id: &'a str,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: u64,
}

/// Time-series data point for metrics (for API compatibility)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricDataPoint {
    /// Timestamp (rounded to minute/hour/day)
    pub timestamp: DateTime<Utc>,

    /// Number of requests
    pub requests: u64,

    /// Input tokens
    pub input_tokens: u64,

    /// Output tokens
    pub output_tokens: u64,

    /// Total tokens
    pub total_tokens: u64,

    /// Cost in USD
    pub cost_usd: f64,

    /// Total latency (sum for averaging)
    pub total_latency_ms: u64,

    /// Number of successful requests
    pub successful_requests: u64,

    /// Number of failed requests
    pub failed_requests: u64,

    /// Latency samples (for percentile calculation when available)
    pub latency_samples: Vec<u64>,

    /// Stored P50 latency (from database aggregation)
    #[serde(default)]
    pub p50_latency_ms: Option<f64>,

    /// Stored P95 latency (from database aggregation)
    #[serde(default)]
    pub p95_latency_ms: Option<f64>,

    /// Stored P99 latency (from database aggregation)
    #[serde(default)]
    pub p99_latency_ms: Option<f64>,
}

impl MetricDataPoint {
    /// Get average latency in milliseconds
    pub fn avg_latency_ms(&self) -> f64 {
        if self.requests > 0 {
            self.total_latency_ms as f64 / self.requests as f64
        } else {
            0.0
        }
    }

    /// Get success rate (0.0 to 1.0)
    pub fn success_rate(&self) -> f64 {
        if self.requests > 0 {
            self.successful_requests as f64 / self.requests as f64
        } else {
            0.0
        }
    }

    /// Calculate latency percentile
    /// Uses stored percentiles when samples are not available (e.g., from database)
    pub fn latency_percentile(&self, percentile: f64) -> u64 {
        // If we have raw samples, calculate from them
        if !self.latency_samples.is_empty() {
            let mut sorted = self.latency_samples.clone();
            sorted.sort_unstable();

            let index = ((percentile / 100.0) * (sorted.len() as f64 - 1.0)) as usize;
            return sorted[index];
        }

        // Otherwise, use stored percentile values from database
        let stored_value = match percentile as u32 {
            0..=50 => self.p50_latency_ms,
            51..=95 => self.p95_latency_ms,
            _ => self.p99_latency_ms,
        };

        stored_value.unwrap_or(0.0) as u64
    }
}

impl From<MetricRow> for MetricDataPoint {
    fn from(row: MetricRow) -> Self {
        let input_tokens = row.input_tokens.unwrap_or(0);
        let output_tokens = row.output_tokens.unwrap_or(0);

        Self {
            timestamp: row.timestamp,
            requests: row.requests,
            input_tokens,
            output_tokens,
            total_tokens: input_tokens + output_tokens,
            cost_usd: row.cost_usd.unwrap_or(0.0),
            total_latency_ms: (row.avg_latency_ms * row.requests as f64) as u64,
            successful_requests: row.successful_requests,
            failed_requests: row.failed_requests,
            latency_samples: vec![], // Raw samples not stored in aggregated data
            p50_latency_ms: row.p50_latency_ms,
            p95_latency_ms: row.p95_latency_ms,
            p99_latency_ms: row.p99_latency_ms,
        }
    }
}

/// Callback invoked after metrics are recorded. Receives the recorded
/// request (client / provider / model / tokens), or `None` for token-less
/// events (feature metrics) that only mean "metrics changed".
type MetricsRecordedCallback = Box<dyn Fn(Option<&RecordedRequest>) + Send + Sync>;

/// Summed usage for one metric type over a window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageTotals {
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// Metrics collector for tracking usage with SQLite persistence
pub struct MetricsCollector {
    /// SQLite database for persistent storage
    db: Arc<MetricsDatabase>,

    /// MCP metrics collector (still in-memory for now)
    mcp_metrics: McpMetricsCollector,

    /// Recent traffic in 10-second buckets and the requests in progress,
    /// for the dashboard traffic chart.
    live: Arc<LiveTraffic>,

    /// Optional callback to notify when metrics are recorded.
    ///
    /// Receives the recorded request (client, provider, model, tokens) so
    /// real-time consumers (e.g. the tray activity graph) get their data
    /// from this single choke point instead of every request path having
    /// to remember a separate recorder call. `None` means "metrics
    /// changed, no request" (feature events).
    on_metrics_recorded: parking_lot::RwLock<Option<MetricsRecordedCallback>>,
}

impl MetricsCollector {
    /// Create a new metrics collector with database
    pub fn new(db: Arc<MetricsDatabase>) -> Self {
        let live = Arc::new(LiveTraffic::new(Utc::now().timestamp()));
        Self {
            // 24 hour retention for MCP
            mcp_metrics: McpMetricsCollector::with_traffic(24, db.clone(), live.clone()),
            db,
            live,
            on_metrics_recorded: parking_lot::RwLock::new(None),
        }
    }

    /// The dashboard traffic chart for `range`, ending now.
    pub fn traffic_timeline(&self, range: TimeRange) -> anyhow::Result<TrafficTimeline> {
        self.traffic_timeline_at(range, Utc::now().timestamp())
    }

    /// The dashboard traffic chart for `range`, ending at `now` (Unix seconds).
    pub fn traffic_timeline_at(
        &self,
        range: TimeRange,
        now: i64,
    ) -> anyhow::Result<TrafficTimeline> {
        let starts = range.traffic_bucket_starts(now);
        let bucket_secs = range.traffic_bucket_secs();
        if bucket_secs == traffic::LIVE_BUCKET_SECS {
            return Ok(self.live.timeline(&starts, now));
        }
        let first = starts.first().copied().unwrap_or(now);
        let end = starts.last().copied().unwrap_or(now) + bucket_secs;
        let llm = self.db.query_all_granularities(LLM_GLOBAL, first, end)?;
        let mcp = self.db.query_all_granularities(MCP_GLOBAL, first, end)?;
        Ok(traffic::timeline_from_rows(
            &starts,
            bucket_secs,
            &llm,
            &mcp,
        ))
    }

    /// Set callback to be called when metrics are recorded.
    ///
    /// The callback receives the recorded request, or `None` for
    /// token-less events like feature metrics.
    pub fn set_on_metrics_recorded<F>(&self, callback: F)
    where
        F: Fn(Option<&RecordedRequest>) + Send + Sync + 'static,
    {
        *self.on_metrics_recorded.write() = Some(Box::new(callback));
    }

    /// Create a new metrics collector with default retention (deprecated)
    #[deprecated(note = "Use new() with database instead")]
    pub fn with_default_retention() -> Self {
        // Create an in-memory database for backward compatibility
        let db_path = std::env::temp_dir().join(format!("metrics-{}.db", uuid::Uuid::new_v4()));
        let db = Arc::new(MetricsDatabase::new(db_path).expect("Failed to create temp database"));
        Self::new(db)
    }

    /// Record a successful request.
    ///
    /// A request that an earlier LocalRouter hop already handled (see
    /// [`lr_types::trace`]) is a pass-through and is **not** counted — it
    /// would otherwise inflate every tier once per hop.
    pub fn record_success(&self, metrics: &RequestMetrics) {
        if lr_types::is_duplicate_hop() {
            return;
        }
        self.record_success_at(metrics, Utc::now());
    }

    /// Record a request that failed after it had used tokens: a stream that
    /// broke off, or an answer the guardrails withheld. It counts as failed,
    /// and its tokens and cost count against the limits like any other's.
    pub fn record_failure_with_usage(&self, metrics: &RequestMetrics) {
        if lr_types::is_duplicate_hop() {
            return;
        }
        self.record_usage_at(metrics, false, Utc::now());
    }

    /// Record a successful request at a specific timestamp (for testing)
    pub fn record_success_at(&self, metrics: &RequestMetrics, timestamp: DateTime<Utc>) {
        self.record_usage_at(metrics, true, timestamp);
    }

    fn record_usage_at(&self, metrics: &RequestMetrics, success: bool, timestamp: DateTime<Utc>) {
        let minute_timestamp = timestamp
            .duration_trunc(chrono::Duration::minutes(1))
            .unwrap();

        // Write to all five tiers using atomic upsert
        let metric_types = vec![
            LLM_GLOBAL.to_string(),
            format!("llm_key:{}", metrics.api_key_name),
            format!("llm_provider:{}", metrics.provider),
            format!("llm_model:{}", metrics.model),
            format!("llm_strategy:{}", metrics.strategy_id),
        ];

        for metric_type in metric_types {
            let _ = self.db.atomic_record_usage(
                &metric_type,
                minute_timestamp,
                success,
                metrics.latency_ms,
                metrics.input_tokens,
                metrics.output_tokens,
                metrics.cost_usd,
            );
        }
        self.live
            .record_llm(timestamp.timestamp(), success, metrics.cost_usd);

        // Notify callback that metrics were recorded, passing the request's
        // dimensions and token count so real-time consumers (tray graph)
        // stay in sync with the metrics store no matter which path recorded
        // the request.
        if let Some(ref callback) = *self.on_metrics_recorded.read() {
            callback(Some(&RecordedRequest {
                client_id: metrics.api_key_name.to_string(),
                provider: metrics.provider.to_string(),
                model: metrics.model.to_string(),
                tokens: metrics.input_tokens + metrics.output_tokens,
                cost_micro_usd: RecordedRequest::micro_usd(metrics.cost_usd),
            }));
        }
    }

    /// Record a failed request.
    ///
    /// Not counted: a duplicate hop (its first hop counts it) and a request
    /// LocalRouter refused itself before any provider call
    /// ([`lr_types::refused_locally`]: rate limit, firewall denial,
    /// validation). A refusal is no request against any limit; counting it
    /// would keep a client retrying at its limit locked out for good. The
    /// monitor and access log still show it.
    pub fn record_failure(
        &self,
        api_key_name: &str,
        provider: &str,
        model: &str,
        strategy_id: &str,
        latency_ms: u64,
    ) {
        if lr_types::is_duplicate_hop() || lr_types::refused_locally() {
            return;
        }
        self.record_failure_at(
            api_key_name,
            provider,
            model,
            strategy_id,
            latency_ms,
            Utc::now(),
        );
    }

    /// Record a failed request at a specific timestamp (for testing)
    pub fn record_failure_at(
        &self,
        api_key_name: &str,
        provider: &str,
        model: &str,
        strategy_id: &str,
        latency_ms: u64,
        timestamp: DateTime<Utc>,
    ) {
        let minute_timestamp = timestamp
            .duration_trunc(chrono::Duration::minutes(1))
            .unwrap();

        // Write to all five tiers using atomic upsert
        let metric_types = vec![
            LLM_GLOBAL.to_string(),
            format!("llm_key:{}", api_key_name),
            format!("llm_provider:{}", provider),
            format!("llm_model:{}", model),
            format!("llm_strategy:{}", strategy_id),
        ];

        for metric_type in metric_types {
            let _ = self
                .db
                .atomic_record_failure(&metric_type, minute_timestamp, latency_ms);
        }
        self.live.record_llm(timestamp.timestamp(), false, 0.0);
    }

    /// Get global metrics for a time range
    pub fn get_global_range(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<MetricDataPoint> {
        self.db
            .query_metrics("llm_global", start, end)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.into())
            .collect()
    }

    /// Get metrics for a specific API key
    pub fn get_key_range(
        &self,
        api_key_name: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<MetricDataPoint> {
        let metric_type = format!("llm_key:{}", api_key_name);
        self.db
            .query_metrics(&metric_type, start, end)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.into())
            .collect()
    }

    /// Get metrics for a specific provider
    pub fn get_provider_range(
        &self,
        provider: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<MetricDataPoint> {
        let metric_type = format!("llm_provider:{}", provider);
        self.db
            .query_metrics(&metric_type, start, end)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.into())
            .collect()
    }

    /// Get metrics for a specific model
    pub fn get_model_range(
        &self,
        model: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<MetricDataPoint> {
        let metric_type = format!("llm_model:{}", model);
        self.db
            .query_metrics(&metric_type, start, end)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.into())
            .collect()
    }

    /// Get metrics for a specific strategy
    pub fn get_strategy_range(
        &self,
        strategy_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<MetricDataPoint> {
        let metric_type = format!("llm_strategy:{}", strategy_id);
        self.db
            .query_metrics(&metric_type, start, end)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.into())
            .collect()
    }

    /// Get all API key names
    /// Requests / tokens / cost recorded for `metric_type` in the rolling
    /// window ending now, without double-counting across granularities
    /// (see [`MetricsDatabase::get_usage_for_type`]).
    pub fn get_usage_for_type(&self, metric_type: &str, window_secs: i64) -> UsageTotals {
        let end = Utc::now();
        let start = end - Duration::seconds(window_secs.max(0));
        match self.db.get_usage_for_type(metric_type, start, end) {
            Ok((requests, tokens, cost_usd)) => UsageTotals {
                requests,
                tokens,
                cost_usd,
            },
            Err(e) => {
                tracing::warn!("Failed to query usage for {}: {}", metric_type, e);
                UsageTotals::default()
            }
        }
    }

    pub fn get_api_key_names(&self) -> Vec<String> {
        self.db
            .get_metric_types()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|metric_type| {
                metric_type
                    .strip_prefix("llm_key:")
                    .map(|name| name.to_string())
            })
            .collect()
    }

    /// Get all provider names
    pub fn get_provider_names(&self) -> Vec<String> {
        self.db
            .get_metric_types()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|metric_type| {
                metric_type
                    .strip_prefix("llm_provider:")
                    .map(|name| name.to_string())
            })
            .collect()
    }

    /// Get all model names
    pub fn get_model_names(&self) -> Vec<String> {
        self.db
            .get_metric_types()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|metric_type| {
                metric_type
                    .strip_prefix("llm_model:")
                    .map(|name| name.to_string())
            })
            .collect()
    }

    /// Get recent usage for a strategy within a time window (for rate limiting)
    /// Returns (total_requests, total_tokens, total_cost)
    /// Uses SQL aggregation for performance
    pub fn get_recent_usage_for_strategy(
        &self,
        strategy_id: &str,
        window_secs: i64,
    ) -> (u64, u64, f64) {
        self.recent_usage_for_strategy_at(strategy_id, window_secs, Utc::now())
    }

    /// [`Self::get_recent_usage_for_strategy`] as of `now`.
    ///
    /// Rows are stored per minute, stamped with the minute's start, so a
    /// request made inside the window can sit in a row stamped before the
    /// window starts. The window therefore starts at the beginning of the
    /// minute that contains its start: nothing recorded inside it is missed,
    /// and at most one earlier minute is counted with it, which errs on the
    /// side of the limit.
    fn recent_usage_for_strategy_at(
        &self,
        strategy_id: &str,
        window_secs: i64,
        now: DateTime<Utc>,
    ) -> (u64, u64, f64) {
        let start = now - chrono::Duration::seconds(window_secs);
        let start = start
            .duration_trunc(chrono::Duration::minutes(1))
            .unwrap_or(start);

        let metric_type = format!("llm_strategy:{}", strategy_id);

        // Use SQL aggregation instead of Rust-side summing for performance
        self.db
            .get_aggregated_usage(&metric_type, start, now)
            .unwrap_or((0, 0, 0.0))
    }

    /// Seconds until the strategy's recorded usage in a `window_secs` window
    /// (as [`Self::get_recent_usage_for_strategy`] counts it) has fallen to
    /// what `fits(requests, tokens, cost)` accepts, assuming nothing new is
    /// recorded meanwhile.
    ///
    /// Usage only falls when a row stops counting: a row stamped `ts` drops
    /// out once the window's (minute-aligned) start has passed it, at
    /// `ts`'s minute + 60 s + `window_secs`; a roll-up that drops out gives
    /// way to the minute rows it covered that are still in the window. If
    /// even an empty window would not do, the answer is a whole window from
    /// the current minute: when usage recorded now would drop out. That is
    /// how a caller should count requests still in flight (inside `fits`):
    /// their usage is recorded when they finish and then stays for a whole
    /// window, so their room does not come back when they end. At least 1.
    pub fn strategy_retry_after(
        &self,
        strategy_id: &str,
        window_secs: i64,
        fits: impl Fn(u64, u64, f64) -> bool,
    ) -> u64 {
        self.strategy_retry_after_at(strategy_id, window_secs, Utc::now(), fits)
    }

    /// [`Self::strategy_retry_after`] as of `now`.
    pub(crate) fn strategy_retry_after_at(
        &self,
        strategy_id: &str,
        window_secs: i64,
        now: DateTime<Utc>,
        fits: impl Fn(u64, u64, f64) -> bool,
    ) -> u64 {
        let window_secs = window_secs.max(0);
        let floor_minute = |secs: i64| secs.div_euclid(60) * 60;
        let now_secs = now.timestamp();
        let first = floor_minute(now_secs - window_secs);
        let rows = DateTime::from_timestamp(first, 0)
            .and_then(|start| {
                self.db
                    .get_usage_rows(&format!("llm_strategy:{strategy_id}"), start, now)
                    .ok()
            })
            .unwrap_or_default();
        // Instants (Unix seconds) at which some row stops counting, in order.
        let mut drops: Vec<i64> = rows
            .iter()
            .map(|row| floor_minute(row.timestamp) + 60 + window_secs)
            .filter(|at| *at > now_secs)
            .collect();
        drops.sort_unstable();
        drops.dedup();
        let usage_at = |at: i64| {
            crate::storage::sum_usage_rows(&rows, floor_minute(at - window_secs), now_secs)
        };
        // Usage never grows as rows drop out (a roll-up covers at least the
        // minute rows it gives way to), so the first instant that fits is
        // found by bisection.
        let index = drops.partition_point(|at| {
            let (requests, tokens, cost) = usage_at(*at);
            !fits(requests, tokens, cost)
        });
        let at = drops
            .get(index)
            .copied()
            .unwrap_or(floor_minute(now_secs) + 60 + window_secs);
        let wait_ms = at * 1000 - now.timestamp_millis();
        (wait_ms.max(0) as u64).div_ceil(1000).max(1)
    }

    /// Calculate pre-estimate for tokens/cost based on rolling average
    /// Returns (avg_tokens_per_request, avg_cost_per_request)
    /// Uses lookback_minutes of recent history to calculate average
    /// Uses SQL aggregation for performance
    pub fn get_pre_estimate_for_strategy(
        &self,
        strategy_id: &str,
        lookback_minutes: i64,
    ) -> (f64, f64) {
        let now = Utc::now();
        let start = now - chrono::Duration::minutes(lookback_minutes);

        let metric_type = format!("llm_strategy:{}", strategy_id);

        // Use SQL aggregation instead of Rust-side summing for performance
        let (total_requests, total_tokens, total_cost) = self
            .db
            .get_aggregated_usage(&metric_type, start, now)
            .unwrap_or((0, 0, 0.0));

        if total_requests == 0 {
            // No recent data, use conservative estimates
            // 1k tokens (typical small request), $0.00 cost (assume free until proven otherwise)
            // Note: We use 0.0 for cost because:
            // 1. Many providers are free (Ollama, LMStudio, local models)
            // 2. Router checks "if avg_cost == 0.0" to skip cost limits for free models
            // 3. After first request, actual cost will be recorded and used
            return (1000.0, 0.0);
        }

        let avg_tokens = total_tokens as f64 / total_requests as f64;
        let avg_cost = total_cost / total_requests as f64;

        (avg_tokens, avg_cost)
    }

    /// Get MCP metrics collector
    pub fn mcp(&self) -> &McpMetricsCollector {
        &self.mcp_metrics
    }

    /// Record a feature event (RouteLLM classification, JSON repair, compression, context mgmt).
    ///
    /// Uses the existing metrics table with feature-specific metric types.
    /// - `feature_type`: e.g. "feature_routellm_strong", "feature_json_repair"
    /// - `tokens_value`: tokens saved (stored as input_tokens), 0 if not applicable
    /// - `cost_value`: cost saved in USD (stored as cost_usd), 0.0 if not applicable
    pub fn record_feature_event(&self, feature_type: &str, tokens_value: u64, cost_value: f64) {
        if lr_types::is_duplicate_hop() {
            return;
        }
        let timestamp = Utc::now()
            .duration_trunc(chrono::Duration::minutes(1))
            .unwrap();

        let _ = self.db.atomic_record_success(
            feature_type,
            timestamp,
            0, // latency not relevant for feature events
            tokens_value,
            0, // output_tokens not used
            cost_value,
        );

        if let Some(ref callback) = *self.on_metrics_recorded.read() {
            callback(None);
        }
    }

    /// Get aggregated feature stats from the metrics database (last 90 days).
    ///
    /// Queries persisted feature metric types and returns totals.
    pub fn get_feature_totals(&self) -> FeatureStatsTotals {
        let now = Utc::now();
        let start = now - chrono::Duration::days(90);

        let (strong_count, _, _) = self
            .db
            .get_aggregated_usage("feature_routellm_strong", start, now)
            .unwrap_or_default();
        let (weak_count, _, _) = self
            .db
            .get_aggregated_usage("feature_routellm_weak", start, now)
            .unwrap_or_default();
        let (repair_count, _, _) = self
            .db
            .get_aggregated_usage("feature_json_repair", start, now)
            .unwrap_or_default();
        let (_, compression_tokens, compression_cost) = self
            .db
            .get_aggregated_usage("feature_compression", start, now)
            .unwrap_or_default();
        let (_, context_tokens, _) = self
            .db
            .get_aggregated_usage("feature_context_mgmt", start, now)
            .unwrap_or_default();

        FeatureStatsTotals {
            routellm_strong: strong_count,
            routellm_weak: weak_count,
            json_repairs: repair_count,
            compression_tokens_saved: compression_tokens,
            compression_cost_saved_micros: (compression_cost * 1_000_000.0) as u64,
            context_mgmt_tokens_saved: context_tokens,
        }
    }

    /// Get database reference for aggregation task
    pub fn db(&self) -> Arc<MetricsDatabase> {
        self.db.clone()
    }

    /// Clean up old metrics data (called by aggregation task)
    pub fn cleanup(&self) {
        if let Err(e) = self.db.cleanup_old_data() {
            tracing::error!("Failed to cleanup metrics: {}", e);
        }

        // Clean up MCP metrics
        self.mcp_metrics.cleanup();
    }

    /// Get total number of data points in global metrics (for testing)
    pub fn global_data_point_count(&self) -> usize {
        let now = Utc::now();
        let start = now - chrono::Duration::days(90);
        self.get_global_range(start, now).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use tempfile::tempdir;

    fn create_test_collector() -> (MetricsCollector, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let db = Arc::new(MetricsDatabase::new(db_path).unwrap());
        (MetricsCollector::new(db), dir)
    }

    #[test]
    fn test_metrics_collector_record_success() {
        let (collector, _dir) = create_test_collector();

        collector.record_success(&RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 100,
            output_tokens: 200,
            cost_usd: 0.05,
            latency_ms: 1000,
            strategy_id: "default",
        });

        let now = Utc::now();
        let start = now - Duration::hours(1);
        let end = now + Duration::hours(1);

        let global_metrics = collector.get_global_range(start, end);
        assert_eq!(global_metrics.len(), 1);
        assert_eq!(global_metrics[0].requests, 1);

        let key_metrics = collector.get_key_range("key1", start, end);
        assert_eq!(key_metrics.len(), 1);
        assert_eq!(key_metrics[0].requests, 1);

        let provider_metrics = collector.get_provider_range("openai", start, end);
        assert_eq!(provider_metrics.len(), 1);
        assert_eq!(provider_metrics[0].requests, 1);

        let model_metrics = collector.get_model_range("gpt-4", start, end);
        assert_eq!(model_metrics.len(), 1);
        assert_eq!(model_metrics[0].requests, 1);
    }

    /// A request made inside a rate-limit window counts even when its minute
    /// row is stamped before the window starts.
    #[test]
    fn recent_strategy_usage_includes_the_minute_the_window_starts_in() {
        let (collector, _dir) = create_test_collector();
        let now = DateTime::parse_from_rfc3339("2026-11-23T12:00:30Z")
            .unwrap()
            .with_timezone(&Utc);
        let metrics = RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 10,
            output_tokens: 5,
            cost_usd: 0.5,
            latency_ms: 1,
            strategy_id: "limited",
        };
        // 50 s ago, in the row stamped 11:59:00.
        collector.record_success_at(&metrics, now - Duration::seconds(50));
        assert_eq!(
            collector.recent_usage_for_strategy_at("limited", 60, now),
            (1, 15, 0.5)
        );
        // Rows from before the window's first minute stay out.
        collector.record_success_at(&metrics, now - Duration::seconds(95));
        assert_eq!(
            collector.recent_usage_for_strategy_at("limited", 60, now).0,
            1
        );
    }

    fn strategy_request(strategy_id: &str) -> RequestMetrics<'_> {
        RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 10,
            output_tokens: 5,
            cost_usd: 0.5,
            latency_ms: 1,
            strategy_id,
        }
    }

    fn at(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    /// A request limit of a minute window: room returns when the row of the
    /// minute the oldest request was recorded in leaves the window.
    #[test]
    fn strategy_retry_after_waits_for_the_oldest_minute_to_leave_the_window() {
        let (collector, _dir) = create_test_collector();
        let now = at("2026-11-23T12:00:30Z");
        let metrics = strategy_request("limited");
        // Two requests in the row stamped 11:59:00, one in 12:00:00.
        collector.record_success_at(&metrics, now - Duration::seconds(50));
        collector.record_success_at(&metrics, now - Duration::seconds(40));
        collector.record_success_at(&metrics, now - Duration::seconds(20));
        assert_eq!(
            collector.recent_usage_for_strategy_at("limited", 60, now).0,
            3
        );
        // Limit 3: the next request fits once at most 2 are recorded. The
        // 11:59 row stops counting when the window starts at 12:00:00, at
        // 12:01:00.
        let fits = |limit: u64| move |requests: u64, _: u64, _: f64| requests < limit;
        assert_eq!(
            collector.strategy_retry_after_at("limited", 60, now, fits(3)),
            30
        );
        // Limit 1: the 12:00 row must go too, at 12:02:00.
        assert_eq!(
            collector.strategy_retry_after_at("limited", 60, now, fits(1)),
            90
        );
        // Usage that cannot fit even in an empty window (in-flight requests
        // above the limit): a whole window from the current minute.
        assert_eq!(
            collector.strategy_retry_after_at("limited", 60, now, |_, _, _| false),
            90
        );
        // Sub-second rounding is up, never to zero.
        let late = at("2026-11-23T12:00:59.600Z");
        assert_eq!(
            collector.strategy_retry_after_at("limited", 60, late, fits(3)),
            1
        );
    }

    /// A daily window: the answer is hours away, when enough of yesterday's
    /// usage leaves it; in-flight usage counted in `fits` pushes it further.
    #[test]
    fn strategy_retry_after_of_a_daily_window() {
        let (collector, _dir) = create_test_collector();
        let now = at("2026-11-23T12:00:30Z");
        let metrics = strategy_request("daily");
        collector.record_success_at(&metrics, at("2026-11-22T13:00:10Z"));
        collector.record_success_at(&metrics, at("2026-11-22T18:30:00Z"));
        collector.record_success_at(&metrics, at("2026-11-23T11:00:00Z"));
        // Outside the window: never counted, never waited for.
        collector.record_success_at(&metrics, at("2026-11-22T11:00:00Z"));
        assert_eq!(
            collector
                .recent_usage_for_strategy_at("daily", 86_400, now)
                .0,
            3
        );
        let day = 86_400;
        // Limit 3/day: one of three must leave. The 13:00 row leaves at
        // 13:01:00 today.
        assert_eq!(
            collector.strategy_retry_after_at("daily", day, now, |r, _, _| r < 3),
            3_630
        );
        // One more request in flight: two must leave; the 18:30 row leaves
        // at 18:31:00 today.
        assert_eq!(
            collector.strategy_retry_after_at("daily", day, now, |r, _, _| r + 1 < 3),
            6 * 3_600 + 30 * 60 + 30
        );
        // Token limit (15 tokens per request): 40 tokens/day leaves room for
        // the next 15 once 25 or fewer are recorded, so two must leave.
        assert_eq!(
            collector.strategy_retry_after_at("daily", day, now, |_, t, _| t + 15 <= 40),
            6 * 3_600 + 30 * 60 + 30
        );
        // Cost limit ($0.50 per request): $1.20/day, $0.50 projected.
        assert_eq!(
            collector.strategy_retry_after_at("daily", day, now, |_, _, c| c + 0.5 <= 1.2),
            6 * 3_600 + 30 * 60 + 30
        );
        // The retry instant is consistent with the check itself: one second
        // before it the request is still refused, at it the request fits.
        let wait = collector.strategy_retry_after_at("daily", day, now, |r, _, _| r < 3);
        let then = now + Duration::seconds(wait as i64);
        assert!(collector.recent_usage_for_strategy_at("daily", day, then).0 < 3);
        let before = then - Duration::seconds(1);
        assert_eq!(
            collector
                .recent_usage_for_strategy_at("daily", day, before)
                .0,
            3
        );
    }

    /// An hourly roll-up stands for its minute rows while it is in the
    /// window; when it leaves, the minute rows it covered that are still
    /// inside count again, as the check counts them.
    #[test]
    fn strategy_retry_after_follows_rollups_out_of_the_window() {
        let (collector, _dir) = create_test_collector();
        let now = at("2026-11-23T12:00:30Z");
        let hour = at("2026-11-22T13:00:00Z");
        let metrics = strategy_request("rolled");
        collector.record_success_at(&metrics, hour);
        collector.record_success_at(&metrics, hour + Duration::minutes(30));
        collector.db.aggregate_to_hourly(hour).unwrap();
        let day = 86_400;
        assert_eq!(
            collector.recent_usage_for_strategy_at("rolled", day, now).0,
            2
        );
        // At most one recorded: when the hourly row leaves (13:01:00), the
        // 13:30 minute row is back on its own.
        assert_eq!(
            collector.strategy_retry_after_at("rolled", day, now, |r, _, _| r < 2),
            3_630
        );
        let then = at("2026-11-23T13:01:00Z");
        assert_eq!(
            collector
                .recent_usage_for_strategy_at("rolled", day, then)
                .0,
            1
        );
        // None recorded: the 13:30 row leaves at 13:31:00.
        assert_eq!(
            collector.strategy_retry_after_at("rolled", day, now, |r, _, _| r < 1),
            5_430
        );
    }

    /// A duplicate hop (a request an earlier LocalRouter hop already
    /// handled) must not be counted in any tier, or every hop would inflate
    /// the dashboards. Detection is ambient, via the request trace in scope.
    #[tokio::test]
    async fn test_duplicate_hop_is_not_recorded() {
        let (collector, _dir) = create_test_collector();
        let metrics = RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 100,
            output_tokens: 200,
            cost_usd: 0.05,
            latency_ms: 1000,
            strategy_id: "default",
        };
        let dup = lr_types::RequestTrace::parse("abc;hop=2").unwrap();
        let first = lr_types::RequestTrace::parse("abc;hop=1").unwrap();

        lr_types::with_outbound_trace(Some(dup), async {
            collector.record_success(&metrics);
            collector.record_failure("key1", "openai", "gpt-4", "default", 5);
            collector.record_feature_event("feature_json_repair", 1, 0.0);
        })
        .await;
        assert_eq!(collector.global_data_point_count(), 0);
        assert_eq!(collector.get_feature_totals().json_repairs, 0);

        // The first hop (and an untraced request) still count.
        lr_types::with_outbound_trace(Some(first), async {
            collector.record_success(&metrics);
        })
        .await;
        collector.record_success(&metrics);
        let now = Utc::now();
        let global = collector.get_global_range(now - Duration::hours(1), now + Duration::hours(1));
        assert_eq!(global.iter().map(|m| m.requests).sum::<u64>(), 2);
    }

    /// A request that failed after using tokens is a failed request whose
    /// tokens and cost still count against the strategy's limits.
    #[test]
    fn failures_with_usage_count_as_failed_and_against_the_limits() {
        let (collector, _dir) = create_test_collector();
        collector.record_failure_with_usage(&RequestMetrics {
            api_key_name: "key",
            provider: "openai",
            model: "gpt-4",
            strategy_id: "limited",
            input_tokens: 100,
            output_tokens: 20,
            cost_usd: 0.5,
            latency_ms: 10,
        });
        assert_eq!(
            collector.get_recent_usage_for_strategy("limited", 60),
            (1, 120, 0.5)
        );
        let now = Utc::now();
        let points = collector.get_global_range(now - chrono::Duration::minutes(2), now);
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].failed_requests, 1);
        assert_eq!(points[0].successful_requests, 0);
    }

    /// A request LocalRouter refused itself (no provider call in its probe)
    /// is no request against the strategy's limit; one that reached a
    /// provider and failed is. Without a probe every failure counts.
    #[tokio::test]
    async fn local_refusals_are_not_recorded_as_failed_requests() {
        let (collector, _dir) = create_test_collector();
        let strategy_requests =
            |collector: &MetricsCollector| collector.get_recent_usage_for_strategy("limited", 60).0;
        for _ in 0..5 {
            lr_types::with_upstream_probe(async {
                collector.record_failure("key1", "unknown", "unknown", "limited", 1);
            })
            .await;
        }
        assert_eq!(strategy_requests(&collector), 0);
        assert_eq!(collector.global_data_point_count(), 0);

        lr_types::with_upstream_probe(async {
            lr_types::mark_upstream_dispatch();
            collector.record_failure("key1", "openai", "gpt-4", "limited", 1);
        })
        .await;
        collector.record_failure("key1", "openai", "gpt-4", "limited", 1);
        assert_eq!(strategy_requests(&collector), 2);
    }

    /// The on_metrics_recorded callback is the single choke point feeding the
    /// tray activity graph — every recorded request must report its token
    /// count through it, regardless of which path (server route, HTTPS
    /// inspection proxy) recorded the metrics.
    #[test]
    fn test_on_metrics_recorded_receives_token_count() {
        let (collector, _dir) = create_test_collector();

        let received = Arc::new(parking_lot::Mutex::new(
            Vec::<Option<RecordedRequest>>::new(),
        ));
        let received_clone = received.clone();
        collector.set_on_metrics_recorded(move |req| {
            received_clone.lock().push(req.cloned());
        });

        collector.record_success(&RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 100,
            output_tokens: 200,
            cost_usd: 0.05,
            latency_ms: 1000,
            strategy_id: "default",
        });

        // Feature events carry no request tokens — callback fires with 0.
        collector.record_feature_event("feature_json_repair", 0, 0.0);

        assert_eq!(
            *received.lock(),
            vec![
                Some(RecordedRequest {
                    client_id: "key1".to_string(),
                    provider: "openai".to_string(),
                    model: "gpt-4".to_string(),
                    tokens: 300,
                    cost_micro_usd: 50_000,
                }),
                None
            ],
            "record_success must report dimensions + input+output tokens; feature events report None"
        );
    }

    #[test]
    fn test_metrics_collector_record_failure() {
        let (collector, _dir) = create_test_collector();

        collector.record_failure("key1", "openai", "gpt-4", "default", 500);

        let now = Utc::now();
        let start = now - Duration::hours(1);
        let end = now + Duration::hours(1);

        let global_metrics = collector.get_global_range(start, end);
        assert_eq!(global_metrics.len(), 1);
        assert_eq!(global_metrics[0].failed_requests, 1);
    }

    #[test]
    fn test_metrics_collector_get_names() {
        let (collector, _dir) = create_test_collector();

        collector.record_success(&RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 100,
            output_tokens: 200,
            cost_usd: 0.05,
            latency_ms: 1000,
            strategy_id: "default",
        });
        collector.record_success(&RequestMetrics {
            api_key_name: "key2",
            provider: "ollama",
            model: "llama3.3",
            input_tokens: 100,
            output_tokens: 200,
            cost_usd: 0.0,
            latency_ms: 1000,
            strategy_id: "default",
        });

        let key_names = collector.get_api_key_names();
        assert_eq!(key_names.len(), 2);
        assert!(key_names.contains(&"key1".to_string()));
        assert!(key_names.contains(&"key2".to_string()));

        let provider_names = collector.get_provider_names();
        assert_eq!(provider_names.len(), 2);
        assert!(provider_names.contains(&"openai".to_string()));
        assert!(provider_names.contains(&"ollama".to_string()));

        let model_names = collector.get_model_names();
        assert_eq!(model_names.len(), 2);
        assert!(model_names.contains(&"gpt-4".to_string()));
        assert!(model_names.contains(&"llama3.3".to_string()));
    }

    #[test]
    fn test_four_tier_isolation() {
        let (collector, _dir) = create_test_collector();
        let now = Utc::now();

        // Record metrics for different combinations
        collector.record_success(&RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 1000,
            output_tokens: 500,
            cost_usd: 0.05,
            latency_ms: 100,
            strategy_id: "default",
        });
        collector.record_success(&RequestMetrics {
            api_key_name: "key1",
            provider: "anthropic",
            model: "claude-3.5-sonnet",
            input_tokens: 800,
            output_tokens: 400,
            cost_usd: 0.03,
            latency_ms: 80,
            strategy_id: "default",
        });
        collector.record_success(&RequestMetrics {
            api_key_name: "key2",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 500,
            output_tokens: 250,
            cost_usd: 0.025,
            latency_ms: 90,
            strategy_id: "default",
        });

        // Verify global (all requests)
        let global =
            collector.get_global_range(now - Duration::minutes(5), now + Duration::minutes(5));
        assert_eq!(global[0].requests, 3);

        // Verify per-key isolation
        let key1 = collector.get_key_range(
            "key1",
            now - Duration::minutes(5),
            now + Duration::minutes(5),
        );
        assert_eq!(key1[0].requests, 2);

        let key2 = collector.get_key_range(
            "key2",
            now - Duration::minutes(5),
            now + Duration::minutes(5),
        );
        assert_eq!(key2[0].requests, 1);

        // Verify per-provider isolation
        let openai = collector.get_provider_range(
            "openai",
            now - Duration::minutes(5),
            now + Duration::minutes(5),
        );
        assert_eq!(openai[0].requests, 2);

        let anthropic = collector.get_provider_range(
            "anthropic",
            now - Duration::minutes(5),
            now + Duration::minutes(5),
        );
        assert_eq!(anthropic[0].requests, 1);

        // Verify per-model isolation
        let gpt4 = collector.get_model_range(
            "gpt-4",
            now - Duration::minutes(5),
            now + Duration::minutes(5),
        );
        assert_eq!(gpt4[0].requests, 2); // Both key1 and key2 used gpt-4
    }

    /// LLM and MCP requests and their failures reach the traffic chart, at 10 seconds for the last 10 minutes and from
    /// the database (surviving a restart) for longer ranges.
    #[test]
    fn test_traffic_timeline_counts_requests_and_errors() {
        let (collector, dir) = create_test_collector();
        let request = RequestMetrics {
            api_key_name: "key1",
            provider: "openai",
            model: "gpt-4",
            input_tokens: 10,
            output_tokens: 20,
            cost_usd: 0.25,
            latency_ms: 100,
            strategy_id: "default",
        };
        collector.record_success(&request);
        collector.record_failure("key1", "openai", "gpt-4", "default", 50);
        collector
            .mcp()
            .record(&crate::mcp_metrics::McpRequestMetrics {
                client_id: "c",
                server_id: "s",
                method: "tools/call",
                latency_ms: 5,
                success: false,
                error_code: Some(-1),
            });

        let live = collector.traffic_timeline(TimeRange::TenMinutes).unwrap();
        assert_eq!(live.bucket_secs, 10);
        assert_eq!(live.buckets.len(), 60);
        assert_eq!(live.totals.llm_requests, 2);
        assert_eq!(live.totals.llm_errors, 1);
        assert_eq!(live.totals.mcp_errors, 1);
        assert!((live.totals.cost_usd - 0.25).abs() < 1e-9);

        let hour = collector.traffic_timeline(TimeRange::Hour).unwrap();
        assert_eq!(hour.bucket_secs, 60);
        assert_eq!(hour.totals, live.totals);
        let errors: u64 = hour
            .buckets
            .iter()
            .filter_map(|b| b.counts)
            .map(|c| c.llm_errors + c.mcp_errors)
            .sum();
        assert_eq!(errors, 2);

        // A new collector on the same database (an app restart) keeps the
        // longer ranges; the 10-second history starts over.
        let db = Arc::new(MetricsDatabase::new(dir.path().join("test.db")).unwrap());
        let restarted = MetricsCollector::new(db);
        let day = restarted.traffic_timeline(TimeRange::Day).unwrap();
        assert_eq!(day.totals.llm_requests, 2);
        assert_eq!(day.totals.mcp_requests, 1);
        let live = restarted.traffic_timeline(TimeRange::TenMinutes).unwrap();
        assert_eq!(live.totals.llm_requests, 0);
    }
}
