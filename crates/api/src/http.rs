//! HTTP surface for the Graphite API.
//!
//! Routes:
//!
//! - `GET /render` — Graphite render (`target`, `from`, `until`, `format`,
//!   `maxDataPoints`, optional `now`)
//! - `GET /metrics/find` — metric discovery (`query`/`q`, `format`)
//! - `GET /metrics/expand` — expanded metric list
//! - `GET /metrics/index.json` — all metric names
//! - `GET /metrics` — Graphite metric discovery (equivalent to `/metrics/find`)
//! - `GET /version` — API version string
//! - `GET /healthz`, `GET /readyz` — liveness and ClickHouse readiness
//!
//! Prometheus instrumentation is served from the dedicated listener configured
//! by `PROMETHEUS_ADDR` (contract: `0.0.0.0:9112`) at `/metrics`, `/health`,
//! and `/healthz`. When `PROMETHEUS_ADDR` is empty the first-slice behaviour is
//! retained and Prometheus exposition is served on `http_addr/metrics`; the
//! shared Brownfield metrics contract requires the dedicated listener so that
//! Graphite's own `/metrics` discovery path is never shadowed.
//!
//! `POST` with `application/x-www-form-urlencoded` is accepted for `/render`
//! and `/metrics/find`, matching Graphite-web's render API.

use crate::config::Config;
use crate::functions::Evaluator;
use crate::metrics::ApiMetrics;
use crate::query::MetricSource;
use crate::series::{FindNode, Series, Window, align_window, find_nodes, now_unix, resolve_time};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::Instant;
use tiny_http::{Header, Method, Request, Response, Server};
use url::form_urlencoded;

pub struct AppState {
    pub config: Config,
    pub source: Arc<dyn MetricSource>,
    pub metrics: Arc<ApiMetrics>,
}

impl AppState {
    pub fn new(config: Config, source: Arc<dyn MetricSource>, metrics: Arc<ApiMetrics>) -> Self {
        Self {
            config,
            source,
            metrics,
        }
    }
}

#[derive(Default)]
pub struct QueryParams {
    pairs: Vec<(String, String)>,
}

impl QueryParams {
    pub fn parse(query: &str) -> Self {
        let pairs = form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        Self { pairs }
    }

    pub fn extend(&mut self, other: QueryParams) {
        self.pairs.extend(other.pairs);
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    pub fn get_all(&self, key: &str) -> Vec<&str> {
        self.pairs
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
            .collect()
    }
}

pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn text(status: u16, content_type: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type,
            body: body.into().into_bytes(),
        }
    }

    pub fn bytes(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type,
            body,
        }
    }

    pub fn error(status: u16, message: impl AsRef<str>) -> Self {
        let body = serde_json::json!({"error": message.as_ref()}).to_string();
        Self {
            status,
            content_type: "application/json",
            body: body.into_bytes(),
        }
    }
}

#[derive(Serialize)]
struct FindJsonNode {
    path: String,
    is_leaf: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    intervals: Vec<IntervalJson>,
}

#[derive(Serialize)]
struct IntervalJson {
    start: i64,
    end: i64,
}

#[derive(Serialize)]
struct FindMsgpackNode {
    path: String,
    is_leaf: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    intervals: Vec<[i64; 2]>,
}

#[derive(Serialize)]
struct MsgpackSeries<'a> {
    name: &'a str,
    #[serde(rename = "pathExpression")]
    path_expression: &'a str,
    start: i64,
    end: i64,
    step: u64,
    values: &'a [Option<f64>],
    tags: &'a BTreeMap<String, String>,
}

#[derive(Serialize)]
struct JsonSeries {
    target: String,
    datapoints: Vec<(Option<f64>, i64)>,
    tags: BTreeMap<String, String>,
}

/// Bind `config.http_addr` (and the dedicated Prometheus listener when
/// configured) and serve requests until the process exits.
pub fn serve(state: Arc<AppState>) -> Result<(), String> {
    if !state.config.prometheus_addr.trim().is_empty() {
        let prometheus_server = Server::http(&state.config.prometheus_addr).map_err(|error| {
            format!(
                "failed to bind Prometheus server on {}: {error}",
                state.config.prometheus_addr
            )
        })?;
        eprintln!(
            "graphite-api: Prometheus metrics on http://{}",
            state.config.prometheus_addr
        );
        let metrics = state.metrics.clone();
        thread::spawn(move || serve_prometheus(prometheus_server, metrics));
    }
    let server = Server::http(&state.config.http_addr).map_err(|error| {
        format!(
            "failed to bind HTTP server on {}: {error}",
            state.config.http_addr
        )
    })?;
    eprintln!(
        "graphite-api: listening on http://{}",
        state.config.http_addr
    );
    for request in server.incoming_requests() {
        handle_request(request, &state);
    }
    Ok(())
}

fn serve_prometheus(server: Server, metrics: Arc<ApiMetrics>) {
    for request in server.incoming_requests() {
        let method = method_name(request.method());
        let path = request.url().split('?').next().unwrap_or("/");
        let (status, content_type, body) = prometheus_reply(method, path, &metrics);
        let header = Header::from_bytes("Content-Type", content_type)
            .unwrap_or_else(|_| Header::from_bytes("Content-Type", "text/plain").unwrap());
        let response = Response::from_string(body)
            .with_status_code(status)
            .with_header(header);
        let _ = request.respond(response);
    }
}

/// Reply for the dedicated Prometheus/health listener.
pub fn prometheus_reply(
    method: &str,
    path: &str,
    metrics: &ApiMetrics,
) -> (u16, &'static str, String) {
    if matches!(method, "GET" | "HEAD") {
        match path {
            "/metrics" => (
                200,
                "text/plain; version=0.0.4; charset=utf-8",
                metrics.render(),
            ),
            "/health" | "/healthz" => (200, "text/plain; charset=utf-8", "ok\n".to_string()),
            _ => (404, "text/plain; charset=utf-8", "not found\n".to_string()),
        }
    } else {
        (
            405,
            "text/plain; charset=utf-8",
            "method not allowed\n".to_string(),
        )
    }
}

pub fn handle_request(mut request: Request, state: &AppState) {
    let started = Instant::now();
    let method = request.method().clone();
    let full_url = request.url().to_string();
    let (raw_path, query) = match full_url.split_once('?') {
        Some((path, query)) => (path, query),
        None => (full_url.as_str(), ""),
    };
    let path = normalized_path(raw_path);
    let route = route_name(path);

    let mut params = QueryParams::parse(query);
    let reply = if method == Method::Post {
        let content_type = header_value(&request, "content-type").unwrap_or_default();
        let mut body = String::new();
        match request.as_reader().read_to_string(&mut body) {
            Ok(_) => {
                if content_type
                    .to_ascii_lowercase()
                    .starts_with("application/x-www-form-urlencoded")
                {
                    params.extend(QueryParams::parse(&body));
                }
                dispatch(path, &params, state)
            }
            Err(error) => Reply::error(400, format!("failed to read request body: {error}")),
        }
    } else {
        dispatch(path, &params, state)
    };

    let header = Header::from_bytes("Content-Type", reply.content_type)
        .unwrap_or_else(|_| Header::from_bytes("Content-Type", "text/plain").unwrap());
    let response = Response::from_data(reply.body)
        .with_status_code(reply.status)
        .with_header(header);
    if let Err(error) = request.respond(response) {
        eprintln!("graphite-api: failed to send response: {error}");
    }
    state.metrics.observe_http(
        method_name(&method),
        route,
        reply.status,
        started.elapsed().as_secs_f64(),
    );
}

fn method_name(method: &Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Head => "HEAD",
        Method::Post => "POST",
        Method::Options => "OPTIONS",
        _ => "other",
    }
}

fn header_value(request: &Request, name: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|header| {
            header
                .field
                .as_str()
                .as_bytes()
                .eq_ignore_ascii_case(name.as_bytes())
        })
        .map(|header| header.value.as_str().to_string())
}

fn normalized_path(raw_path: &str) -> &str {
    let trimmed = raw_path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

fn route_name(path: &str) -> &'static str {
    match path {
        "/render" => "render",
        "/metrics" | "/metrics/find" => "find",
        "/metrics/expand" => "expand",
        "/metrics/index.json" => "index",
        "/version" => "version",
        "/" => "root",
        _ => "other",
    }
}

pub fn dispatch(path: &str, params: &QueryParams, state: &AppState) -> Reply {
    match path {
        "/healthz" => Reply::text(200, "text/plain; charset=utf-8", "ok\n"),
        "/readyz" => {
            if state.source.ping() {
                Reply::text(200, "text/plain; charset=utf-8", "ready\n")
            } else {
                Reply::text(503, "text/plain; charset=utf-8", "clickhouse unavailable\n")
            }
        }
        "/metrics" if state.config.prometheus_addr.trim().is_empty() => Reply::text(
            200,
            "text/plain; version=0.0.4; charset=utf-8",
            state.metrics.render(),
        ),
        "/metrics" | "/metrics/find" => handle_find(params, state),
        "/metrics/expand" => handle_expand(params, state),
        "/metrics/index.json" => handle_index(state),
        "/version" => Reply::text(
            200,
            "text/plain; charset=utf-8",
            format!("{}\n", env!("CARGO_PKG_VERSION")),
        ),
        "/render" => handle_render(params, state),
        _ => Reply::error(404, "not found"),
    }
}

fn handle_find(params: &QueryParams, state: &AppState) -> Reply {
    let query = match params.get("query").or_else(|| params.get("q")) {
        Some(query) => query,
        None => return Reply::error(400, "missing required query parameter"),
    };
    let metadata = {
        let mut evaluator = Evaluator::with_profile(
            state.source.as_ref(),
            state.metrics.as_ref(),
            state.config.profile,
        );
        match evaluator.metric_catalog() {
            Ok(catalog) => catalog.canonical_meta(),
            Err(error) => return Reply::error(503, error),
        }
    };
    let nodes: Vec<FindNode> = find_nodes(&metadata, query);
    let format = params.get("format").unwrap_or("json").to_ascii_lowercase();
    match format.as_str() {
        "json" => {
            let payload: Vec<FindJsonNode> = nodes
                .into_iter()
                .map(|node| FindJsonNode {
                    path: node.path,
                    is_leaf: node.is_leaf,
                    intervals: node
                        .intervals
                        .into_iter()
                        .map(|[start, end]| IntervalJson { start, end })
                        .collect(),
                })
                .collect();
            encode_json(200, &payload)
        }
        "msgpack" => {
            let payload: Vec<FindMsgpackNode> = nodes
                .into_iter()
                .map(|node| FindMsgpackNode {
                    path: node.path,
                    is_leaf: node.is_leaf,
                    intervals: node.intervals,
                })
                .collect();
            match rmp_serde::to_vec_named(&payload) {
                Ok(bytes) => Reply::bytes(200, "application/x-msgpack", bytes),
                Err(error) => Reply::error(500, format!("failed to encode msgpack: {error}")),
            }
        }
        other => Reply::error(
            400,
            format!("unsupported find format `{other}`; supported: json, msgpack"),
        ),
    }
}

fn handle_expand(params: &QueryParams, state: &AppState) -> Reply {
    let queries = params.get_all("query");
    if queries.is_empty() {
        return Reply::error(400, "missing required query parameter");
    }
    let metadata = {
        let mut evaluator = Evaluator::with_profile(
            state.source.as_ref(),
            state.metrics.as_ref(),
            state.config.profile,
        );
        match evaluator.metric_catalog() {
            Ok(catalog) => catalog.canonical_meta(),
            Err(error) => return Reply::error(503, error),
        }
    };
    let mut results: Vec<String> = Vec::new();
    for query in queries {
        for node in find_nodes(&metadata, query) {
            if node.is_leaf {
                results.push(node.path);
            }
        }
    }
    encode_json(200, &serde_json::json!({ "results": results }))
}

fn handle_index(state: &AppState) -> Reply {
    let metadata = {
        let mut evaluator = Evaluator::with_profile(
            state.source.as_ref(),
            state.metrics.as_ref(),
            state.config.profile,
        );
        match evaluator.metric_catalog() {
            Ok(catalog) => catalog.canonical_meta(),
            Err(error) => return Reply::error(503, error),
        }
    };
    let names: Vec<String> = metadata.into_iter().map(|metric| metric.name).collect();
    encode_json(200, &names)
}

fn handle_render(params: &QueryParams, state: &AppState) -> Reply {
    let targets = params.get_all("target");
    if targets.is_empty() {
        return Reply::error(400, "missing required target parameter");
    }
    let now = now_unix();
    let reference_now = match params.get("now") {
        Some(value) => match resolve_time(value, now) {
            Ok(value) => value,
            Err(error) => return Reply::error(400, error),
        },
        None => now,
    };
    let from_expr = params.get("from").unwrap_or("-1h");
    let until_expr = params.get("until").unwrap_or("now");
    let from = match resolve_time(from_expr, reference_now) {
        Ok(value) => value,
        Err(error) => return Reply::error(400, error),
    };
    let mut until = match resolve_time(until_expr, reference_now) {
        Ok(value) => value,
        Err(error) => return Reply::error(400, error),
    };
    // Contract DROP-TIME-03: future-dated samples must never be visible
    // through render queries, regardless of whether ingest stored them.
    if until > reference_now {
        until = reference_now;
    }
    if until <= from {
        return encode_json(200, &Vec::<JsonSeries>::new());
    }
    let max_data_points = match params.get("maxDataPoints") {
        Some(value) => match value.parse::<u64>() {
            Ok(parsed) => Some(parsed),
            Err(_) => return Reply::error(400, "maxDataPoints must be a non-negative integer"),
        },
        None => None,
    };
    // `maxDataPoints` is a render-stage consolidation (graphite-web
    // renderViewJson), not a query-grid step. Evaluate targets on the normal
    // grid and consolidate the JSON output afterwards.
    let window = match align_window(
        from,
        until,
        state.config.default_step_seconds,
        None,
        state.config.max_range_seconds,
    ) {
        Ok(window) => window,
        Err(error) => return Reply::error(400, error),
    };

    let format = params.get("format").unwrap_or("json").to_ascii_lowercase();
    if !matches!(format.as_str(), "json" | "msgpack" | "csv") {
        return Reply::error(
            400,
            format!("unsupported render format `{format}`; supported: json, msgpack, csv"),
        );
    }

    let mut evaluator = Evaluator::with_profile(
        state.source.as_ref(),
        state.metrics.as_ref(),
        state.config.profile,
    );
    let mut all_series = Vec::new();
    for target in targets {
        match evaluator.evaluate(target, window) {
            Ok(series) => all_series.extend(series),
            Err(error) => {
                let status = if error.starts_with("ClickHouse") {
                    503
                } else {
                    400
                };
                return Reply::error(status, format!("{target}: {error}"));
            }
        }
    }
    // graphite-web's RemoteReader fetches raw series with `local=1`/`noCache=1`
    // and evaluates Graphite functions locally. Its storage abstraction expects
    // series aligned to the requested grid with leading nulls, which it trims
    // when serializing the final render. Direct Graphite API clients keep the
    // contract DROP-API-02 first-in-window-sample start.
    if is_graphite_web_fetch(params) {
        pad_leading_nulls(&mut all_series, window);
    }

    match format.as_str() {
        "msgpack" => {
            let payload: Vec<MsgpackSeries<'_>> = all_series
                .iter()
                .map(|series| MsgpackSeries {
                    name: &series.name,
                    path_expression: &series.path_expr,
                    start: series.start,
                    end: series.end,
                    step: series.step,
                    values: &series.values,
                    tags: &series.tags,
                })
                .collect();
            match rmp_serde::to_vec_named(&payload) {
                Ok(bytes) => Reply::bytes(200, "application/x-msgpack", bytes),
                Err(error) => Reply::error(500, format!("failed to encode msgpack: {error}")),
            }
        }
        "csv" => Reply::text(200, "text/csv; charset=utf-8", render_csv(&all_series)),
        _ => {
            let consolidated = max_data_points
                .filter(|value| *value > 0)
                .map(|max| crate::consolidate::json_datapoints(&all_series, max));
            let payload: Vec<JsonSeries> = all_series
                .iter()
                .enumerate()
                .map(|(index, series)| JsonSeries {
                    target: series.name.clone(),
                    datapoints: match &consolidated {
                        Some(datapoints) => datapoints[index].clone(),
                        None => series
                            .values
                            .iter()
                            .enumerate()
                            .map(|(index, value)| {
                                (*value, series.start + index as i64 * series.step as i64)
                            })
                            .collect(),
                    },
                    tags: series.tags.clone(),
                })
                .collect();
            encode_json(200, &payload)
        }
    }
}

fn is_graphite_web_fetch(params: &QueryParams) -> bool {
    params.get("noCache") == Some("1") || params.get("local") == Some("1")
}

/// Extend each series backwards to the first grid slot after `from` with
/// `null` values, for graphite-web remote-storage compatibility.
fn pad_leading_nulls(series: &mut [Series], window: Window) {
    let pad_start = window.from + window.step as i64;
    for item in series.iter_mut() {
        if item.step == 0 || item.start <= pad_start {
            continue;
        }
        let delta = (item.start - pad_start) as u64;
        if !delta.is_multiple_of(item.step) {
            continue;
        }
        let missing = (delta / item.step) as usize;
        if item.values.len() + missing > crate::series::MAX_DATA_POINTS {
            continue;
        }
        let mut values = vec![None; missing];
        values.extend_from_slice(&item.values);
        item.values = values;
        item.start = pad_start;
    }
}

fn encode_json<T: Serialize>(status: u16, value: &T) -> Reply {
    match serde_json::to_vec(value) {
        Ok(bytes) => Reply::bytes(status, "application/json", bytes),
        Err(error) => Reply::error(500, format!("failed to encode JSON: {error}")),
    }
}

fn render_csv(series: &[Series]) -> String {
    if series.is_empty() {
        return "Target\n".into();
    }
    let first = &series[0];
    let mut out = String::from("Target");
    for index in 0..first.values.len() {
        out.push(',');
        out.push_str(&(first.start + index as i64 * first.step as i64).to_string());
    }
    out.push('\n');
    for item in series {
        out.push_str(&csv_field(&item.name));
        for value in &item.values {
            out.push(',');
            if let Some(value) = value {
                out.push_str(&value.to_string());
            }
        }
        out.push('\n');
    }
    out
}

fn csv_field(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::PointRow;
    use crate::series::MetricMeta;

    struct EmptySource;

    impl MetricSource for EmptySource {
        fn metric_meta(&self) -> Result<Vec<MetricMeta>, String> {
            Ok(Vec::new())
        }

        fn fetch_points(
            &self,
            _names: &[String],
            _start: i64,
            _end: i64,
        ) -> Result<Vec<PointRow>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn normalizes_paths_and_query_params() {
        assert_eq!(normalized_path("/render/"), "/render");
        assert_eq!(normalized_path("/"), "/");
        let params = QueryParams::parse("target=a&target=b&from=-1h&format=msgpack");
        assert_eq!(params.get("from"), Some("-1h"));
        assert_eq!(params.get_all("target"), vec!["a", "b"]);
    }

    #[test]
    fn csv_quotes_names_with_commas() {
        let series = vec![Series::new(
            "sumSeries(a,b)".into(),
            "sumSeries(a,b)".into(),
            60,
            180,
            60,
            vec![Some(1.0), None],
            BTreeMap::new(),
        )];
        let csv = render_csv(&series);
        assert_eq!(csv, "Target,60,120\n\"sumSeries(a,b)\",1,\n");
    }

    #[test]
    fn dispatches_health_metrics_and_errors() {
        let config = Config {
            clickhouse_url: "http://127.0.0.1:8123".into(),
            database: "graphite".into(),
            table: "metrics".into(),
            user: "brownfield".into(),
            password: "brownfield-demo".into(),
            http_addr: "127.0.0.1:0".into(),
            prometheus_addr: "127.0.0.1:0".into(),
            default_step_seconds: 60,
            max_range_seconds: 86_400,
            profile: crate::config::ApiProfile::GraphiteWeb,
        };
        let metrics = Arc::new(ApiMetrics::new());
        let state = AppState::new(config, Arc::new(EmptySource), metrics);
        let params = QueryParams::default();
        assert_eq!(dispatch("/healthz", &params, &state).status, 200);
        assert_eq!(dispatch("/readyz", &params, &state).status, 200);
        // With a dedicated Prometheus listener configured, `/metrics` on the
        // Graphite port is Graphite discovery and requires `query`.
        assert_eq!(dispatch("/metrics", &params, &state).status, 400);
        let metrics_query = QueryParams::parse("query=golden.*");
        assert_eq!(dispatch("/metrics", &metrics_query, &state).status, 200);
        assert_eq!(dispatch("/version", &params, &state).status, 200);
        assert_eq!(dispatch("/unknown", &params, &state).status, 404);
        assert_eq!(dispatch("/render", &params, &state).status, 400);
        let find = QueryParams::parse("query=golden.*");
        assert_eq!(dispatch("/metrics/find", &find, &state).status, 200);
        assert_eq!(dispatch("/metrics/index.json", &params, &state).status, 200);
        assert_eq!(dispatch("/metrics/expand", &find, &state).status, 200);
        let padded = pad_leading_nulls_for_test(
            vec![Series::new(
                "golden.gauge.cpu".into(),
                "golden.gauge.cpu".into(),
                120,
                300,
                60,
                vec![Some(1.0), Some(2.0), Some(3.0)],
                BTreeMap::new(),
            )],
            0,
            300,
            60,
        );
        assert_eq!(padded[0].start, 60);
        assert_eq!(
            padded[0].values,
            vec![None, Some(1.0), Some(2.0), Some(3.0)]
        );
        let graphite_web_params =
            QueryParams::parse("target=golden.gauge.cpu&from=0&until=300&noCache=1&local=1");
        assert!(is_graphite_web_fetch(&graphite_web_params));
        assert!(!is_graphite_web_fetch(&QueryParams::parse(
            "target=golden.gauge.cpu&from=0"
        )));
        let future = QueryParams::parse("target=golden.gauge.cpu&from=4000000000&until=4000000100");
        let future_reply = dispatch("/render", &future, &state);
        assert_eq!(future_reply.status, 200);
        assert_eq!(String::from_utf8_lossy(&future_reply.body), "[]");
        // Prometheus listener responses use the contract exposition format.
        let (status, content_type, body) =
            prometheus_reply("GET", "/metrics", state.metrics.as_ref());
        assert_eq!(status, 200);
        assert_eq!(content_type, "text/plain; version=0.0.4; charset=utf-8");
        assert!(body.contains("brownfield_graphite_api_build_info"));
        assert_eq!(
            prometheus_reply("GET", "/healthz", state.metrics.as_ref()).0,
            200
        );
        assert_eq!(
            prometheus_reply("POST", "/metrics", state.metrics.as_ref()).0,
            405
        );
        assert_eq!(route_name("/metrics"), "find");
        assert_eq!(route_name("/metrics/find"), "find");
        assert_eq!(route_name("/metrics/expand"), "expand");
        assert_eq!(route_name("/metrics/index.json"), "index");
        assert_eq!(route_name("/version"), "version");
        assert_eq!(route_name("/"), "root");
    }

    fn pad_leading_nulls_for_test(
        mut series: Vec<Series>,
        from: i64,
        until: i64,
        step: u64,
    ) -> Vec<Series> {
        pad_leading_nulls(&mut series, Window { from, until, step });
        series
    }
}
