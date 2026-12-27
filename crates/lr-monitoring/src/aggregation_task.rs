//! Background task that keeps the recorded metrics compact: finished hours
//! and days are rolled up, and rows past their retention are deleted.

use chrono::{DateTime, NaiveDate, Utc};
use std::sync::Arc;
use tokio::time::{interval, Duration, MissedTickBehavior};

use super::metrics::MetricsCollector;

/// How often the task looks for work.
const INTERVAL: Duration = Duration::from_secs(600);

/// Background task for aggregating metrics
pub struct AggregationTask {
    collector: Arc<MetricsCollector>,
    /// The UTC day old rows were last deleted on.
    last_cleanup: Option<NaiveDate>,
}

impl AggregationTask {
    /// Create a new aggregation task
    pub fn new(collector: Arc<MetricsCollector>) -> Self {
        Self {
            collector,
            last_cleanup: None,
        }
    }

    /// Run the aggregation task loop
    pub async fn run(mut self) {
        tracing::info!("Starting metrics aggregation task");

        let mut timer = interval(INTERVAL);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            timer.tick().await;
            // Catching up after a long time, and deleting what that leaves
            // behind, can take a while.
            let pass = tokio::task::spawn_blocking(move || {
                self.run_once(Utc::now());
                self
            });
            match pass.await {
                Ok(task) => self = task,
                Err(e) => {
                    tracing::error!("Metrics aggregation stopped: {}", e);
                    return;
                }
            }
        }
    }

    /// Roll up everything that finished before `now`, however long ago: the
    /// machine may have slept, or the app been closed, when it did. Old rows
    /// are deleted only after that, once per UTC day.
    fn run_once(&mut self, now: DateTime<Utc>) {
        self.collector.mcp().cleanup(now);

        let db = self.collector.db();
        match db.roll_up_finished(now) {
            Ok(0) => {}
            Ok(rows) => tracing::info!("Rolled up metrics into {} rows", rows),
            Err(e) => {
                tracing::error!("Failed to roll up metrics: {}", e);
                return;
            }
        }

        let today = now.date_naive();
        if self.last_cleanup == Some(today) {
            return;
        }
        match db.cleanup_old_data_at(now) {
            Ok(()) => self.last_cleanup = Some(today),
            Err(e) => tracing::error!("Failed to delete old metrics: {}", e),
        }
    }
}

/// Spawn the aggregation task in the background
pub fn spawn_aggregation_task(collector: Arc<MetricsCollector>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(AggregationTask::new(collector).run())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_metrics::McpRequestMetrics;
    use crate::metrics::RequestMetrics;
    use crate::storage::{Granularity, MetricsDatabase};
    use crate::traffic::LLM_GLOBAL;

    fn at(time: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(time)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn task() -> (AggregationTask, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = MetricsDatabase::new(dir.path().join("metrics.db")).unwrap();
        (
            AggregationTask::new(Arc::new(MetricsCollector::new(Arc::new(db)))),
            dir,
        )
    }

    fn record(task: &AggregationTask, time: &str) {
        task.collector.record_success_at(
            &RequestMetrics {
                api_key_name: "client",
                provider: "p",
                model: "m",
                strategy_id: "s",
                input_tokens: 10,
                output_tokens: 5,
                cost_usd: 0.5,
                latency_ms: 1,
            },
            at(time),
        );
    }

    /// (start, requests) of the rows of a granularity.
    fn rows(task: &AggregationTask, granularity: Granularity) -> Vec<(DateTime<Utc>, u64)> {
        task.collector
            .db()
            .query_all_granularities(LLM_GLOBAL, 0, i64::MAX)
            .unwrap()
            .into_iter()
            .filter(|row| row.granularity == granularity)
            .map(|row| (row.timestamp, row.requests))
            .collect()
    }

    /// Hours that passed while the machine slept or the app was closed are
    /// rolled up at the next pass, whatever time it is, before the minute
    /// rows they are made of are deleted.
    #[test]
    fn one_pass_catches_up_on_every_missed_hour_and_day() {
        let (mut task, _dir) = task();
        for time in [
            "2026-11-18T09:10:00Z",
            "2026-11-18T09:50:00Z",
            "2026-11-19T23:30:00Z",
            "2026-11-21T10:05:00Z",
            "2026-11-21T14:19:00Z",
        ] {
            record(&task, time);
        }
        let now = at("2026-11-21T14:20:00Z");
        let total = |task: &AggregationTask| {
            task.collector
                .db()
                .get_usage_for_type(LLM_GLOBAL, at("2026-11-01T00:00:00Z"), now)
                .unwrap()
        };
        let before = total(&task);

        task.run_once(now);
        assert_eq!(
            rows(&task, Granularity::Hour),
            [
                (at("2026-11-18T09:00:00Z"), 2),
                (at("2026-11-19T23:00:00Z"), 1),
                (at("2026-11-21T10:00:00Z"), 1),
            ]
        );
        assert_eq!(
            rows(&task, Granularity::Day),
            [
                (at("2026-11-18T00:00:00Z"), 2),
                (at("2026-11-19T00:00:00Z"), 1),
            ]
        );
        assert_eq!(
            rows(&task, Granularity::Minute),
            [
                (at("2026-11-21T10:05:00Z"), 1),
                (at("2026-11-21T14:19:00Z"), 1),
            ],
            "minute rows are deleted after 24 hours"
        );
        assert_eq!(total(&task), before);

        // Another pass, in this run of the app or the next, changes nothing.
        task.run_once(now);
        AggregationTask::new(task.collector.clone()).run_once(now);
        assert_eq!(rows(&task, Granularity::Hour).len(), 3);
        assert_eq!(rows(&task, Granularity::Day).len(), 2);
        assert_eq!(total(&task), before);
    }

    /// The cleanup runs once per UTC day, at any hour.
    #[test]
    fn old_rows_are_deleted_once_per_day() {
        let (mut task, _dir) = task();
        task.run_once(at("2026-11-21T14:20:00Z"));
        record(&task, "2026-11-20T10:00:00Z");
        task.run_once(at("2026-11-21T14:30:00Z"));
        assert_eq!(rows(&task, Granularity::Minute).len(), 1);
        task.run_once(at("2026-11-22T09:00:00Z"));
        assert!(rows(&task, Granularity::Minute).is_empty());
        assert_eq!(rows(&task, Granularity::Hour).len(), 1);
    }

    /// The in-memory MCP metrics are kept for a day, on every pass.
    #[test]
    fn old_mcp_metrics_are_dropped() {
        let (mut task, _dir) = task();
        let now = at("2026-11-21T14:20:00Z");
        let old = now - chrono::Duration::hours(25);
        let call = |client_id, server_id| McpRequestMetrics {
            client_id,
            server_id,
            method: "tools/call",
            latency_ms: 1,
            success: true,
            error_code: None,
        };
        let mcp = task.collector.mcp();
        mcp.record_at(&call("client", "server"), old);
        mcp.record_at(&call("deleted", "deleted"), old);
        mcp.record_at(&call("client", "server"), now);
        task.last_cleanup = Some(now.date_naive());

        task.run_once(now);
        let mcp = task.collector.mcp();
        for points in [
            mcp.get_global_range(old, now),
            mcp.get_client_range("client", old, now),
            mcp.get_server_range("server", old, now),
        ] {
            assert_eq!(points.len(), 1);
            assert_eq!(points[0].timestamp, now);
        }
        assert!(mcp.get_client_range("deleted", old, now).is_empty());
    }
}
