//! ClickHouse access layer.
//!
//! Metric names are passed to ClickHouse as HTTP query parameters
//! (`param_m{n}`) so they can never be interpolated into SQL text. The table
//! and database names are validated SQL identifiers before use.

use crate::config::{Config, valid_identifier};
use crate::metrics::ApiMetrics;
use crate::series::MetricMeta;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

/// One raw point row returned by ClickHouse.
#[derive(Clone, Debug, PartialEq)]
pub struct PointRow {
    pub metric: String,
    pub timestamp: i64,
    pub value: f64,
}

/// Source of metric metadata and points. Implementations other than
/// [`ClickHouseSource`] exist primarily for tests.
pub trait MetricSource: Send + Sync {
    fn metric_meta(&self) -> Result<Vec<MetricMeta>, String>;
    fn fetch_points(&self, names: &[String], start: i64, end: i64)
    -> Result<Vec<PointRow>, String>;

    /// Readiness probe used by `/readyz`. The default checks metadata access;
    /// `ClickHouseSource` overrides this with connectivity (`SELECT 1`) plus a
    /// `LIMIT 0` probe against the configured `database.table`.
    fn ping(&self) -> bool {
        self.metric_meta().is_ok()
    }
}

/// ClickHouse-backed metric source using the plaintext HTTP interface.
pub struct ClickHouseSource {
    config: Config,
    metrics: Arc<ApiMetrics>,
    agent: ureq::Agent,
}

impl ClickHouseSource {
    pub fn new(config: Config, metrics: Arc<ApiMetrics>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(15))
            .build();
        Self {
            config,
            metrics,
            agent,
        }
    }

    fn execute(&self, sql: &str, params: &[(&str, String)]) -> Result<String, String> {
        let mut url = Url::parse(&self.config.clickhouse_url)
            .map_err(|error| format!("invalid ClickHouse URL: {error}"))?;
        if !params.is_empty() {
            let mut query_pairs = url.query_pairs_mut();
            for (name, value) in params {
                query_pairs.append_pair(&format!("param_{name}"), value);
            }
        }
        let response = self
            .agent
            .post(url.as_str())
            .set("X-ClickHouse-User", &self.config.user)
            .set("X-ClickHouse-Key", &self.config.password)
            .set("Content-Type", "text/plain; charset=utf-8")
            .send_string(sql);
        match response {
            Ok(response) => response
                .into_string()
                .map_err(|error| format!("failed to read ClickHouse response: {error}")),
            Err(ureq::Error::Status(status, response)) => {
                let body = response.into_string().unwrap_or_default();
                Err(format!("ClickHouse HTTP {status}: {}", body.trim()))
            }
            Err(error) => Err(format!("ClickHouse request failed: {error}")),
        }
    }

    /// Build the table readiness probe, refusing unsafe configured identifiers.
    fn table_probe_sql(&self) -> Result<String, String> {
        if !valid_identifier(&self.config.database) || !valid_identifier(&self.config.table) {
            return Err(
                "CLICKHOUSE_DATABASE and CLICKHOUSE_TABLE must be simple SQL identifiers".into(),
            );
        }
        Ok(format!("SELECT 1 FROM {} LIMIT 0", self.config.table_ref()))
    }

    /// Check ClickHouse connectivity and that the configured table is queryable.
    ///
    /// `SELECT 1` alone is a false-green when the configured database/table is
    /// missing, renamed, or unreadable while ClickHouse itself is reachable:
    /// `/readyz` would return 200 while every render fails with `Unknown table`.
    /// Keep the connectivity probe, then probe the configured table with
    /// `LIMIT 0` (safe backtick-quoted identifiers) and require HTTP success.
    pub fn ping(&self) -> bool {
        let table_probe = match self.table_probe_sql() {
            Ok(sql) => sql,
            Err(_) => return false,
        };
        match self.execute("SELECT 1", &[]) {
            Ok(body) if body.trim() == "1" => {}
            _ => return false,
        }
        self.execute(&table_probe, &[]).is_ok()
    }

    fn query_metric_meta(&self) -> Result<Vec<MetricMeta>, String> {
        let sql = format!(
            "SELECT metric, toUnixTimestamp(min(timestamp)), toUnixTimestamp(max(timestamp)) \
             FROM {} FINAL WHERE metric != '' GROUP BY metric ORDER BY metric \
             FORMAT TabSeparatedRaw",
            self.config.table_ref()
        );
        let started = Instant::now();
        let result = self.execute(&sql, &[]);
        let elapsed = started.elapsed().as_secs_f64();
        match result {
            Ok(body) => {
                let parsed = parse_metric_meta(&body);
                match &parsed {
                    Ok(metrics) => {
                        self.metrics
                            .observe_clickhouse_query(metrics.len(), elapsed, true)
                    }
                    Err(_) => self.metrics.observe_clickhouse_query(0, elapsed, false),
                }
                parsed
            }
            Err(error) => {
                self.metrics.observe_clickhouse_query(0, elapsed, false);
                Err(error)
            }
        }
    }
}

impl MetricSource for ClickHouseSource {
    fn metric_meta(&self) -> Result<Vec<MetricMeta>, String> {
        self.query_metric_meta()
    }

    fn ping(&self) -> bool {
        ClickHouseSource::ping(self)
    }

    fn fetch_points(
        &self,
        names: &[String],
        start: i64,
        end: i64,
    ) -> Result<Vec<PointRow>, String> {
        if names.is_empty() || end <= start {
            return Ok(Vec::new());
        }
        let mut unique_names: Vec<String> = names.to_vec();
        unique_names.sort();
        unique_names.dedup();

        let mut parameters = Vec::with_capacity(unique_names.len());
        let mut placeholders = Vec::with_capacity(unique_names.len());
        for (index, name) in unique_names.iter().enumerate() {
            let key = format!("m{index}");
            placeholders.push(format!("{{{key}:String}}"));
            parameters.push((key, name.clone()));
        }
        let param_refs: Vec<(&str, String)> = parameters
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect();
        let sql = format!(
            "SELECT metric, toUnixTimestamp(timestamp), value FROM {} FINAL \
             WHERE timestamp >= toDateTime({start}) AND timestamp < toDateTime({end}) \
             AND metric IN ({}) ORDER BY metric, timestamp FORMAT TabSeparatedRaw",
            self.config.table_ref(),
            placeholders.join(", ")
        );
        let started = Instant::now();
        let result = self.execute(&sql, &param_refs);
        let elapsed = started.elapsed().as_secs_f64();
        match result {
            Ok(body) => match parse_points(&body) {
                Ok(rows) => {
                    self.metrics
                        .observe_clickhouse_query(rows.len(), elapsed, true);
                    Ok(rows)
                }
                Err(error) => {
                    self.metrics.observe_clickhouse_query(0, elapsed, false);
                    Err(error)
                }
            },
            Err(error) => {
                self.metrics.observe_clickhouse_query(0, elapsed, false);
                Err(error)
            }
        }
    }
}

fn parse_metric_meta(body: &str) -> Result<Vec<MetricMeta>, String> {
    let mut metrics = Vec::new();
    for (line_number, line) in body.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 3 {
            return Err(format!(
                "unexpected ClickHouse metadata row {}: expected 3 fields, got {}",
                line_number + 1,
                fields.len()
            ));
        }
        let min_ts = fields[1]
            .parse::<i64>()
            .map_err(|error| format!("invalid minimum timestamp: {error}"))?;
        let max_ts = fields[2]
            .parse::<i64>()
            .map_err(|error| format!("invalid maximum timestamp: {error}"))?;
        metrics.push(MetricMeta {
            name: fields[0].to_string(),
            min_ts,
            max_ts,
        });
    }
    Ok(metrics)
}

fn parse_points(body: &str) -> Result<Vec<PointRow>, String> {
    let mut rows = Vec::new();
    for (line_number, line) in body.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 3 {
            return Err(format!(
                "unexpected ClickHouse point row {}: expected 3 fields, got {}",
                line_number + 1,
                fields.len()
            ));
        }
        let timestamp = fields[1]
            .parse::<i64>()
            .map_err(|error| format!("invalid point timestamp: {error}"))?;
        let value = fields[2]
            .parse::<f64>()
            .map_err(|error| format!("invalid point value: {error}"))?;
        // Non-finite stored values are legal in the ingest contract (go-carbon
        // stores +/-Inf from plaintext); they normalize to null when projected
        // onto the render grid instead of failing the whole query.
        rows.push(PointRow {
            metric: fields[0].to_string(),
            timestamp,
            value,
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ApiProfile;

    fn test_config(database: &str, table: &str) -> Config {
        Config {
            clickhouse_url: "http://127.0.0.1:1".into(),
            database: database.into(),
            table: table.into(),
            user: "brownfield".into(),
            password: "brownfield-demo".into(),
            http_addr: "127.0.0.1:0".into(),
            prometheus_addr: "127.0.0.1:0".into(),
            default_step_seconds: 60,
            max_range_seconds: 86_400,
            retention_seconds: 86_400,
            profile: ApiProfile::GraphiteWeb,
        }
    }

    #[test]
    fn table_probe_uses_quoted_configured_table_and_rejects_unsafe_identifiers() {
        let source = ClickHouseSource::new(
            test_config("graphite", "metrics"),
            Arc::new(ApiMetrics::new()),
        );
        assert_eq!(
            source.table_probe_sql().unwrap(),
            "SELECT 1 FROM `graphite`.`metrics` LIMIT 0"
        );

        for (database, table) in [
            ("graphite.metrics", "metrics"),
            ("graphite", "metrics; DROP TABLE metrics"),
            ("graphite", ""),
            ("", "metrics"),
        ] {
            let source =
                ClickHouseSource::new(test_config(database, table), Arc::new(ApiMetrics::new()));
            assert!(source.table_probe_sql().is_err(), "{database}.{table}");
            assert!(!source.ping(), "unsafe config must not report ready");
        }
    }

    #[test]
    fn parses_metadata_and_points() {
        let metadata = parse_metric_meta("golden.gauge.cpu\t100\t200\n").unwrap();
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0].name, "golden.gauge.cpu");
        assert_eq!(metadata[0].min_ts, 100);
        assert_eq!(metadata[0].max_ts, 200);

        let points = parse_points("golden.gauge.cpu\t100\t42.5\n").unwrap();
        assert_eq!(
            points,
            vec![PointRow {
                metric: "golden.gauge.cpu".into(),
                timestamp: 100,
                value: 42.5,
            }]
        );
    }

    #[test]
    fn accepts_non_finite_stored_values_for_grid_normalization() {
        let points = parse_points(
            "golden.gauge.cpu\t100\t1\ngolden.gauge.cpu\t160\tnan\ngolden.gauge.cpu\t220\tinf\ngolden.gauge.cpu\t280\t-inf\n",
        )
        .unwrap();
        assert_eq!(points.len(), 4);
        assert!(points[1].value.is_nan());
        assert_eq!(points[2].value, f64::INFINITY);
        assert_eq!(points[3].value, f64::NEG_INFINITY);
    }
}
