//! ClickHouse access layer.
//!
//! Metric names are passed to ClickHouse as HTTP query parameters
//! (`param_m{n}`) so they can never be interpolated into SQL text. The table
//! and database names are validated SQL identifiers before use.

use crate::config::{Config, valid_identifier};
use crate::metrics::ApiMetrics;
use crate::series::{MetricCatalog, MetricMeta};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

/// Freshness window for the cached metric catalog. Mirrors graphite-web's
/// `FIND_CACHE_DURATION = 2` seconds (`deploy/graphite/local_settings.py`) so
/// discovery and wildcard expansion observe newly ingested metrics on the same
/// bound the front end already uses, while repeated requests do not rebuild a
/// large catalog from ClickHouse every time.
const CATALOG_CACHE_TTL: Duration = Duration::from_secs(2);

/// Minimum catalog size before the TTL cache is used. Small catalogs (the demo
/// golden fixtures, conformance/benchmark datasets) stay uncached so
/// read-after-write visibility is immediate and existing paths are unchanged;
/// only large load-test catalogs pay the 2 s freshness window.
const CATALOG_CACHE_MIN_ENTRIES: usize = 10_000;

/// Maximum exact metric-name parameters per point query. ClickHouse's default
/// `http_max_fields` is 1000 and the HTTP URI has a 1 MiB limit; broad
/// wildcard queries use a SQL regex prefilter instead of fanning out, and
/// exact-name fallbacks are chunked under this bound.
const MAX_EXACT_METRIC_PARAMS: usize = 400;

struct CachedCatalog {
    catalog: Arc<MetricCatalog>,
    fetched_at: Instant,
}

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

    /// Canonical metric catalog for discovery and target resolution.
    /// `ClickHouseSource` overrides this with a short-lived cache; test sources
    /// use the uncached default built from [`MetricSource::metric_meta`].
    fn metric_catalog(&self) -> Result<Arc<MetricCatalog>, String> {
        let metadata = self.metric_meta()?;
        Ok(Arc::new(MetricCatalog::from_metadata(&metadata)))
    }

    fn fetch_points(&self, names: &[String], start: i64, end: i64)
    -> Result<Vec<PointRow>, String>;

    /// Fetch points for canonical entries resolved from a Graphite glob
    /// `pattern`; `names` are their raw stored metric names. The default
    /// delegates to exact-name fetches; `ClickHouseSource` pushes a regex
    /// prefilter down to SQL so a broad wildcard does not fan out into one
    /// query parameter per matched series.
    fn fetch_points_for_pattern(
        &self,
        _pattern: &str,
        names: &[String],
        start: i64,
        end: i64,
    ) -> Result<Vec<PointRow>, String> {
        self.fetch_points(names, start, end)
    }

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
    catalog_cache: Mutex<Option<CachedCatalog>>,
    catalog_cache_ttl: Duration,
    catalog_cache_min_entries: usize,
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
            catalog_cache: Mutex::new(None),
            catalog_cache_ttl: CATALOG_CACHE_TTL,
            catalog_cache_min_entries: CATALOG_CACHE_MIN_ENTRIES,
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
            Ok(response) => read_response_body(response),
            Err(ureq::Error::Status(status, response)) => {
                let body = read_response_body(response).unwrap_or_default();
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
        // `min`/`max` of `timestamp` are invariant under ReplacingMergeTree
        // duplicate collapse: every duplicate shares `(metric, timestamp)`
        // (the table's ORDER BY key), so `GROUP BY metric` gives identical
        // bounds without the full-table merge scan `FINAL` performs.
        let sql = format!(
            "SELECT metric, toUnixTimestamp(min(timestamp)), toUnixTimestamp(max(timestamp)) \
             FROM {} WHERE metric != '' GROUP BY metric ORDER BY metric \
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

    fn metric_catalog(&self) -> Result<Arc<MetricCatalog>, String> {
        if let Ok(guard) = self.catalog_cache.lock()
            && let Some(cached) = guard.as_ref()
            && cached.fetched_at.elapsed() < self.catalog_cache_ttl
        {
            return Ok(Arc::clone(&cached.catalog));
        }
        let metadata_started = Instant::now();
        let metadata = self.query_metric_meta()?;
        crate::trace_timing("catalog_metadata_query", metadata_started.elapsed());
        let cacheable = metadata.len() >= self.catalog_cache_min_entries;
        let build_started = Instant::now();
        let catalog = Arc::new(MetricCatalog::from_metadata(&metadata));
        crate::trace_timing("catalog_build", build_started.elapsed());
        if cacheable && let Ok(mut guard) = self.catalog_cache.lock() {
            *guard = Some(CachedCatalog {
                catalog: Arc::clone(&catalog),
                fetched_at: Instant::now(),
            });
        }
        Ok(catalog)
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
        let mut rows = Vec::new();
        for chunk in unique_names.chunks(MAX_EXACT_METRIC_PARAMS) {
            rows.extend(self.fetch_points_exact(chunk, start, end)?);
        }
        Ok(rows)
    }

    fn fetch_points_for_pattern(
        &self,
        pattern: &str,
        names: &[String],
        start: i64,
        end: i64,
    ) -> Result<Vec<PointRow>, String> {
        if names.is_empty() || end <= start {
            return Ok(Vec::new());
        }
        if !crate::series::has_wildcard(pattern) {
            return self.fetch_points(names, start, end);
        }
        let Some(regex_pattern) = crate::series::glob_regex_superset(pattern) else {
            return self.fetch_points(names, start, end);
        };
        let Ok(compiled) = regex::Regex::new(&regex_pattern) else {
            return self.fetch_points(names, start, end);
        };
        let mut covered = 0usize;
        let mut fallback = Vec::new();
        for name in names {
            if compiled.is_match(name) {
                covered += 1;
            } else {
                fallback.push(name.clone());
            }
        }
        if covered == 0 {
            return self.fetch_points(names, start, end);
        }
        if fallback.len() < MAX_EXACT_METRIC_PARAMS {
            return self.fetch_points_regex(&regex_pattern, &fallback, start, end);
        }
        let mut rows = self.fetch_points_regex(&regex_pattern, &[], start, end)?;
        rows.extend(self.fetch_points(&fallback, start, end)?);
        Ok(rows)
    }
}

impl ClickHouseSource {
    fn fetch_points_exact(
        &self,
        names: &[String],
        start: i64,
        end: i64,
    ) -> Result<Vec<PointRow>, String> {
        let mut parameters = Vec::with_capacity(names.len());
        let mut placeholders = Vec::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            let key = format!("m{index}");
            placeholders.push(format!("{{{key}:String}}"));
            parameters.push((key, name.clone()));
        }
        let sql = format!(
            "SELECT metric, toUnixTimestamp(timestamp), value FROM {} FINAL \
             WHERE timestamp >= toDateTime({start}) AND timestamp < toDateTime({end}) \
             AND metric IN ({}) ORDER BY metric, timestamp FORMAT TabSeparatedRaw",
            self.config.table_ref(),
            placeholders.join(", ")
        );
        self.run_points_query(&sql, &parameters)
    }

    fn fetch_points_regex(
        &self,
        regex_pattern: &str,
        exact_names: &[String],
        start: i64,
        end: i64,
    ) -> Result<Vec<PointRow>, String> {
        let mut parameters = vec![("f0".to_string(), regex_pattern.to_string())];
        let metric_filter = if exact_names.is_empty() {
            "match(metric, {f0:String})".to_string()
        } else {
            let mut placeholders = Vec::with_capacity(exact_names.len());
            for (index, name) in exact_names.iter().enumerate() {
                let key = format!("m{index}");
                placeholders.push(format!("{{{key}:String}}"));
                parameters.push((key, name.clone()));
            }
            format!(
                "(match(metric, {{f0:String}}) OR metric IN ({}))",
                placeholders.join(", ")
            )
        };
        let sql = format!(
            "SELECT metric, toUnixTimestamp(timestamp), value FROM {} FINAL \
             WHERE timestamp >= toDateTime({start}) AND timestamp < toDateTime({end}) \
             AND {metric_filter} ORDER BY metric, timestamp FORMAT TabSeparatedRaw",
            self.config.table_ref()
        );
        self.run_points_query(&sql, &parameters)
    }

    fn run_points_query(
        &self,
        sql: &str,
        parameters: &[(String, String)],
    ) -> Result<Vec<PointRow>, String> {
        let param_refs: Vec<(&str, String)> = parameters
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect();
        let started = Instant::now();
        let result = self.execute(sql, &param_refs);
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

/// Read a ClickHouse HTTP response body without `ureq::Response::into_string`'s
/// 10 MiB cap. The metadata catalog legitimately exceeds that once the table
/// holds hundreds of thousands of distinct metrics; the old helper failed with
/// `response too big for into_string`.
fn read_response_body(response: ureq::Response) -> Result<String, String> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .read_to_end(&mut bytes)
        .map_err(|error| format!("failed to read ClickHouse response: {error}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use tiny_http::{Header, Response, Server};

    fn spawn_metadata_server(
        metadata: &'static str,
        hits: Arc<AtomicUsize>,
        captured: Arc<Mutex<Vec<String>>>,
    ) -> String {
        let server = Server::http("127.0.0.1:0").expect("bind mock ClickHouse");
        let addr = server.server_addr().to_ip().expect("socket address");
        thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                captured.lock().unwrap().push(body.clone());
                let response_body = if body.contains("GROUP BY metric") {
                    hits.fetch_add(1, Ordering::SeqCst);
                    metadata.to_string()
                } else if body.contains("SELECT 1") {
                    "1\n".to_string()
                } else {
                    String::new()
                };
                let header =
                    Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap();
                let _ = request.respond(Response::from_string(response_body).with_header(header));
            }
        });
        format!("http://{addr}")
    }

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

    #[test]
    fn catalog_cache_reuses_metadata_within_ttl_and_refreshes_after_expiry() {
        let hits = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let url = spawn_metadata_server("dup.metric\t100\t200\n", Arc::clone(&hits), captured);
        let mut config = test_config("graphite", "metrics");
        config.clickhouse_url = url;
        let mut source = ClickHouseSource::new(config, Arc::new(ApiMetrics::new()));
        source.catalog_cache_ttl = Duration::from_millis(50);
        source.catalog_cache_min_entries = 1;

        let first = source.metric_catalog().expect("first catalog");
        let second = source.metric_catalog().expect("cached catalog");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        thread::sleep(Duration::from_millis(80));
        let refreshed = source.metric_catalog().expect("refreshed catalog");
        assert!(!Arc::ptr_eq(&first, &refreshed));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(refreshed.entries.contains_key("dup.metric"));
    }

    #[test]
    fn catalog_cache_is_bypassed_below_entry_threshold() {
        let hits = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let url = spawn_metadata_server("dup.metric\t100\t200\n", Arc::clone(&hits), captured);
        let mut config = test_config("graphite", "metrics");
        config.clickhouse_url = url;
        let source = ClickHouseSource::new(config, Arc::new(ApiMetrics::new()));
        assert_eq!(source.catalog_cache_min_entries, CATALOG_CACHE_MIN_ENTRIES);
        let first = source.metric_catalog().expect("first catalog");
        let second = source.metric_catalog().expect("second catalog");
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn metadata_query_omits_final_while_points_query_keeps_it() {
        let hits = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let url = spawn_metadata_server(
            "dup.metric\t100\t200\n",
            Arc::clone(&hits),
            Arc::clone(&captured),
        );
        let mut config = test_config("graphite", "metrics");
        config.clickhouse_url = url;
        let source = ClickHouseSource::new(config, Arc::new(ApiMetrics::new()));

        source.metric_meta().expect("metadata query");
        source
            .fetch_points(&["dup.metric".into()], 0, 300)
            .expect("points query");

        let queries = captured.lock().unwrap();
        let metadata: Vec<&String> = queries
            .iter()
            .filter(|body| body.contains("GROUP BY metric"))
            .collect();
        assert_eq!(metadata.len(), 1);
        assert!(
            !metadata[0].contains("FINAL"),
            "metadata min/max query must not pay for FINAL: {}",
            metadata[0]
        );
        let points: Vec<&String> = queries
            .iter()
            .filter(|body| body.contains("SELECT metric, toUnixTimestamp(timestamp), value"))
            .collect();
        assert_eq!(points.len(), 1);
        assert!(
            points[0].contains("FINAL"),
            "point values must still collapse duplicates with FINAL: {}",
            points[0]
        );
    }

    #[test]
    fn exact_point_fetches_chunk_large_name_lists_under_form_limit() {
        let hits = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let url = spawn_metadata_server("dup.metric\t100\t200\n", hits, Arc::clone(&captured));
        let mut config = test_config("graphite", "metrics");
        config.clickhouse_url = url;
        let source = ClickHouseSource::new(config, Arc::new(ApiMetrics::new()));
        let names: Vec<String> = (0..1000)
            .map(|index| format!("mayeloco.metric.{index:04}"))
            .collect();
        source.fetch_points(&names, 0, 300).expect("chunked fetch");
        let queries = captured.lock().unwrap();
        assert_eq!(queries.len(), 3);
        for query in queries.iter() {
            assert!(query.contains("metric IN ("), "{query}");
            assert!(!query.contains("mayeloco.metric"), "name leaked: {query}");
            let placeholders = query.matches("{m").count();
            assert!(
                placeholders <= MAX_EXACT_METRIC_PARAMS,
                "chunk too large: {placeholders}"
            );
        }
    }

    #[test]
    fn broad_pattern_fetch_pushes_one_regex_filter_instead_of_name_fanout() {
        let hits = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let url = spawn_metadata_server("dup.metric\t100\t200\n", hits, Arc::clone(&captured));
        let mut config = test_config("graphite", "metrics");
        config.clickhouse_url = url;
        let source = ClickHouseSource::new(config, Arc::new(ApiMetrics::new()));
        let names: Vec<String> = (0..2000)
            .map(|agent| format!("mayeloco.agent.a{agent:04}.metrics.1"))
            .collect();
        source
            .fetch_points_for_pattern("mayeloco.agent.*.metrics.1*", &names, 0, 300)
            .expect("pattern fetch");
        let queries = captured.lock().unwrap();
        assert_eq!(queries.len(), 1);
        assert!(
            queries[0].contains("match(metric, {f0:String})"),
            "{}",
            queries[0]
        );
        assert!(!queries[0].contains("metric IN ("), "{}", queries[0]);
        assert!(!queries[0].contains("mayeloco"), "{}", queries[0]);
    }

    #[test]
    fn pattern_fetch_combines_regex_and_exact_fallback_for_unmatched_raw_names() {
        let hits = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let url = spawn_metadata_server("dup.metric\t100\t200\n", hits, Arc::clone(&captured));
        let mut config = test_config("graphite", "metrics");
        config.clickhouse_url = url;
        let source = ClickHouseSource::new(config, Arc::new(ApiMetrics::new()));
        let names = vec![
            "mayeloco.agent.a0000.metrics.1".to_string(),
            "raw;unsorted;tags".to_string(),
        ];
        source
            .fetch_points_for_pattern("mayeloco.agent.*.metrics.1*", &names, 0, 300)
            .expect("pattern fetch");
        let queries = captured.lock().unwrap();
        assert_eq!(queries.len(), 1);
        assert!(
            queries[0].contains("match(metric, {f0:String})"),
            "{}",
            queries[0]
        );
        assert!(
            queries[0].contains("metric IN ({m0:String})"),
            "{}",
            queries[0]
        );
        assert!(!queries[0].contains("raw;unsorted"), "{}", queries[0]);
    }
}
