//! SQLite storage for time-aggregated metrics
//!
//! Implements progressive aggregation:
//! - Per-minute: Last 24 hours (1,440 points)
//! - Per-hour: Last 31 days (744 points), so a 30-day chart has sub-day detail
//! - Per-day: Last 90 days (90 points)

use anyhow::Result;
#[allow(unused_imports)]
use chrono::{DateTime, DurationRound, Utc};
use parking_lot::Mutex;
use rusqlite::{params, Connection, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{error, warn};

/// Time granularity for metrics
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    Minute,
    Hour,
    Day,
}

/// How long hourly rows are kept.
pub const HOUR_RETENTION_DAYS: i64 = 31;

impl Granularity {
    /// Seconds one row of this granularity covers.
    pub fn span_secs(&self) -> i64 {
        match self {
            Granularity::Minute => 60,
            Granularity::Hour => 3_600,
            Granularity::Day => 86_400,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Granularity::Minute => "minute",
            Granularity::Hour => "hour",
            Granularity::Day => "day",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "minute" => Some(Granularity::Minute),
            "hour" => Some(Granularity::Hour),
            "day" => Some(Granularity::Day),
            _ => None,
        }
    }
}

/// A single metric row in the database
#[derive(Debug, Clone)]
pub struct MetricRow {
    pub timestamp: DateTime<Utc>,
    pub granularity: Granularity,
    pub requests: u64,
    pub successful_requests: u64,
    pub failed_requests: u64,
    pub avg_latency_ms: f64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub method_counts: Option<String>, // JSON string for MCP method counts
    pub p50_latency_ms: Option<f64>,
    pub p95_latency_ms: Option<f64>,
    pub p99_latency_ms: Option<f64>,
}

/// Read one `metrics` row selected in table column order.
fn metric_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricRow> {
    let timestamp_i64: i64 = row.get(0)?;
    let granularity_str: String = row.get(1)?;
    let requests_i64: i64 = row.get(2)?;
    let successful_i64: i64 = row.get(3)?;
    let failed_i64: i64 = row.get(4)?;
    let input_tokens_i64: Option<i64> = row.get(6)?;
    let output_tokens_i64: Option<i64> = row.get(7)?;

    Ok(MetricRow {
        timestamp: DateTime::from_timestamp(timestamp_i64, 0).unwrap_or_else(Utc::now),
        granularity: Granularity::from_str(&granularity_str).unwrap_or(Granularity::Minute),
        requests: requests_i64 as u64,
        successful_requests: successful_i64 as u64,
        failed_requests: failed_i64 as u64,
        avg_latency_ms: row.get(5)?,
        input_tokens: input_tokens_i64.map(|v| v as u64),
        output_tokens: output_tokens_i64.map(|v| v as u64),
        cost_usd: row.get(8)?,
        method_counts: row.get(9)?,
        p50_latency_ms: row.get(10)?,
        p95_latency_ms: row.get(11)?,
        p99_latency_ms: row.get(12)?,
    })
}

/// What one metrics row adds to usage totals (see
/// [`MetricsDatabase::get_usage_rows`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsageRow {
    /// Unix seconds the row is stamped with (the start of its period).
    pub timestamp: i64,
    pub granularity: Granularity,
    pub requests: i64,
    /// Input plus output tokens.
    pub tokens: i64,
    pub cost_usd: f64,
}

/// Requests / tokens / cost of `rows` over `[start, end]` (Unix seconds),
/// counted exactly as [`MetricsDatabase::get_usage_for_type`] counts the
/// same rows: a minute row is left out when an hourly or daily roll-up
/// selected by the same window covers it, an hourly row when a daily one
/// does.
pub fn sum_usage_rows(rows: &[UsageRow], start: i64, end: i64) -> (u64, u64, f64) {
    let coarse: Vec<&UsageRow> = rows
        .iter()
        .filter(|row| {
            row.granularity != Granularity::Minute && row.timestamp >= start && row.timestamp <= end
        })
        .collect();
    let (mut requests, mut tokens, mut cost) = (0i64, 0i64, 0.0f64);
    for row in rows {
        if row.timestamp < start || row.timestamp > end {
            continue;
        }
        let suppressed = coarse.iter().any(|c| {
            c.timestamp >= start.max(row.timestamp - 86_399)
                && c.timestamp <= end.min(row.timestamp)
                && match (c.granularity, row.granularity) {
                    (Granularity::Day, Granularity::Hour | Granularity::Minute) => {
                        row.timestamp < c.timestamp + 86_400
                    }
                    (Granularity::Hour, Granularity::Minute) => row.timestamp < c.timestamp + 3_600,
                    _ => false,
                }
        });
        if !suppressed {
            requests += row.requests;
            tokens += row.tokens;
            cost += row.cost_usd;
        }
    }
    (requests.max(0) as u64, tokens.max(0) as u64, cost)
}

fn is_damaged(error: &anyhow::Error) -> bool {
    let code = error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code);
    matches!(
        code,
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
    )
}

/// Rename a database together with the files SQLite keeps next to it. Returns
/// its new name.
fn set_aside(db_path: &Path) -> std::io::Result<PathBuf> {
    let with = |path: &Path, suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let damaged = Utc::now().format(".damaged-%Y%m%d-%H%M%S").to_string();
    let kept = with(db_path, &damaged);
    std::fs::rename(db_path, &kept)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        match std::fs::rename(with(db_path, suffix), with(&kept, suffix)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(kept)
}

/// SQLite database for metrics storage
pub struct MetricsDatabase {
    conn: Arc<Mutex<Connection>>,
}

impl MetricsDatabase {
    /// Create a new metrics database
    pub fn new(db_path: PathBuf) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.initialize_schema()?;
        Ok(db)
    }

    /// [`Self::new`] for a server that starts, which it can without its
    /// statistics: a damaged file is set aside for a new one, and if the file
    /// cannot be used for another reason, the statistics of this run are kept
    /// in memory only.
    pub fn open_or_replace(db_path: PathBuf) -> Result<Self> {
        let error = match Self::new(db_path.clone()) {
            Ok(db) => return Ok(db),
            Err(e) => e,
        };
        error!("Cannot use {}: {error:#}", db_path.display());
        if is_damaged(&error) {
            let replaced = set_aside(&db_path)
                .map_err(anyhow::Error::from)
                .and_then(|kept| {
                    let db = Self::new(db_path)?;
                    warn!(
                        "Statistics start anew; the damaged file is kept as {}",
                        kept.display()
                    );
                    Ok(db)
                });
            match replaced {
                Ok(db) => return Ok(db),
                Err(e) => error!("Cannot replace the damaged statistics: {e:#}"),
            }
        }
        error!("Statistics are not saved until LocalRouter starts again");
        Self::new(":memory:".into())
    }

    /// Initialize database schema
    fn initialize_schema(&self) -> Result<()> {
        let conn = self.conn.lock();

        conn.execute(
            "CREATE TABLE IF NOT EXISTS metrics (
                metric_type TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                granularity TEXT NOT NULL,
                requests INTEGER NOT NULL,
                successful_requests INTEGER NOT NULL,
                failed_requests INTEGER NOT NULL,
                avg_latency_ms REAL NOT NULL,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cost_usd REAL,
                method_counts TEXT,
                p50_latency_ms REAL,
                p95_latency_ms REAL,
                p99_latency_ms REAL,
                PRIMARY KEY (metric_type, timestamp, granularity)
            )",
            [],
        )?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_type_time_gran
             ON metrics(metric_type, timestamp, granularity)",
            [],
        )?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_timestamp_gran
             ON metrics(timestamp, granularity)",
            [],
        )?;

        // Coverage checks must not scan all minute rows for every input row.
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_rollup_coverage
             ON metrics(metric_type, timestamp, granularity)
             WHERE granularity IN ('day', 'hour')",
            [],
        )?;

        // Version 0.0.155 stored per-minute peaks of requests in progress
        // here; the traffic chart no longer plots them.
        conn.execute("DROP TABLE IF EXISTS in_flight_peaks", [])?;

        Ok(())
    }

    /// Insert or update a metric row
    pub fn upsert_metric(&self, metric_type: &str, row: &MetricRow) -> Result<()> {
        let conn = self.conn.lock();

        conn.execute(
            "INSERT OR REPLACE INTO metrics VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                metric_type,
                row.timestamp.timestamp(),
                row.granularity.as_str(),
                row.requests as i64,
                row.successful_requests as i64,
                row.failed_requests as i64,
                row.avg_latency_ms,
                row.input_tokens.map(|v| v as i64),
                row.output_tokens.map(|v| v as i64),
                row.cost_usd,
                row.method_counts,
                row.p50_latency_ms,
                row.p95_latency_ms,
                row.p99_latency_ms,
            ],
        )?;

        Ok(())
    }

    /// Atomically increment metrics for a success event
    /// Uses SQL ON CONFLICT to avoid race conditions
    pub fn atomic_record_success(
        &self,
        metric_type: &str,
        timestamp: DateTime<Utc>,
        latency_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
        cost_usd: f64,
    ) -> Result<()> {
        let conn = self.conn.lock();

        conn.execute(
            "INSERT INTO metrics (metric_type, timestamp, granularity, requests, successful_requests,
                failed_requests, avg_latency_ms, input_tokens, output_tokens, cost_usd, method_counts,
                p50_latency_ms, p95_latency_ms, p99_latency_ms)
             VALUES (?1, ?2, 'minute', 1, 1, 0, ?3, ?4, ?5, ?6, NULL, ?3, ?3, ?3)
             ON CONFLICT(metric_type, timestamp, granularity) DO UPDATE SET
                requests = requests + 1,
                successful_requests = successful_requests + 1,
                avg_latency_ms = (avg_latency_ms * requests + ?3) / (requests + 1),
                input_tokens = COALESCE(input_tokens, 0) + ?4,
                output_tokens = COALESCE(output_tokens, 0) + ?5,
                cost_usd = COALESCE(cost_usd, 0.0) + ?6",
            params![
                metric_type,
                timestamp.timestamp(),
                latency_ms as f64,
                input_tokens as i64,
                output_tokens as i64,
                cost_usd,
            ],
        )?;

        Ok(())
    }

    /// Atomically increment metrics for a failure event
    /// Uses SQL ON CONFLICT to avoid race conditions
    pub fn atomic_record_failure(
        &self,
        metric_type: &str,
        timestamp: DateTime<Utc>,
        latency_ms: u64,
    ) -> Result<()> {
        let conn = self.conn.lock();

        conn.execute(
            "INSERT INTO metrics (metric_type, timestamp, granularity, requests, successful_requests,
                failed_requests, avg_latency_ms, input_tokens, output_tokens, cost_usd, method_counts,
                p50_latency_ms, p95_latency_ms, p99_latency_ms)
             VALUES (?1, ?2, 'minute', 1, 0, 1, ?3, NULL, NULL, NULL, NULL, ?3, ?3, ?3)
             ON CONFLICT(metric_type, timestamp, granularity) DO UPDATE SET
                requests = requests + 1,
                failed_requests = failed_requests + 1,
                avg_latency_ms = (avg_latency_ms * requests + ?3) / (requests + 1)",
            params![metric_type, timestamp.timestamp(), latency_ms as f64,],
        )?;

        Ok(())
    }

    /// Query metrics with automatic granularity selection based on time range
    pub fn query_metrics(
        &self,
        metric_type: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<MetricRow>> {
        let range_hours = (end - start).num_hours();

        // Select granularity based on time range
        let granularity = if range_hours <= 24 {
            Granularity::Minute
        } else if range_hours <= 7 * 24 {
            Granularity::Hour
        } else {
            Granularity::Day
        };

        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT timestamp, granularity, requests, successful_requests,
                    failed_requests, avg_latency_ms, input_tokens, output_tokens,
                    cost_usd, method_counts, p50_latency_ms, p95_latency_ms, p99_latency_ms
             FROM metrics
             WHERE metric_type = ?
               AND timestamp >= ?
               AND timestamp <= ?
               AND granularity = ?
             ORDER BY timestamp ASC",
        )?;

        let rows = stmt.query_map(
            params![
                metric_type,
                start.timestamp(),
                end.timestamp(),
                granularity.as_str()
            ],
            metric_row,
        )?;

        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Every row of `metric_type` with `start <= timestamp < end`, at any
    /// granularity, oldest first. Rollups overlap the rows they were built
    /// from; the caller picks one granularity per period.
    pub fn query_all_granularities(
        &self,
        metric_type: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<MetricRow>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT timestamp, granularity, requests, successful_requests,
                    failed_requests, avg_latency_ms, input_tokens, output_tokens,
                    cost_usd, method_counts, p50_latency_ms, p95_latency_ms, p99_latency_ms
             FROM metrics
             WHERE metric_type = ?1
               AND timestamp >= ?2
               AND timestamp < ?3
             ORDER BY timestamp ASC",
        )?;
        let rows = stmt.query_map(params![metric_type, start, end], metric_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Get all distinct metric types
    pub fn get_metric_types(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT DISTINCT metric_type FROM metrics")?;

        let rows = stmt.query_map([], |row| row.get(0))?;

        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }

        Ok(result)
    }

    /// Get aggregated usage for a metric type within a time window
    /// Returns (total_requests, total_tokens, total_cost)
    /// Uses SQL aggregation for performance (much faster than Rust-side summing)
    pub fn get_aggregated_usage(
        &self,
        metric_type: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<(u64, u64, f64)> {
        self.get_usage_for_type(metric_type, start, end)
    }

    /// Sum requests / tokens / cost for `metric_type` over `[start, end]`
    /// **without** double-counting across granularities.
    ///
    /// Prefer a coarse row only for the interval it actually covers. Gaps in
    /// aggregation must not hide earlier fine-grained rows, and a daily row
    /// must suppress its minute rows even when no hourly rows remain.
    /// Only coarse rows selected by the same window suppress finer rows.
    ///
    /// Returns `(requests, total_tokens, cost_usd)`.
    pub fn get_usage_for_type(
        &self,
        metric_type: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<(u64, u64, f64)> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT
               COALESCE(SUM(m.requests), 0),
               COALESCE(SUM(m.input_tokens), 0),
               COALESCE(SUM(m.output_tokens), 0),
               COALESCE(SUM(m.cost_usd), 0.0)
             FROM metrics AS m
             WHERE m.metric_type = ?1
               AND m.timestamp >= ?2 AND m.timestamp <= ?3
               AND NOT EXISTS (
                 SELECT 1 FROM metrics AS coarse
                 WHERE coarse.metric_type = m.metric_type
                   AND coarse.granularity IN ('day', 'hour')
                   AND coarse.timestamp >= MAX(?2, m.timestamp - 86399)
                   AND coarse.timestamp <= MIN(?3, m.timestamp)
                   AND (
                     (coarse.granularity = 'day' AND m.granularity IN ('hour', 'minute')
                       AND m.timestamp < coarse.timestamp + 86400)
                     OR (coarse.granularity = 'hour' AND m.granularity = 'minute'
                       AND m.timestamp < coarse.timestamp + 3600)
                   )
               )",
        )?;

        let result = stmt.query_row(
            params![metric_type, start.timestamp(), end.timestamp()],
            |row| {
                let requests: i64 = row.get(0)?;
                let input_tokens: i64 = row.get(1)?;
                let output_tokens: i64 = row.get(2)?;
                let cost: f64 = row.get(3)?;
                Ok((
                    requests.max(0) as u64,
                    (input_tokens + output_tokens).max(0) as u64,
                    cost,
                ))
            },
        )?;

        Ok(result)
    }

    /// Every row of `metric_type` stamped in `[start, end]`, at every
    /// granularity, in timestamp order: the input [`sum_usage_rows`] totals
    /// exactly as [`Self::get_usage_for_type`] does.
    pub fn get_usage_rows(
        &self,
        metric_type: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<UsageRow>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT timestamp, granularity, requests,
                    COALESCE(input_tokens, 0), COALESCE(output_tokens, 0),
                    COALESCE(cost_usd, 0.0)
             FROM metrics
             WHERE metric_type = ?1 AND timestamp >= ?2 AND timestamp <= ?3
             ORDER BY timestamp",
        )?;
        let rows = stmt
            .query_map(
                params![metric_type, start.timestamp(), end.timestamp()],
                |row| {
                    let granularity: String = row.get(1)?;
                    let requests: i64 = row.get(2)?;
                    let input: i64 = row.get(3)?;
                    let output: i64 = row.get(4)?;
                    Ok(UsageRow {
                        timestamp: row.get(0)?,
                        granularity: Granularity::from_str(&granularity)
                            .unwrap_or(Granularity::Minute),
                        requests,
                        tokens: input + output,
                        cost_usd: row.get(5)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Cleanup old data based on retention policies
    /// - Minute data: older than 24 hours
    /// - Hour data: older than [`HOUR_RETENTION_DAYS`]
    /// - Day data: older than 90 days
    pub fn cleanup_old_data(&self) -> Result<()> {
        let now = Utc::now();
        let conn = self.conn.lock();

        // Delete minute data older than 24 hours
        let minute_cutoff = now - chrono::Duration::hours(24);
        let minute_deleted = conn.execute(
            "DELETE FROM metrics WHERE granularity = 'minute' AND timestamp < ?",
            params![minute_cutoff.timestamp()],
        )?;

        // Delete hour data older than the hourly retention
        let hour_cutoff = now - chrono::Duration::days(HOUR_RETENTION_DAYS);
        let hour_deleted = conn.execute(
            "DELETE FROM metrics WHERE granularity = 'hour' AND timestamp < ?",
            params![hour_cutoff.timestamp()],
        )?;

        // Delete day data older than 90 days
        let day_cutoff = now - chrono::Duration::days(90);
        let day_deleted = conn.execute(
            "DELETE FROM metrics WHERE granularity = 'day' AND timestamp < ?",
            params![day_cutoff.timestamp()],
        )?;

        tracing::debug!(
            "Cleaned up old metrics: {} minutes, {} hours, {} days",
            minute_deleted,
            hour_deleted,
            day_deleted
        );

        // Reclaim space
        conn.execute("VACUUM", [])?;

        Ok(())
    }

    /// Aggregate minute data into hourly data
    /// Should be called hourly by the aggregation task
    pub fn aggregate_to_hourly(&self, hour_start: DateTime<Utc>) -> Result<usize> {
        let conn = self.conn.lock();

        let hour_end = hour_start + chrono::Duration::hours(1);
        let hour_timestamp = hour_start.timestamp();

        // Get all unique metric types that have minute data in this hour
        let mut stmt = conn.prepare(
            "SELECT DISTINCT metric_type FROM metrics
             WHERE granularity = 'minute'
               AND timestamp >= ?
               AND timestamp < ?",
        )?;

        let metric_types: Vec<String> = stmt
            .query_map(
                params![hour_start.timestamp(), hour_end.timestamp()],
                |row| row.get(0),
            )?
            .collect::<Result<Vec<String>, _>>()?;

        let mut aggregated_count = 0;

        for metric_type in metric_types {
            // Aggregate metrics for this type
            let aggregated = conn.execute(
                "INSERT OR REPLACE INTO metrics (metric_type, timestamp, granularity,
                    requests, successful_requests, failed_requests, avg_latency_ms,
                    input_tokens, output_tokens, cost_usd, method_counts,
                    p50_latency_ms, p95_latency_ms, p99_latency_ms)
                 SELECT
                    ? as metric_type,
                    ? as timestamp,
                    'hour' as granularity,
                    SUM(requests),
                    SUM(successful_requests),
                    SUM(failed_requests),
                    AVG(avg_latency_ms),
                    SUM(input_tokens),
                    SUM(output_tokens),
                    SUM(cost_usd),
                    NULL,
                    AVG(p50_latency_ms),
                    AVG(p95_latency_ms),
                    AVG(p99_latency_ms)
                 FROM metrics
                 WHERE metric_type = ?
                   AND granularity = 'minute'
                   AND timestamp >= ?
                   AND timestamp < ?",
                params![
                    metric_type,
                    hour_timestamp,
                    metric_type,
                    hour_start.timestamp(),
                    hour_end.timestamp()
                ],
            )?;

            if aggregated > 0 {
                aggregated_count += 1;
            }
        }

        Ok(aggregated_count)
    }

    /// Aggregate hourly data into daily data
    /// Should be called daily by the aggregation task
    pub fn aggregate_to_daily(&self, day_start: DateTime<Utc>) -> Result<usize> {
        let conn = self.conn.lock();

        let day_end = day_start + chrono::Duration::days(1);
        let day_timestamp = day_start.timestamp();

        // Get all unique metric types that have hour data in this day
        let mut stmt = conn.prepare(
            "SELECT DISTINCT metric_type FROM metrics
             WHERE granularity = 'hour'
               AND timestamp >= ?
               AND timestamp < ?",
        )?;

        let metric_types: Vec<String> = stmt
            .query_map(params![day_start.timestamp(), day_end.timestamp()], |row| {
                row.get(0)
            })?
            .collect::<Result<Vec<String>, _>>()?;

        let mut aggregated_count = 0;

        for metric_type in metric_types {
            // Aggregate metrics for this type
            let aggregated = conn.execute(
                "INSERT OR REPLACE INTO metrics (metric_type, timestamp, granularity,
                    requests, successful_requests, failed_requests, avg_latency_ms,
                    input_tokens, output_tokens, cost_usd, method_counts,
                    p50_latency_ms, p95_latency_ms, p99_latency_ms)
                 SELECT
                    ? as metric_type,
                    ? as timestamp,
                    'day' as granularity,
                    SUM(requests),
                    SUM(successful_requests),
                    SUM(failed_requests),
                    AVG(avg_latency_ms),
                    SUM(input_tokens),
                    SUM(output_tokens),
                    SUM(cost_usd),
                    NULL,
                    AVG(p50_latency_ms),
                    AVG(p95_latency_ms),
                    AVG(p99_latency_ms)
                 FROM metrics
                 WHERE metric_type = ?
                   AND granularity = 'hour'
                   AND timestamp >= ?
                   AND timestamp < ?",
                params![
                    metric_type,
                    day_timestamp,
                    metric_type,
                    day_start.timestamp(),
                    day_end.timestamp()
                ],
            )?;

            if aggregated > 0 {
                aggregated_count += 1;
            }
        }

        Ok(aggregated_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn a_damaged_database_is_set_aside() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("metrics.db");
        let garbage = [0x5a; 8192];
        std::fs::write(&path, garbage).unwrap();

        let db = MetricsDatabase::open_or_replace(path.clone()).unwrap();
        db.atomic_record_failure("llm_global", Utc::now(), 1)
            .unwrap();
        drop(db);
        // The new one is usable, and stays.
        let db = MetricsDatabase::open_or_replace(path).unwrap();
        let since = Utc::now() - chrono::Duration::hours(1);
        let rows = db.get_usage_rows("llm_global", since, Utc::now()).unwrap();
        assert_eq!(rows.len(), 1);

        let kept: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains(".damaged-"))
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap(), garbage);
    }

    #[test]
    fn statistics_stay_in_memory_when_their_file_cannot_be_opened() {
        let dir = tempdir().unwrap();
        // A folder has the name.
        let path = dir.path().join("metrics.db");
        std::fs::create_dir(&path).unwrap();
        let db = MetricsDatabase::open_or_replace(path.clone()).unwrap();
        db.atomic_record_failure("llm_global", Utc::now(), 1)
            .unwrap();
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// `sum_usage_rows` over the rows of a range totals exactly what the
    /// SQL query does, for every window start across minute rows, hourly
    /// and daily roll-ups (the strategy Retry-After replays it).
    #[test]
    fn summing_usage_rows_matches_the_usage_query() {
        let dir = tempdir().unwrap();
        let db = MetricsDatabase::new(dir.path().join("test.db")).unwrap();
        let day = DateTime::parse_from_rfc3339("2026-11-21T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let metric = "llm_strategy:s";
        // Minute rows spread over two and a half days.
        for minute in (0..3_600).step_by(37) {
            let at = day + chrono::Duration::minutes(minute);
            db.atomic_record_success(metric, at, 1, minute as u64, 1, 0.25)
                .unwrap();
        }
        // Roll up a few hours of the first day, then the first day itself
        // (whose remaining hours have no hourly rows), and an hour of the
        // second day.
        for hour in [1, 2, 5] {
            db.aggregate_to_hourly(day + chrono::Duration::hours(hour))
                .unwrap();
        }
        db.aggregate_to_daily(day).unwrap();
        db.aggregate_to_hourly(day + chrono::Duration::hours(30))
            .unwrap();

        let end = day + chrono::Duration::minutes(3_600);
        let rows = db
            .get_usage_rows(metric, day - chrono::Duration::days(1), end)
            .unwrap();
        assert!(rows.iter().any(|r| r.granularity == Granularity::Day));
        assert!(rows.iter().any(|r| r.granularity == Granularity::Hour));
        for offset in (0..3_600 * 60).step_by(1_777) {
            let start = day + chrono::Duration::seconds(offset);
            let (requests, tokens, cost) = db.get_usage_for_type(metric, start, end).unwrap();
            let (r, t, c) = sum_usage_rows(&rows, start.timestamp(), end.timestamp());
            assert_eq!((r, t), (requests, tokens), "start {start}");
            assert!((c - cost).abs() < 1e-6, "start {start}");
        }
    }

    /// `get_usage_for_type` must count each period at exactly one
    /// granularity even when minute rows and their hourly/daily rollups
    /// coexist.
    #[test]
    fn usage_for_type_does_not_double_count_rollups() {
        let dir = tempdir().unwrap();
        let db = MetricsDatabase::new(dir.path().join("test.db")).unwrap();

        let now = Utc::now();
        let hour_start =
            now.duration_trunc(chrono::Duration::hours(1)).unwrap() - chrono::Duration::hours(2);
        // Three minute rows in a past hour, then roll that hour up.
        for m in 0..3 {
            db.atomic_record_success(
                "llm_key:c1",
                hour_start + chrono::Duration::minutes(m),
                10,
                100,
                50,
                0.01,
            )
            .unwrap();
        }
        db.aggregate_to_hourly(hour_start).unwrap();
        // One fresh minute row in the current (un-rolled) hour.
        db.atomic_record_success(
            "llm_key:c1",
            now.duration_trunc(chrono::Duration::minutes(1)).unwrap(),
            10,
            100,
            50,
            0.01,
        )
        .unwrap();

        let start = now - chrono::Duration::days(1);
        let (requests, tokens, cost) = db.get_usage_for_type("llm_key:c1", start, now).unwrap();
        assert_eq!(requests, 4);
        assert_eq!(tokens, 600);
        assert!((cost - 0.04).abs() < 1e-9);

        // All aggregate callers use the same non-overlapping totals.
        let (aggregate_requests, _, _) = db.get_aggregated_usage("llm_key:c1", start, now).unwrap();
        assert_eq!(aggregate_requests, 4);

        // Unknown types and empty windows are zero, not errors.
        assert_eq!(
            db.get_usage_for_type("llm_key:nope", start, now).unwrap(),
            (0, 0, 0.0)
        );
    }

    #[test]
    fn usage_preserves_aggregation_gaps_and_deduplicates_daily_rows() {
        let dir = tempdir().unwrap();
        let db = MetricsDatabase::new(dir.path().join("usage.db")).unwrap();
        let day = DateTime::from_timestamp(1_728_000_000, 0).unwrap();
        let type_name = "llm_strategy:gaps";
        // An unaggregated old hour must remain visible even when a later hour
        // has a rollup. A MAX(timestamp) cutoff silently lost this first row.
        for hours in [0, 2, 24] {
            db.atomic_record_success(
                type_name,
                day + chrono::Duration::hours(hours),
                1,
                10,
                5,
                0.1,
            )
            .unwrap();
        }
        db.aggregate_to_hourly(day + chrono::Duration::hours(2))
            .unwrap();
        let end = day + chrono::Duration::hours(25);
        assert_eq!(db.get_usage_for_type(type_name, day, end).unwrap().0, 3);

        // A daily rollup can outlive its hourly rows. Its covered minute rows
        // must still be excluded, while the following day stays visible.
        {
            let conn = db.conn.lock();
            conn.execute("INSERT INTO metrics (metric_type, timestamp, granularity, requests, successful_requests, failed_requests, avg_latency_ms, input_tokens, output_tokens, cost_usd) VALUES (?1, ?2, 'day', 2, 2, 0, 1.0, 20, 10, 0.2)", params![type_name, day.timestamp()]).unwrap();
            conn.execute("DELETE FROM metrics WHERE granularity = 'hour'", [])
                .unwrap();
        }
        let (requests, tokens, cost) = db.get_usage_for_type(type_name, day, end).unwrap();
        assert_eq!((requests, tokens), (3, 45));
        assert!((cost - 0.3).abs() < 1e-9);
        // A daily row outside the requested window does not hide minute data.
        assert_eq!(
            db.get_usage_for_type(type_name, day + chrono::Duration::hours(1), end)
                .unwrap()
                .0,
            2
        );
    }

    #[test]
    fn test_database_creation() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let db = MetricsDatabase::new(db_path).unwrap();

        // Verify schema was created
        let conn = db.conn.lock();
        let result: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='metrics'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(result, 1);
    }

    #[test]
    fn test_upsert_and_query() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let db = MetricsDatabase::new(db_path).unwrap();

        let now = Utc::now();
        let minute_timestamp = now.duration_trunc(chrono::Duration::minutes(1)).unwrap();

        let row = MetricRow {
            timestamp: minute_timestamp,
            granularity: Granularity::Minute,
            requests: 10,
            successful_requests: 9,
            failed_requests: 1,
            avg_latency_ms: 150.5,
            input_tokens: Some(1000),
            output_tokens: Some(500),
            cost_usd: Some(0.05),
            method_counts: None,
            p50_latency_ms: Some(140.0),
            p95_latency_ms: Some(200.0),
            p99_latency_ms: Some(250.0),
        };

        db.upsert_metric("llm_global", &row).unwrap();

        let start = minute_timestamp - chrono::Duration::minutes(5);
        let end = minute_timestamp + chrono::Duration::minutes(5);

        let results = db.query_metrics("llm_global", start, end).unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].requests, 10);
        assert_eq!(results[0].successful_requests, 9);
        assert_eq!(results[0].failed_requests, 1);
        assert_eq!(results[0].avg_latency_ms, 150.5);
    }

    #[test]
    fn test_cleanup_old_data() {
        let _dir = tempdir().unwrap();
        let db_path = _dir.path().join("test.db");
        let db = MetricsDatabase::new(db_path).unwrap();

        let now = Utc::now();

        // Insert recent minute data (should NOT be deleted)
        let recent_row = MetricRow {
            timestamp: now - chrono::Duration::hours(1),
            granularity: Granularity::Minute,
            requests: 5,
            successful_requests: 5,
            failed_requests: 0,
            avg_latency_ms: 100.0,
            input_tokens: Some(100),
            output_tokens: Some(50),
            cost_usd: Some(0.01),
            method_counts: None,
            p50_latency_ms: Some(100.0),
            p95_latency_ms: Some(150.0),
            p99_latency_ms: Some(200.0),
        };
        db.upsert_metric("llm_global", &recent_row).unwrap();

        // Insert old minute data (should be deleted)
        let old_row = MetricRow {
            timestamp: now - chrono::Duration::hours(25),
            granularity: Granularity::Minute,
            requests: 3,
            successful_requests: 3,
            failed_requests: 0,
            avg_latency_ms: 100.0,
            input_tokens: Some(100),
            output_tokens: Some(50),
            cost_usd: Some(0.01),
            method_counts: None,
            p50_latency_ms: Some(100.0),
            p95_latency_ms: Some(150.0),
            p99_latency_ms: Some(200.0),
        };
        db.upsert_metric("llm_global", &old_row).unwrap();

        // Cleanup
        db.cleanup_old_data().unwrap();

        // Query minute data (use range <=24 hours to select minute granularity)
        let start = now - chrono::Duration::hours(2);
        let end = now;
        let results = db.query_metrics("llm_global", start, end).unwrap();

        // Only recent data should remain (old data from 25 hours ago should be deleted)
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].requests, 5);
    }

    #[test]
    fn test_aggregate_to_hourly() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let db = MetricsDatabase::new(db_path).unwrap();

        let now = Utc::now();
        let hour_start = now.duration_trunc(chrono::Duration::hours(1)).unwrap();

        // Insert 3 minute data points in the same hour
        for i in 0..3 {
            let row = MetricRow {
                timestamp: hour_start + chrono::Duration::minutes(i * 20),
                granularity: Granularity::Minute,
                requests: 10,
                successful_requests: 9,
                failed_requests: 1,
                avg_latency_ms: 100.0 + (i as f64 * 10.0),
                input_tokens: Some(100),
                output_tokens: Some(50),
                cost_usd: Some(0.01),
                method_counts: None,
                p50_latency_ms: Some(100.0),
                p95_latency_ms: Some(150.0),
                p99_latency_ms: Some(200.0),
            };
            db.upsert_metric("llm_global", &row).unwrap();
        }

        // Aggregate to hourly
        let count = db.aggregate_to_hourly(hour_start).unwrap();
        assert_eq!(count, 1); // Should aggregate 1 metric type

        // Query hourly data
        let results = db
            .query_metrics(
                "llm_global",
                hour_start - chrono::Duration::days(1),
                hour_start + chrono::Duration::days(1),
            )
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].granularity, Granularity::Hour);
        assert_eq!(results[0].requests, 30); // 3 * 10
        assert_eq!(results[0].successful_requests, 27); // 3 * 9
        assert_eq!(results[0].failed_requests, 3); // 3 * 1
    }

    /// Hourly rows are kept long enough for the 30-day chart.
    #[test]
    fn hourly_rows_follow_their_retention() {
        let dir = tempdir().unwrap();
        let db = MetricsDatabase::new(dir.path().join("test.db")).unwrap();
        let now = Utc::now().timestamp();

        let hour_row = |days: i64| MetricRow {
            timestamp: DateTime::from_timestamp(now - days * 86_400, 0).unwrap(),
            granularity: Granularity::Hour,
            requests: 1,
            successful_requests: 1,
            failed_requests: 0,
            avg_latency_ms: 0.0,
            input_tokens: None,
            output_tokens: None,
            cost_usd: None,
            method_counts: None,
            p50_latency_ms: None,
            p95_latency_ms: None,
            p99_latency_ms: None,
        };
        db.upsert_metric("llm_global", &hour_row(20)).unwrap();
        db.upsert_metric("llm_global", &hour_row(HOUR_RETENTION_DAYS + 1))
            .unwrap();

        db.cleanup_old_data().unwrap();
        let rows = db
            .query_all_granularities("llm_global", now - 40 * 86_400, now)
            .unwrap();
        assert_eq!(
            rows.len(),
            1,
            "a 20-day-old hourly row is kept for the 30-day chart"
        );
    }

    /// A database written by 0.0.155, with its table of in-progress peaks,
    /// still opens and keeps its metrics; the unused table is dropped.
    #[test]
    fn databases_with_the_old_in_flight_peaks_table_still_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        {
            let db = MetricsDatabase::new(path.clone()).unwrap();
            db.upsert_metric(
                "llm_global",
                &MetricRow {
                    timestamp: DateTime::from_timestamp(Utc::now().timestamp() / 60 * 60, 0)
                        .unwrap(),
                    granularity: Granularity::Minute,
                    requests: 2,
                    successful_requests: 1,
                    failed_requests: 1,
                    avg_latency_ms: 0.0,
                    input_tokens: None,
                    output_tokens: None,
                    cost_usd: None,
                    method_counts: None,
                    p50_latency_ms: None,
                    p95_latency_ms: None,
                    p99_latency_ms: None,
                },
            )
            .unwrap();
            let conn = db.conn.lock();
            conn.execute(
                "CREATE TABLE in_flight_peaks (minute INTEGER PRIMARY KEY, peak INTEGER NOT NULL)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO in_flight_peaks VALUES (60, 3)", [])
                .unwrap();
        }
        let db = MetricsDatabase::new(path).unwrap();
        let now = Utc::now().timestamp();
        let rows = db
            .query_all_granularities("llm_global", now - 3_600, now + 60)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].failed_requests, 1);
        let tables: i64 = db
            .conn
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'in_flight_peaks'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
    }
}
