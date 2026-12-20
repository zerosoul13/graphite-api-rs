//! End-to-end HTTP integration tests against a mock ClickHouse HTTP endpoint.
//!
//! These tests exercise `ClickHouseSource` SQL generation, parameter binding
//! (metric names must travel as `param_mN` query parameters, never as SQL
//! text), tag canonicalization, discovery, rendering formats, and Prometheus
//! instrumentation without requiring a live ClickHouse server.

use graphite_api::config::Config;
use graphite_api::http::{AppState, QueryParams, dispatch};
use graphite_api::metrics::ApiMetrics;
use graphite_api::query::ClickHouseSource;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tiny_http::{Header, Response, Server};
use url::form_urlencoded;

const BASE: i64 = 1_700_000_040;
const NOW: i64 = BASE + 3600;

#[derive(Clone)]
struct StoredPoint {
    metric: String,
    timestamp: i64,
    value: f64,
}

fn fixture_points() -> Vec<StoredPoint> {
    let mut points = Vec::new();
    let mut add = |metric: &str, offset: i64, value: f64| {
        points.push(StoredPoint {
            metric: metric.to_string(),
            timestamp: BASE + offset,
            value,
        });
    };
    for (index, value) in [1000.0, 1020.0, 1040.0].iter().enumerate() {
        add("golden.counter.requests", index as i64 * 60, *value);
    }
    for (index, value) in [20.0, 24.0, 28.0].iter().enumerate() {
        add("golden.gauge.cpu", index as i64 * 60, *value);
    }
    for (index, value) in [70.0, 68.0, 66.0].iter().enumerate() {
        add("golden.gauge.memory", index as i64 * 60, *value);
    }
    add("gold.tagged.cpu;region=us;host=web2;host=web1", -120, 10.0);
    add("gold.tagged.cpu;region=us;host=web2;host=web1", -60, 12.0);
    add("gold.tagged.cpu;region=us;host=web2", -120, 20.0);
    add("gold.tagged.cpu;region=us;host=web2", -60, 22.0);
    add("gold.tagged.invalid;host=web1;broken", -120, 99.0);
    add("edge.inf", 0, 1.0);
    add("edge.inf", 60, f64::INFINITY);
    add("adv.full", 60, 1.0);
    add("adv.full", 120, 2.0);
    add("adv.full", 180, 3.0);
    add("adv.full", 240, 4.0);
    add("adv.gap", 180, 5.0);
    add("adv.gap", 240, 7.0);
    points
}

type QueryLog = Arc<Mutex<Vec<(String, String)>>>;

fn point_query_selects(parsed: &[(String, String)], metric: &str) -> bool {
    let regex_match = parsed
        .iter()
        .find(|(key, _)| key == "param_f0")
        .and_then(|(_, value)| regex::Regex::new(value).ok())
        .is_some_and(|regex| regex.is_match(metric));
    regex_match
        || parsed
            .iter()
            .any(|(key, value)| key.starts_with("param_m") && value == metric)
}

fn spawn_mock_clickhouse() -> (String, QueryLog) {
    let server = Server::http("127.0.0.1:0").expect("bind mock ClickHouse");
    let addr = server.server_addr().to_ip().expect("socket address");
    let points = fixture_points();
    let log: QueryLog = Arc::new(Mutex::new(Vec::new()));
    let log_clone = Arc::clone(&log);
    thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let url = request.url().to_string();
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            log_clone.lock().unwrap().push((url.clone(), body.clone()));

            let response_body = if body.contains("SELECT 1") {
                "1\n".to_string()
            } else if body.contains("GROUP BY metric") {
                let mut names: Vec<String> = Vec::new();
                for point in &points {
                    if !names.contains(&point.metric) {
                        names.push(point.metric.clone());
                    }
                }
                let mut out = String::new();
                for name in names {
                    let mut min_ts = i64::MAX;
                    let mut max_ts = i64::MIN;
                    for point in points.iter().filter(|point| point.metric == name) {
                        min_ts = min_ts.min(point.timestamp);
                        max_ts = max_ts.max(point.timestamp);
                    }
                    out.push_str(&format!("{name}\t{min_ts}\t{max_ts}\n"));
                }
                out
            } else {
                let times = parse_to_date_times(&body);
                let start = times.first().copied().unwrap_or(i64::MIN);
                let end = times.get(1).copied().unwrap_or(i64::MAX);
                let parsed: Vec<(String, String)> = form_urlencoded::parse(
                    url.split_once('?')
                        .map(|(_, query)| query)
                        .unwrap_or("")
                        .as_bytes(),
                )
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
                let mut out = String::new();
                for point in &points {
                    if point_query_selects(&parsed, &point.metric)
                        && point.timestamp >= start
                        && point.timestamp < end
                    {
                        out.push_str(&format!(
                            "{}\t{}\t{}\n",
                            point.metric, point.timestamp, point.value
                        ));
                    }
                }
                out
            };
            let header = Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap();
            let _ = request.respond(Response::from_string(response_body).with_header(header));
        }
    });
    (format!("http://{addr}"), log)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableProbeFault {
    None,
    MissingTable,
    UnreadableTable,
    AuthFailure,
}

type FaultState = Arc<Mutex<TableProbeFault>>;

/// Mock ClickHouse whose table-related failures can be toggled at runtime.
///
/// `SELECT 1` connectivity keeps succeeding for table faults, matching the
/// false-green environment where ClickHouse is reachable but the configured
/// table is missing, renamed, or unreadable.
fn spawn_fault_injectable_clickhouse() -> (String, QueryLog, FaultState) {
    let server = Server::http("127.0.0.1:0").expect("bind mock ClickHouse");
    let addr = server.server_addr().to_ip().expect("socket address");
    let log: QueryLog = Arc::new(Mutex::new(Vec::new()));
    let log_clone = Arc::clone(&log);
    let fault: FaultState = Arc::new(Mutex::new(TableProbeFault::None));
    let fault_clone = Arc::clone(&fault);
    thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let url = request.url().to_string();
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            log_clone.lock().unwrap().push((url.clone(), body.clone()));
            let current_fault = *fault_clone.lock().unwrap();
            let is_connectivity_probe = body.trim() == "SELECT 1";
            let is_table_probe = body.trim_start().starts_with("SELECT 1 FROM");

            let (status, response_body) = match current_fault {
                TableProbeFault::AuthFailure => (
                    403,
                    "Code: 516. DB::Exception: Authentication failed: password is incorrect"
                        .to_string(),
                ),
                TableProbeFault::MissingTable if !is_connectivity_probe => (
                    404,
                    "Code: 60. DB::Exception: Unknown table expression identifier \
                     'graphite.metrics' in scope SELECT 1 FROM `graphite`.`metrics` LIMIT 0. \
                     (UNKNOWN_TABLE)"
                        .to_string(),
                ),
                TableProbeFault::UnreadableTable if !is_connectivity_probe => (
                    403,
                    "Code: 497. DB::Exception: brownfield: Not enough privileges. \
                     (ACCESS_DENIED)"
                        .to_string(),
                ),
                _ if is_table_probe => (200, String::new()),
                _ if is_connectivity_probe => (200, "1\n".to_string()),
                _ if body.contains("GROUP BY metric") => {
                    (200, format!("golden.gauge.cpu\t{BASE}\t{}\n", BASE + 120))
                }
                _ => {
                    let times = parse_to_date_times(&body);
                    let start = times.first().copied().unwrap_or(i64::MIN);
                    let end = times.get(1).copied().unwrap_or(i64::MAX);
                    let parsed: Vec<(String, String)> = form_urlencoded::parse(
                        url.split_once('?')
                            .map(|(_, query)| query)
                            .unwrap_or("")
                            .as_bytes(),
                    )
                    .map(|(key, value)| (key.into_owned(), value.into_owned()))
                    .collect();
                    let mut out = String::new();
                    for (offset, value) in [(0, 20.0), (60, 24.0), (120, 28.0)] {
                        let timestamp = BASE + offset;
                        if point_query_selects(&parsed, "golden.gauge.cpu")
                            && timestamp >= start
                            && timestamp < end
                        {
                            out.push_str(&format!("golden.gauge.cpu\t{timestamp}\t{value}\n"));
                        }
                    }
                    (200, out)
                }
            };
            let header = Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap();
            let response = Response::from_string(response_body)
                .with_status_code(status)
                .with_header(header);
            let _ = request.respond(response);
        }
    });
    (format!("http://{addr}"), log, fault)
}

fn parse_to_date_times(sql: &str) -> Vec<i64> {
    let mut out = Vec::new();
    let mut rest = sql;
    while let Some((_, after)) = rest.split_once("toDateTime(") {
        let Some(end) = after.find(')') else {
            break;
        };
        if let Ok(value) = after[..end].parse::<i64>() {
            out.push(value);
        }
        rest = &after[end + 1..];
    }
    out
}

fn build_state(clickhouse_url: &str) -> AppState {
    let config = Config {
        clickhouse_url: clickhouse_url.to_string(),
        database: "graphite".into(),
        table: "metrics".into(),
        user: "brownfield".into(),
        password: "brownfield-demo".into(),
        http_addr: "127.0.0.1:0".into(),
        prometheus_addr: "127.0.0.1:0".into(),
        default_step_seconds: 60,
        max_range_seconds: 31 * 24 * 60 * 60,
        retention_seconds: 86_400,
        profile: graphite_api::config::ApiProfile::GraphiteWeb,
    };
    let metrics = Arc::new(ApiMetrics::new());
    let source = Arc::new(ClickHouseSource::new(config.clone(), metrics.clone()));
    AppState::new(config, source, metrics)
}

/// Mock ClickHouse whose metadata catalog response exceeds `ureq` 2.12's
/// 10 MiB `Response::into_string()` cap. Returns the response size so tests
/// can assert the body really crossed the old limit.
fn spawn_large_catalog_clickhouse(metric_count: usize) -> (String, usize, Arc<AtomicUsize>) {
    let mut metadata = String::new();
    for index in 0..metric_count {
        metadata.push_str(&format!(
            "loadtest.metric.{index:08}\t1100000000\t1100000060\n"
        ));
    }
    let body_bytes = metadata.len();
    let metadata_queries = Arc::new(AtomicUsize::new(0));
    let metadata_queries_clone = Arc::clone(&metadata_queries);
    let server = Server::http("127.0.0.1:0").expect("bind large-catalog mock ClickHouse");
    let addr = server.server_addr().to_ip().expect("socket address");
    thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let response_body = if body.contains("SELECT 1") {
                "1\n".to_string()
            } else if body.contains("GROUP BY metric") {
                metadata_queries_clone.fetch_add(1, Ordering::SeqCst);
                metadata.clone()
            } else {
                String::new()
            };
            let header = Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap();
            let _ = request.respond(Response::from_string(response_body).with_header(header));
        }
    });
    (format!("http://{addr}"), body_bytes, metadata_queries)
}

#[test]
fn find_succeeds_with_metadata_response_larger_than_ureq_into_string_cap() {
    let (url, body_bytes, metadata_queries) = spawn_large_catalog_clickhouse(240_000);
    assert!(
        body_bytes > 10 * 1024 * 1024,
        "mock metadata body must exceed ureq's 10 MiB into_string cap, got {body_bytes}"
    );
    let state = build_state(&url);

    let find = dispatch(
        "/metrics/find",
        &QueryParams::parse("query=loadtest&format=msgpack&from=0&until=1100000060"),
        &state,
    );
    assert_eq!(
        find.status,
        200,
        "large-catalog find body: {}",
        String::from_utf8_lossy(&find.body)
    );
    let nodes: Vec<serde_json::Value> =
        rmp_serde::from_slice(&find.body).expect("msgpack find response");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["path"], "loadtest");
    assert_eq!(nodes[0]["is_leaf"], false);

    // The second catalog-reading request reuses the cached large catalog, and
    // the index endpoint still returns the full metric list.
    let index = dispatch("/metrics/index.json", &QueryParams::default(), &state);
    assert_eq!(
        index.status,
        200,
        "large-catalog index body: {}",
        String::from_utf8_lossy(&index.body)
    );
    assert!(
        String::from_utf8_lossy(&index.body).contains("loadtest.metric.00000000"),
        "index response missing large-catalog metric"
    );
    assert_eq!(
        metadata_queries.load(Ordering::SeqCst),
        1,
        "large catalog metadata should be cached across requests within the TTL"
    );
}

#[test]
fn mock_clickhouse_round_trip_and_parameter_safety() {
    let (url, log) = spawn_mock_clickhouse();
    let state = build_state(&url);
    let params = QueryParams::parse(&format!(
        "target=sumSeries(golden.gauge.*)&from={}&until={}&format=json&now={}",
        BASE - 60,
        BASE + 120,
        NOW
    ));
    let reply = dispatch("/render", &params, &state);
    assert_eq!(
        reply.status,
        200,
        "body: {}",
        String::from_utf8_lossy(&reply.body)
    );
    let payload: serde_json::Value = serde_json::from_slice(&reply.body).expect("json");
    let series = payload.as_array().expect("series array");
    assert_eq!(series.len(), 1);
    assert_eq!(series[0]["target"], "sumSeries(golden.gauge.*)");
    let values: Vec<Option<f64>> = series[0]["datapoints"]
        .as_array()
        .expect("datapoints")
        .iter()
        .map(|point| point[0].as_f64())
        .collect();
    assert_eq!(values, vec![Some(90.0), Some(92.0), Some(94.0)]);
    let timestamps: Vec<i64> = series[0]["datapoints"]
        .as_array()
        .expect("datapoints")
        .iter()
        .map(|point| point[1].as_i64().expect("timestamp"))
        .collect();
    assert_eq!(timestamps, vec![BASE, BASE + 60, BASE + 120]);

    // Verify every fetch query used parameter placeholders and never
    // interpolated metric names into SQL text.
    let logged = log.lock().unwrap();
    let queries: Vec<&(String, String)> = logged
        .iter()
        .filter(|(_, body)| !body.contains("GROUP BY metric") && !body.contains("SELECT 1"))
        .collect();
    assert_eq!(queries.len(), 1, "expected one points query");
    let (query_url, sql) = queries[0];
    assert!(
        sql.contains("match(metric, {f0:String})"),
        "wildcard query must push a regex placeholder into SQL: {sql}"
    );
    assert!(
        sql.contains("FINAL"),
        "SQL must deduplicate with FINAL: {sql}"
    );
    assert!(
        !sql.contains("golden.gauge.cpu") && !sql.contains("golden.gauge.memory"),
        "metric name leaked into SQL: {sql}"
    );
    assert!(
        !sql.contains("metric IN ("),
        "wildcard query must not fan out into per-metric IN parameters: {sql}"
    );
    let metadata_queries: Vec<&(String, String)> = logged
        .iter()
        .filter(|(_, body)| body.contains("GROUP BY metric"))
        .collect();
    assert!(
        !metadata_queries.is_empty(),
        "expected at least one metadata catalog query"
    );
    for (_, metadata_sql) in metadata_queries {
        assert!(
            !metadata_sql.contains("FINAL"),
            "metadata min/max query must not pay for FINAL: {metadata_sql}"
        );
    }
    assert!(
        query_url.contains("param_f0="),
        "wildcard regex missing from query params: {query_url}"
    );
    assert!(
        !query_url.contains("param_m"),
        "wildcard query must not send one param per metric: {query_url}"
    );
}

#[test]
fn tagged_render_falls_back_for_reordered_raw_names() {
    let (url, log) = spawn_mock_clickhouse();
    let state = build_state(&url);
    let params = QueryParams::parse(&format!(
        "target=gold.tagged.cpu;host=web1*&from={}&until={}&format=json&now={}",
        BASE - 180,
        BASE - 60,
        NOW
    ));
    let reply = dispatch("/render", &params, &state);
    assert_eq!(
        reply.status,
        200,
        "body: {}",
        String::from_utf8_lossy(&reply.body)
    );
    let payload: serde_json::Value = serde_json::from_slice(&reply.body).expect("json");
    let series = payload.as_array().expect("series array");
    assert_eq!(series.len(), 1);
    assert_eq!(series[0]["target"], "gold.tagged.cpu;host=web1;region=us");
    let values: Vec<Option<f64>> = series[0]["datapoints"]
        .as_array()
        .expect("datapoints")
        .iter()
        .map(|point| point[0].as_f64())
        .collect();
    assert_eq!(values, vec![Some(10.0), Some(12.0)]);

    let logged = log.lock().unwrap();
    let point_queries: Vec<&(String, String)> = logged
        .iter()
        .filter(|(_, body)| !body.contains("GROUP BY metric") && !body.contains("SELECT 1"))
        .collect();
    assert_eq!(point_queries.len(), 1);
    let (query_url, sql) = point_queries[0];
    assert!(query_url.contains("param_m0="), "{query_url}");
    assert!(sql.contains("metric IN ({m0:String})"), "{sql}");
}

#[test]
fn broad_wildcard_query_resolves_at_scale_without_per_metric_params() {
    let server = Server::http("127.0.0.1:0").expect("bind scale mock ClickHouse");
    let addr = server.server_addr().to_ip().expect("socket address");
    let log: QueryLog = Arc::new(Mutex::new(Vec::new()));
    let log_clone = Arc::clone(&log);
    thread::spawn(move || {
        const AGENTS: usize = 64;
        const METRICS_PER_AGENT: usize = 200;
        let points: Vec<(String, f64)> = (0..AGENTS)
            .flat_map(|agent| {
                (0..METRICS_PER_AGENT).map(move |metric| {
                    (
                        format!("mayeloco.agent.a{agent:04}.metrics.{metric}"),
                        (agent * METRICS_PER_AGENT + metric) as f64,
                    )
                })
            })
            .collect();
        for mut request in server.incoming_requests() {
            let url = request.url().to_string();
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            log_clone.lock().unwrap().push((url.clone(), body.clone()));
            let (status, response_body) = if body.contains("SELECT 1") {
                (200, "1\n".to_string())
            } else if body.contains("GROUP BY metric") {
                let mut out = String::new();
                for (metric, _) in &points {
                    out.push_str(&format!("{metric}\t{BASE}\t{BASE}\n"));
                }
                (200, out)
            } else {
                let parsed: Vec<(String, String)> = form_urlencoded::parse(
                    url.split_once('?')
                        .map(|(_, query)| query)
                        .unwrap_or("")
                        .as_bytes(),
                )
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
                let exact_param_count = parsed
                    .iter()
                    .filter(|(key, _)| key.starts_with("param_m"))
                    .count();
                if exact_param_count > 1000 {
                    (
                        500,
                        "Code: 1000. HTML Form Exception: Too many form fields".to_string(),
                    )
                } else if url.len() > 1_048_576 {
                    (400, "HTTP request URI invalid or too long".to_string())
                } else {
                    let times = parse_to_date_times(&body);
                    let start = times.first().copied().unwrap_or(i64::MIN);
                    let end = times.get(1).copied().unwrap_or(i64::MAX);
                    let mut out = String::new();
                    for (metric, value) in &points {
                        if point_query_selects(&parsed, metric) && BASE >= start && BASE < end {
                            out.push_str(&format!("{metric}\t{BASE}\t{value}\n"));
                        }
                    }
                    (200, out)
                }
            };
            let header = Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap();
            let response = Response::from_string(response_body)
                .with_status_code(status)
                .with_header(header);
            let _ = request.respond(response);
        }
    });
    let state = build_state(&format!("http://{addr}"));
    let params = QueryParams::parse(&format!(
        "target=mayeloco.agent.*.metrics.1*&from={}&until={}&format=json&now={}",
        BASE - 60,
        BASE,
        NOW
    ));
    let reply = dispatch("/render", &params, &state);
    assert_eq!(
        reply.status,
        200,
        "body: {}",
        String::from_utf8_lossy(&reply.body)
    );
    let payload: serde_json::Value = serde_json::from_slice(&reply.body).expect("json");
    let series = payload.as_array().expect("series array");
    assert_eq!(series.len(), 64 * 111);
    let sample = series
        .iter()
        .find(|item| item["target"] == "mayeloco.agent.a0000.metrics.100")
        .expect("sample broad-wildcard series");
    assert_eq!(sample["datapoints"][0][0].as_f64(), Some(100.0));

    let logged = log.lock().unwrap();
    let point_queries: Vec<&(String, String)> = logged
        .iter()
        .filter(|(_, body)| !body.contains("GROUP BY metric") && !body.contains("SELECT 1"))
        .collect();
    assert_eq!(point_queries.len(), 1, "broad wildcard must be one query");
    let (query_url, sql) = point_queries[0];
    assert!(sql.contains("match(metric, {f0:String})"), "{sql}");
    assert!(
        !sql.contains("mayeloco.agent"),
        "pattern leaked into SQL: {sql}"
    );
    assert!(
        !query_url.contains("param_m"),
        "unexpected per-metric params"
    );
}

#[test]
fn find_index_tags_and_prometheus_surface() {
    let (url, _log) = spawn_mock_clickhouse();
    let state = build_state(&url);

    let index = dispatch("/metrics/index.json", &QueryParams::default(), &state);
    assert_eq!(index.status, 200);
    let names: Vec<String> = serde_json::from_slice(&index.body).expect("index json");
    assert!(names.contains(&"golden.gauge.cpu".to_string()));
    assert!(names.contains(&"gold.tagged.cpu;host=web1;region=us".to_string()));
    assert!(names.contains(&"gold.tagged.cpu;host=web2;region=us".to_string()));
    assert!(!names.iter().any(|name| name.contains("invalid")));

    let find = dispatch(
        "/metrics/find",
        &QueryParams::parse("query=golden.*&format=msgpack"),
        &state,
    );
    assert_eq!(find.status, 200);
    let nodes: Vec<serde_json::Value> =
        rmp_serde::from_slice(&find.body).expect("msgpack find response");
    assert_eq!(nodes.len(), 2);

    let tagged = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=seriesByTag('name=gold.tagged.cpu','host=web2')&from={}&until={}&now={}",
            BASE - 180,
            BASE - 60,
            NOW
        )),
        &state,
    );
    assert_eq!(tagged.status, 200);
    let payload: serde_json::Value = serde_json::from_slice(&tagged.body).expect("json");
    assert_eq!(payload[0]["target"], "gold.tagged.cpu;host=web2;region=us");
    assert_eq!(payload[0]["tags"]["name"], "gold.tagged.cpu");
    assert_eq!(payload[0]["tags"]["host"], "web2");
    assert_eq!(payload[0]["tags"]["region"], "us");
    let values: Vec<f64> = payload[0]["datapoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point[0].as_f64().unwrap())
        .collect();
    assert_eq!(values, vec![20.0, 22.0]);

    let render = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=alias(golden.gauge.cpu,'cpu')&from={}&until={}&format=csv&now={}",
            BASE - 60,
            BASE + 120,
            NOW
        )),
        &state,
    );
    assert_eq!(render.status, 200);
    let csv = String::from_utf8(render.body).unwrap();
    assert!(csv.starts_with("Target,"), "csv header: {csv}");
    assert!(csv.contains("cpu,20,24,28"), "csv values: {csv}");

    // `/metrics` on the Graphite port is discovery when PROMETHEUS_ADDR is
    // configured; Prometheus exposition is served on the dedicated listener.
    let metrics_missing = dispatch("/metrics", &QueryParams::default(), &state);
    assert_eq!(metrics_missing.status, 400);
    let metrics_found = dispatch(
        "/metrics",
        &QueryParams::parse("query=golden.gauge.*&format=json"),
        &state,
    );
    assert_eq!(metrics_found.status, 200);
    let metrics_names: Vec<serde_json::Value> =
        serde_json::from_slice(&metrics_found.body).expect("metrics discovery json");
    assert!(
        metrics_names
            .iter()
            .any(|node| node["path"] == "golden.gauge.cpu")
    );

    let expand = dispatch(
        "/metrics/expand",
        &QueryParams::parse("query=golden.gauge.*"),
        &state,
    );
    assert_eq!(expand.status, 200);
    let expand_json: serde_json::Value = serde_json::from_slice(&expand.body).expect("expand json");
    assert!(
        expand_json["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "golden.gauge.cpu")
    );

    let text = state.metrics.as_ref().render();
    assert!(text.contains(
        "brownfield_graphite_api_http_requests_total{method=\"GET\",route=\"render\",status=\"200\"}"
    ));
    assert!(text.contains(
        "brownfield_graphite_api_render_function_requests_total{function=\"seriesByTag\"} 1"
    ));
    assert!(
        text.contains(
            "brownfield_graphite_api_render_function_requests_total{function=\"other\"} 0"
        )
    );
    assert!(text.contains("brownfield_graphite_api_query_errors_total{route=\"find\"} 0"));
    assert!(text.contains("brownfield_graphite_api_clickhouse_queries_total"));
    assert!(text.contains("brownfield_graphite_api_clickhouse_query_rows_total"));
    assert!(text.contains("brownfield_graphite_api_clickhouse_query_duration_seconds_count"));
    assert!(
        text.contains("brownfield_graphite_api_build_info{component=\"graphite-api\",version=\"")
    );

    let health = dispatch("/readyz", &QueryParams::default(), &state);
    assert_eq!(health.status, 200);

    // Graphite-web always reports the implicit `name` tag, even for untagged series.
    let plain = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=golden.gauge.cpu&from={}&until={}&now={}",
            BASE - 60,
            BASE + 120,
            NOW
        )),
        &state,
    );
    let plain_json: serde_json::Value = serde_json::from_slice(&plain.body).expect("json");
    let tags = plain_json[0]["tags"].as_object().unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags["name"], "golden.gauge.cpu");
}

#[test]
fn tag_autocomplete_endpoints_match_grafana_and_graphite_web_shapes() {
    let (url, _log) = spawn_mock_clickhouse();
    let state = build_state(&url);

    // Exact request graphite-web's RemoteFinder makes for Grafana's Graphite
    // datasource tag fetch: must be 200 JSON, never 404.
    let tags = dispatch(
        "/tags/autoComplete/tags",
        &QueryParams::parse("tagPrefix=&limit=5000&local=1"),
        &state,
    );
    assert_eq!(
        tags.status,
        200,
        "body: {}",
        String::from_utf8_lossy(&tags.body)
    );
    assert_eq!(tags.content_type, "application/json");
    let payload: serde_json::Value = serde_json::from_slice(&tags.body).expect("tags json");
    assert_eq!(payload, serde_json::json!(["host", "name", "region"]));

    let prefixed = dispatch(
        "/tags/autoComplete/tags",
        &QueryParams::parse("tagPrefix=ho&limit=5000&local=1"),
        &state,
    );
    let payload: serde_json::Value = serde_json::from_slice(&prefixed.body).expect("tags json");
    assert_eq!(payload, serde_json::json!(["host"]));

    let by_expr = dispatch(
        "/tags/autoComplete/tags",
        &QueryParams::parse("expr=name=gold.tagged.cpu&limit=5000&local=1"),
        &state,
    );
    let payload: serde_json::Value = serde_json::from_slice(&by_expr.body).expect("tags json");
    assert_eq!(payload, serde_json::json!(["host", "region"]));

    let by_expr_array = dispatch(
        "/tags/autoComplete/tags",
        &QueryParams::parse("expr[]=name=gold.tagged.cpu&limit=5000"),
        &state,
    );
    let payload: serde_json::Value =
        serde_json::from_slice(&by_expr_array.body).expect("tags json");
    assert_eq!(payload, serde_json::json!(["host", "region"]));

    // Empty result is a valid JSON array, not 404.
    let empty_tags = dispatch(
        "/tags/autoComplete/tags",
        &QueryParams::parse("expr=name=gold.missing&limit=5000&local=1"),
        &state,
    );
    assert_eq!(empty_tags.status, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&empty_tags.body).unwrap(),
        serde_json::json!([])
    );

    let values = dispatch(
        "/tags/autoComplete/values",
        &QueryParams::parse("tag=host&limit=5000&local=1"),
        &state,
    );
    assert_eq!(
        values.status,
        200,
        "{}",
        String::from_utf8_lossy(&values.body)
    );
    let payload: serde_json::Value = serde_json::from_slice(&values.body).expect("values json");
    assert_eq!(payload, serde_json::json!(["web1", "web2"]));

    let prefixed_values = dispatch(
        "/tags/autoComplete/values",
        &QueryParams::parse("tag=host&valuePrefix=web1&limit=5000&local=1"),
        &state,
    );
    let payload: serde_json::Value =
        serde_json::from_slice(&prefixed_values.body).expect("values json");
    assert_eq!(payload, serde_json::json!(["web1"]));

    let values_by_expr = dispatch(
        "/tags/autoComplete/values",
        &QueryParams::parse("expr=name=gold.tagged.cpu&tag=host&limit=5000&local=1"),
        &state,
    );
    let payload: serde_json::Value =
        serde_json::from_slice(&values_by_expr.body).expect("values json");
    assert_eq!(payload, serde_json::json!(["web1", "web2"]));

    let missing_tag = dispatch(
        "/tags/autoComplete/values",
        &QueryParams::parse("limit=5000&local=1"),
        &state,
    );
    assert_eq!(missing_tag.status, 400);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&missing_tag.body).unwrap(),
        serde_json::json!({"error": "no tag specified"})
    );

    // Real HTTP: POST form-encoded bodies and non-GET/POST methods (405).
    let state = Arc::new(state);
    let api = spawn_api_server(state);
    let posted_tags: String = ureq::post(&format!("{api}/tags/autoComplete/tags"))
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string("tagPrefix=&limit=5000&local=1")
        .expect("POST tags autocomplete")
        .into_string()
        .expect("POST tags body");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&posted_tags).unwrap(),
        serde_json::json!(["host", "name", "region"])
    );
    let posted_values: String = ureq::post(&format!("{api}/tags/autoComplete/values"))
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string("expr=name=gold.tagged.cpu&tag=host&limit=5000")
        .expect("POST values autocomplete")
        .into_string()
        .expect("POST values body");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&posted_values).unwrap(),
        serde_json::json!(["web1", "web2"])
    );
    match ureq::put(&format!("{api}/tags/autoComplete/tags"))
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string("tagPrefix=&limit=5000")
    {
        Err(ureq::Error::Status(code, _)) => assert_eq!(code, 405),
        other => panic!("expected 405 for PUT tags autocomplete, got {other:?}"),
    }
}

fn spawn_api_server(state: Arc<AppState>) -> String {
    let server = Server::http("127.0.0.1:0").expect("bind API server");
    let addr = server.server_addr().to_ip().expect("socket address");
    thread::spawn(move || {
        for request in server.incoming_requests() {
            graphite_api::http::handle_request(request, &state);
        }
    });
    format!("http://{addr}")
}

#[test]
fn readyz_probes_configured_table_and_fails_on_errors_and_recovers() {
    let (url, log, fault) = spawn_fault_injectable_clickhouse();
    let state = build_state(&url);
    let render_params = QueryParams::parse(&format!(
        "target=golden.gauge.cpu&from={}&until={}&format=json&now={}",
        BASE - 60,
        BASE + 120,
        NOW
    ));

    let ready = dispatch("/readyz", &QueryParams::default(), &state);
    assert_eq!(
        ready.status,
        200,
        "body: {}",
        String::from_utf8_lossy(&ready.body)
    );
    assert_eq!(dispatch("/render", &render_params, &state).status, 200);
    {
        let logged = log.lock().unwrap();
        assert!(
            logged.iter().any(|(_, body)| body.trim() == "SELECT 1"),
            "connectivity probe was not sent: {logged:?}"
        );
        assert!(
            logged
                .iter()
                .any(|(_, body)| body.trim() == "SELECT 1 FROM `graphite`.`metrics` LIMIT 0"),
            "configured table probe was not sent: {logged:?}"
        );
    }

    for (fault_mode, expected_fragment) in [
        (TableProbeFault::MissingTable, "Unknown table"),
        (TableProbeFault::UnreadableTable, "ACCESS_DENIED"),
        (TableProbeFault::AuthFailure, "Authentication failed"),
    ] {
        *fault.lock().unwrap() = fault_mode;

        let ready = dispatch("/readyz", &QueryParams::default(), &state);
        assert_eq!(
            ready.status,
            503,
            "{fault_mode:?}: body {}",
            String::from_utf8_lossy(&ready.body)
        );

        let render = dispatch("/render", &render_params, &state);
        assert_eq!(
            render.status,
            503,
            "{fault_mode:?}: body {}",
            String::from_utf8_lossy(&render.body)
        );
        let render_body = String::from_utf8_lossy(&render.body);
        assert!(
            render_body.contains(expected_fragment),
            "{fault_mode:?}: expected {expected_fragment:?} in {render_body}"
        );

        *fault.lock().unwrap() = TableProbeFault::None;
        let recovered = dispatch("/readyz", &QueryParams::default(), &state);
        assert_eq!(
            recovered.status,
            200,
            "recovery after {fault_mode:?}: body {}",
            String::from_utf8_lossy(&recovered.body)
        );
        let recovered_render = dispatch("/render", &render_params, &state);
        assert_eq!(
            recovered_render.status,
            200,
            "render recovery after {fault_mode:?}: body {}",
            String::from_utf8_lossy(&recovered_render.body)
        );
    }
}

#[test]
fn real_http_server_round_trip() {
    let (clickhouse_url, _log) = spawn_mock_clickhouse();
    let state = Arc::new(build_state(&clickhouse_url));
    let api = spawn_api_server(state.clone());

    let health: String = ureq::get(&format!("{api}/healthz"))
        .call()
        .expect("healthz")
        .into_string()
        .expect("healthz body");
    assert_eq!(health, "ok\n");

    let render = ureq::get(&format!(
        "{api}/render?target=scale(golden.gauge.cpu,2)&from={}&until={}&now={}",
        BASE - 60,
        BASE + 120,
        NOW
    ))
    .call()
    .expect("render");
    assert_eq!(
        render.header("Content-Type"),
        Some("application/json"),
        "content type"
    );
    let body = render.into_string().expect("render body");
    let payload: serde_json::Value = serde_json::from_str(&body).expect("render json");
    assert_eq!(payload[0]["target"], "scale(golden.gauge.cpu,2)");
    let values: Vec<f64> = payload[0]["datapoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point[0].as_f64().unwrap())
        .collect();
    assert_eq!(values, vec![40.0, 48.0, 56.0]);

    // `/metrics` on the API port is Graphite discovery when PROMETHEUS_ADDR is set.
    let missing_metrics = ureq::get(&format!("{api}/metrics")).call();
    match missing_metrics {
        Err(ureq::Error::Status(code, _)) => assert_eq!(code, 400),
        other => panic!("expected 400 for discovery without query, got {other:?}"),
    }
    let discovery = ureq::get(&format!("{api}/metrics?query=golden.gauge.*&format=json"))
        .call()
        .expect("metrics discovery")
        .into_string()
        .expect("discovery body");
    assert!(
        discovery.contains("golden.gauge.cpu"),
        "discovery: {discovery}"
    );

    let metrics = state.metrics.as_ref().render();
    assert!(
        metrics.contains(
            "brownfield_graphite_api_http_requests_total{method=\"GET\",route=\"render\",status=\"200\"} 1"
        ),
        "request counter: {metrics}"
    );
    assert!(
        metrics.contains(
            "brownfield_graphite_api_http_request_duration_seconds_count{method=\"GET\",route=\"render\"} 1"
        ),
        "duration histogram: {metrics}"
    );
    assert!(
        metrics.contains("brownfield_graphite_api_query_errors_total{route=\"find\"} 1"),
        "query errors: {metrics}"
    );

    let missing = ureq::get(&format!("{api}/nope")).call();
    match missing {
        Err(ureq::Error::Status(code, _)) => assert_eq!(code, 404),
        other => panic!("expected 404, got {other:?}"),
    }
}

#[test]
fn render_edges_match_oracle_window_rules_and_normalize_non_finite_values() {
    let (url, _log) = spawn_mock_clickhouse();
    let state = build_state(&url);

    // A zero-width window is an error in both pinned oracles.
    let empty = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=golden.gauge.cpu&from={BASE}&until={BASE}&format=json&now={NOW}"
        )),
        &state,
    );
    assert_eq!(empty.status, 400);

    // Reversed bounds query the same window as ordered bounds.
    let forward = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=golden.gauge.cpu&from={}&until={}&format=json&now={}",
            BASE - 60,
            BASE + 120,
            NOW
        )),
        &state,
    );
    let reversed = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=golden.gauge.cpu&from={}&until={}&format=json&now={}",
            BASE + 120,
            BASE - 60,
            NOW
        )),
        &state,
    );
    assert_eq!(forward.status, 200);
    assert_eq!(reversed.status, 200);
    assert_eq!(forward.body, reversed.body);

    // Stored +Infinity normalizes to null instead of failing the query.
    let infinite = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=edge.inf&from={}&until={}&format=json&now={}",
            BASE - 60,
            BASE + 60,
            NOW
        )),
        &state,
    );
    assert_eq!(
        infinite.status,
        200,
        "body: {}",
        String::from_utf8_lossy(&infinite.body)
    );
    let payload: serde_json::Value = serde_json::from_slice(&infinite.body).expect("json");
    assert_eq!(payload[0]["target"], "edge.inf");
    let values: Vec<Option<f64>> = payload[0]["datapoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point[0].as_f64())
        .collect();
    assert_eq!(values, vec![Some(1.0), None]);
}

type RenderedSeries = (String, Vec<(i64, Option<f64>)>);

fn render_points(reply: &graphite_api::http::Reply) -> Vec<RenderedSeries> {
    assert_eq!(
        reply.status,
        200,
        "body: {}",
        String::from_utf8_lossy(&reply.body)
    );
    let payload: serde_json::Value = serde_json::from_slice(&reply.body).expect("json");
    payload
        .as_array()
        .expect("series array")
        .iter()
        .map(|series| {
            let points = series["datapoints"]
                .as_array()
                .expect("datapoints")
                .iter()
                .map(|point| (point[1].as_i64().expect("timestamp"), point[0].as_f64()))
                .collect();
            (
                series["target"].as_str().expect("target").to_string(),
                points,
            )
        })
        .collect()
}

#[test]
fn render_grid_alignment_matches_pinned_oracles() {
    let (url, _log) = spawn_mock_clickhouse();
    let state = build_state(&url);

    // Leading nulls from the aligned grid start after `from`.
    let gap = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=adv.gap&from={BASE}&until={}&format=json&now={NOW}",
            BASE + 300
        )),
        &state,
    );
    let gap_points = render_points(&gap);
    assert_eq!(gap_points.len(), 1);
    assert_eq!(gap_points[0].0, "adv.gap");
    assert_eq!(
        gap_points[0].1,
        vec![
            (BASE + 60, None),
            (BASE + 120, None),
            (BASE + 180, Some(5.0)),
            (BASE + 240, Some(7.0)),
            (BASE + 300, None),
        ]
    );

    for (target, expected) in [
        (
            "keepLastValue(adv.gap)",
            vec![
                (BASE + 60, None),
                (BASE + 120, None),
                (BASE + 180, Some(5.0)),
                (BASE + 240, Some(7.0)),
                (BASE + 300, Some(7.0)),
            ],
        ),
        (
            "transformNull(adv.gap,-1)",
            vec![
                (BASE + 60, Some(-1.0)),
                (BASE + 120, Some(-1.0)),
                (BASE + 180, Some(5.0)),
                (BASE + 240, Some(7.0)),
                (BASE + 300, Some(-1.0)),
            ],
        ),
    ] {
        let reply = dispatch(
            "/render",
            &QueryParams::parse(&format!(
                "target={target}&from={BASE}&until={}&format=json&now={NOW}",
                BASE + 300
            )),
            &state,
        );
        let points = render_points(&reply);
        assert_eq!(points.len(), 1, "{target}");
        assert_eq!(points[0].1, expected, "{target}");
    }

    // An existing series over an empty-data window returns the oracle's
    // single null datapoint at the collapsed aligned slot.
    let empty = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=adv.full&from={}&until={}&format=json&now={NOW}",
            BASE + 250,
            BASE + 290
        )),
        &state,
    );
    let empty_points = render_points(&empty);
    assert_eq!(empty_points.len(), 1);
    assert_eq!(empty_points[0].0, "adv.full");
    assert_eq!(empty_points[0].1, vec![(BASE + 300, None)]);

    // Summarize buckets span the aligned grid, including empty and trailing
    // null buckets.
    for (target, expected_name, expected) in [
        (
            "summarize(adv.full,\"2min\",\"sum\")",
            "summarize(adv.full, \"2min\", \"sum\")",
            vec![
                (BASE, Some(1.0)),
                (BASE + 120, Some(5.0)),
                (BASE + 240, Some(4.0)),
                (BASE + 360, None),
            ],
        ),
        (
            "summarize(adv.gap,\"2min\",\"sum\")",
            "summarize(adv.gap, \"2min\", \"sum\")",
            vec![
                (BASE, None),
                (BASE + 120, Some(5.0)),
                (BASE + 240, Some(7.0)),
                (BASE + 360, None),
            ],
        ),
        (
            "summarize(adv.full,\"1min\",\"sum\")",
            "summarize(adv.full, \"1min\", \"sum\")",
            vec![
                (BASE + 60, Some(1.0)),
                (BASE + 120, Some(2.0)),
                (BASE + 180, Some(3.0)),
                (BASE + 240, Some(4.0)),
                (BASE + 300, None),
                (BASE + 360, None),
            ],
        ),
    ] {
        let reply = dispatch(
            "/render",
            &QueryParams::parse(&format!(
                "target={target}&from={BASE}&until={}&format=json&now={NOW}",
                BASE + 300
            )),
            &state,
        );
        let points = render_points(&reply);
        assert_eq!(points.len(), 1, "{target}");
        assert_eq!(points[0].0, expected_name);
        assert_eq!(points[0].1, expected, "{target}");
    }

    // A window entirely beyond the retention guard returns no series.
    let old = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=adv.full&from={}&until={}&format=json&now={NOW}",
            BASE - 108_000,
            BASE - 86_400
        )),
        &state,
    );
    let old_points = render_points(&old);
    assert!(old_points.is_empty());

    // MAX_RANGE_SECONDS still rejects a request larger than the cap even
    // though retention clipping would shrink the effective grid.
    let too_wide = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=adv.full&from={}&until={NOW}&format=json&now={NOW}",
            NOW - 60 * 24 * 3600
        )),
        &state,
    );
    assert_eq!(too_wide.status, 400);
    assert!(
        String::from_utf8_lossy(&too_wide.body).contains("MAX_RANGE_SECONDS"),
        "body: {}",
        String::from_utf8_lossy(&too_wide.body)
    );
}

#[test]
fn render_scale_and_offset_names_use_graphite_g_formatting() {
    let (url, _log) = spawn_mock_clickhouse();
    let state = build_state(&url);
    for (target, expected) in [
        (
            "scale(golden.gauge.cpu,1000000)",
            "scale(golden.gauge.cpu,1e+06)",
        ),
        (
            "offset(golden.gauge.cpu,0.000001)",
            "offset(golden.gauge.cpu,1e-06)",
        ),
    ] {
        let reply = dispatch(
            "/render",
            &QueryParams::parse(&format!(
                "target={target}&from={}&until={}&format=json&now={}",
                BASE - 60,
                BASE + 120,
                NOW
            )),
            &state,
        );
        assert_eq!(reply.status, 200);
        let payload: serde_json::Value = serde_json::from_slice(&reply.body).expect("json");
        assert_eq!(payload[0]["target"], expected);
    }

    // Graphite-web records the numeric argument in the series tags map.
    let tagged = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=scale(golden.gauge.cpu,1000000)&from={}&until={}&format=json&now={}",
            BASE - 60,
            BASE + 120,
            NOW
        )),
        &state,
    );
    let payload: serde_json::Value = serde_json::from_slice(&tagged.body).expect("json");
    assert_eq!(payload[0]["tags"]["name"], "golden.gauge.cpu");
    assert_eq!(payload[0]["tags"]["scale"], "1000000.0");

    // Function names are case-sensitive, matching Graphite's registry.
    let upper = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=SCALE(golden.gauge.cpu,2)&from={}&until={}&format=json&now={}",
            BASE - 60,
            BASE + 120,
            NOW
        )),
        &state,
    );
    assert_eq!(upper.status, 400);

    // Graphite's offset units require `min`, not `m`.
    let bad_unit = dispatch(
        "/render",
        &QueryParams::parse(&format!(
            "target=golden.gauge.cpu&from=-60m&until=-50min&format=json&now={}",
            BASE + 3600
        )),
        &state,
    );
    assert_eq!(bad_unit.status, 400);
}
