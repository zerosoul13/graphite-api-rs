//! HTTP surface for the Graphite API.
//!
//! Routes:
//!
//! - `GET /render` — Graphite render (`target`, `from`, `until`, `format`,
//!   `maxDataPoints`, optional `now`)
//! - `GET /metrics/find` — metric discovery (`query`, `format=treejson` default;
//!   graphite-api 1.1.3 parity plus the msgpack `RemoteFinder` extension)
//! - `GET /metrics/expand` — expanded metric list (`query`, `leavesOnly`,
//!   `groupByExpr`)
//! - `GET /tags/autoComplete/tags` — Graphite-web tag autocomplete
//!   (`tagPrefix`, `limit`, repeated `expr`/`expr[]`, `local`)
//! - `GET /tags/autoComplete/values` — Graphite-web tag value autocomplete
//!   (`tag`, `valuePrefix`, `limit`, repeated `expr`/`expr[]`, `local`)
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
//! `POST` with `application/x-www-form-urlencoded` is accepted for `/render`,
//! `/metrics/find`, and the `/tags/autoComplete/*` endpoints; other methods on
//! the tag endpoints return `405`, matching Graphite-web.

use crate::config::Config;
use crate::functions::Evaluator;
use crate::metrics::ApiMetrics;
use crate::query::MetricSource;
use crate::series::{
    FindNode, MetricCatalog, MetricMeta, Series, align_window, find_nodes, now_unix, resolve_time,
};
use crate::tags::{self, TagError};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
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
struct FindMsgpackNode {
    path: String,
    is_leaf: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    intervals: Option<Vec<[i64; 2]>>,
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
    let tag_autocomplete = matches!(
        path,
        "/tags/autoComplete/tags" | "/tags/autoComplete/values"
    );
    let reply = if tag_autocomplete && !matches!(method, Method::Get | Method::Post | Method::Head)
    {
        Reply::text(405, "text/plain; charset=utf-8", "")
    } else if method == Method::Post {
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
        "/tags/autoComplete/tags" => handle_auto_complete_tags(params, state),
        "/tags/autoComplete/values" => handle_auto_complete_values(params, state),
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

/// Parse an integer the way Python's `int()` does for the parameter shapes
/// graphite-api accepts (surrounding whitespace and digit-separating `_`).
fn parse_python_int(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (sign, rest) = match trimmed.as_bytes()[0] {
        b'+' => ("", &trimmed[1..]),
        b'-' => ("-", &trimmed[1..]),
        _ => ("", trimmed),
    };
    if rest.is_empty() {
        return None;
    }
    let mut digits = String::new();
    let mut previous_underscore = false;
    for character in rest.chars() {
        if character == '_' {
            if digits.is_empty() || previous_underscore {
                return None;
            }
            previous_underscore = true;
            continue;
        }
        if !character.is_ascii_digit() {
            return None;
        }
        digits.push(character);
        previous_underscore = false;
    }
    if digits.is_empty() || previous_underscore {
        return None;
    }
    format!("{sign}{digits}").parse::<i64>().ok()
}

/// `jsonify` equivalent from graphite-api: compact JSON, optional JSONP
/// callback wrapper when a non-empty `jsonp` parameter is present.
fn jsonify<T: Serialize>(status: u16, value: &T, params: &QueryParams) -> Reply {
    match serde_json::to_string(value) {
        Ok(body) => match params.get("jsonp").filter(|value| !value.is_empty()) {
            Some(callback) => Reply::text(status, "text/javascript", format!("{callback}({body})")),
            None => Reply::text(status, "application/json", body),
        },
        Err(error) => Reply::error(500, format!("failed to encode JSON: {error}")),
    }
}

fn node_name(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or("")
}

fn catalog_meta(state: &AppState) -> Result<Vec<MetricMeta>, Reply> {
    let mut evaluator = Evaluator::with_profile(
        state.source.as_ref(),
        state.metrics.as_ref(),
        state.config.profile,
    );
    match evaluator.metric_catalog() {
        Ok(catalog) => Ok(catalog.canonical_meta()),
        Err(error) => Err(Reply::error(503, error)),
    }
}

fn handle_find(params: &QueryParams, state: &AppState) -> Reply {
    let mut errors = serde_json::Map::new();
    let wildcards = match params.get("wildcards") {
        None => 0,
        Some(raw) => match parse_python_int(raw) {
            Some(value) => value,
            None => {
                errors.insert("wildcards".into(), serde_json::json!("must be 0 or 1."));
                0
            }
        },
    };
    let from_time = match params.get("from") {
        None => -1,
        Some(raw) => match parse_python_int(raw) {
            Some(value) => value,
            None => {
                errors.insert(
                    "from".into(),
                    serde_json::json!("must be an epoch timestamp."),
                );
                -1
            }
        },
    };
    let until_time = match params.get("until") {
        None => -1,
        Some(raw) => match parse_python_int(raw) {
            Some(value) => value,
            None => {
                errors.insert(
                    "until".into(),
                    serde_json::json!("must be an epoch timestamp."),
                );
                -1
            }
        },
    };
    let format = params.get("format").unwrap_or("treejson").to_string();
    // graphite-api 1.1.3 accepts only `treejson` and `completer`. `nodelist`
    // and `json` are additive post-1.1.3 extensions, and `msgpack` is an
    // additive extension consumed by graphite-web's RemoteFinder
    // (`CLUSTER_SERVERS = ["...?format=msgpack"]`).
    let format_supported = matches!(
        format.as_str(),
        "treejson" | "completer" | "nodelist" | "json" | "msgpack"
    );
    if !format_supported {
        errors.insert(
            "format".into(),
            serde_json::json!(format!("unrecognized format: \"{format}\".")),
        );
    }
    // graphite-api 1.1.3 ignores `position` on `/metrics/find`; keep validation
    // only for the additive `nodelist` extension that consumes it.
    let position = match params.get("position") {
        None => -1,
        Some(raw) => match parse_python_int(raw) {
            Some(value) => value,
            None => {
                if format == "nodelist" {
                    errors.insert("position".into(), serde_json::json!("must be an integer,"));
                }
                -1
            }
        },
    };
    let query = params.get("query");
    if query.is_none() {
        errors.insert(
            "query".into(),
            serde_json::json!("this parameter is required."),
        );
    }
    if !errors.is_empty() {
        return jsonify(400, &serde_json::json!({ "errors": errors }), params);
    }
    // graphite-api validates `from`/`until` but its Whisper finder does not
    // filter nodes by them (intervals carry the time range instead).
    let _ = (from_time, until_time);
    let query = query.unwrap_or("");
    let metadata = match catalog_meta(state) {
        Ok(metadata) => metadata,
        Err(reply) => return reply,
    };
    let mut matches: Vec<FindNode> = find_nodes(&metadata, query);
    matches.sort_by(|left, right| node_name(&left.path).cmp(node_name(&right.path)));
    let base_path = if query.contains('.') {
        format!(
            "{}.",
            query.rsplit_once('.').map(|(head, _)| head).unwrap_or("")
        )
    } else {
        String::new()
    };
    let wildcards_enabled = wildcards != 0;
    match format.as_str() {
        "treejson" => {
            let mut results: Vec<serde_json::Value> = Vec::new();
            if matches.len() > 1 && wildcards_enabled {
                let has_branch = matches.iter().any(|node| !node.is_leaf);
                results.push(json_tree_node("*", &format!("{base_path}*"), !has_branch));
            }
            let mut found: BTreeSet<String> = BTreeSet::new();
            let mut branches = Vec::new();
            let mut leaves = Vec::new();
            for node in &matches {
                let name = node_name(&node.path);
                if !found.insert(name.to_string()) {
                    continue;
                }
                let entry = json_tree_node(name, &format!("{base_path}{name}"), node.is_leaf);
                if node.is_leaf {
                    leaves.push(entry);
                } else {
                    branches.push(entry);
                }
            }
            results.extend(branches);
            results.extend(leaves);
            // graphite-api's treejson path bypasses jsonify (and ignores jsonp).
            encode_json(200, &results)
        }
        "completer" => {
            let mut results: Vec<serde_json::Value> = Vec::new();
            for node in &matches {
                let name = node_name(&node.path);
                let path = if node.is_leaf {
                    node.path.clone()
                } else {
                    format!("{}.", node.path)
                };
                results.push(serde_json::json!({
                    "path": path,
                    "name": name,
                    "is_leaf": if node.is_leaf { 1 } else { 0 },
                }));
            }
            if results.len() > 1 && wildcards_enabled {
                results.push(serde_json::json!({ "name": "*" }));
            }
            jsonify(200, &serde_json::json!({ "metrics": results }), params)
        }
        "nodelist" => {
            let mut found: BTreeSet<String> = BTreeSet::new();
            for node in &matches {
                let parts: Vec<&str> = node.path.split('.').collect();
                let length = parts.len() as i64;
                let index = if position < 0 {
                    length + position
                } else {
                    position
                };
                if index < 0 || index >= length {
                    return Reply::text(
                        500,
                        "text/plain; charset=utf-8",
                        format!("index out of range: position {position}"),
                    );
                }
                found.insert(parts[index as usize].to_string());
            }
            jsonify(200, &serde_json::json!({ "nodes": found }), params)
        }
        "json" => {
            let mut payload: Vec<serde_json::Value> = matches
                .iter()
                .map(|node| {
                    let intervals: Vec<serde_json::Value> = if node.is_leaf {
                        node.intervals
                            .iter()
                            .map(|[start, end]| serde_json::json!({ "start": start, "end": end }))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    serde_json::json!({
                        "path": node.path,
                        "is_leaf": node.is_leaf,
                        "intervals": intervals,
                    })
                })
                .collect();
            payload.sort_by(|left, right| {
                left["path"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(right["path"].as_str().unwrap_or(""))
            });
            jsonify(200, &payload, params)
        }
        "msgpack" => {
            let payload: Vec<FindMsgpackNode> = matches
                .iter()
                .map(|node| FindMsgpackNode {
                    path: node.path.clone(),
                    is_leaf: node.is_leaf,
                    intervals: node.is_leaf.then(|| node.intervals.clone()),
                })
                .collect();
            match rmp_serde::to_vec_named(&payload) {
                Ok(bytes) => Reply::bytes(200, "application/x-msgpack", bytes),
                Err(error) => Reply::error(500, format!("failed to encode msgpack: {error}")),
            }
        }
        _ => unreachable!("validated find format"),
    }
}

fn json_tree_node(text: &str, id: &str, is_leaf: bool) -> serde_json::Value {
    if is_leaf {
        serde_json::json!({
            "text": text,
            "id": id,
            "allowChildren": 0,
            "expandable": 0,
            "leaf": 1,
        })
    } else {
        serde_json::json!({
            "text": text,
            "id": id,
            "allowChildren": 1,
            "expandable": 1,
            "leaf": 0,
        })
    }
}

fn handle_expand(params: &QueryParams, state: &AppState) -> Reply {
    let mut errors = serde_json::Map::new();
    let group_by_expr = match params.get("groupByExpr") {
        None => 0,
        Some(raw) => match parse_python_int(raw) {
            Some(value) => value,
            None => {
                errors.insert("groupByExpr".into(), serde_json::json!("must be 0 or 1."));
                0
            }
        },
    };
    let leaves_only = match params.get("leavesOnly") {
        None => 0,
        Some(raw) => match parse_python_int(raw) {
            Some(value) => value,
            None => {
                errors.insert("leavesOnly".into(), serde_json::json!("must be 0 or 1."));
                0
            }
        },
    };
    let queries = params.get_all("query");
    if queries.is_empty() {
        errors.insert(
            "query".into(),
            serde_json::json!("this parameter is required."),
        );
    }
    if !errors.is_empty() {
        return jsonify(400, &serde_json::json!({ "errors": errors }), params);
    }
    let metadata = match catalog_meta(state) {
        Ok(metadata) => metadata,
        Err(reply) => return reply,
    };
    let mut query_order: Vec<String> = Vec::new();
    let mut grouped: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for query in &queries {
        if !grouped.contains_key(*query) {
            query_order.push((*query).to_string());
        }
        let entry = grouped.entry((*query).to_string()).or_default();
        for node in find_nodes(&metadata, query) {
            if node.is_leaf || leaves_only == 0 {
                entry.insert(node.path);
            }
        }
    }
    if group_by_expr != 0 {
        let mut results = serde_json::Map::new();
        for query in query_order {
            let values: Vec<String> = grouped
                .remove(&query)
                .unwrap_or_default()
                .into_iter()
                .collect();
            results.insert(query, serde_json::json!(values));
        }
        jsonify(200, &serde_json::json!({ "results": results }), params)
    } else {
        let mut union: BTreeSet<String> = BTreeSet::new();
        for values in grouped.values() {
            union.extend(values.iter().cloned());
        }
        let results: Vec<String> = union.into_iter().collect();
        jsonify(200, &serde_json::json!({ "results": results }), params)
    }
}

fn load_catalog(state: &AppState) -> Result<Arc<MetricCatalog>, Reply> {
    let mut evaluator = Evaluator::with_profile(
        state.source.as_ref(),
        state.metrics.as_ref(),
        state.config.profile,
    );
    match evaluator.metric_catalog() {
        Ok(catalog) => Ok(Arc::clone(catalog)),
        Err(error) => Err(Reply::error(503, error)),
    }
}

/// graphite-web's tag views read `expr` first and fall back to `expr[]` only
/// when no `expr` parameter is present.
fn tag_autocomplete_exprs(params: &QueryParams) -> Vec<String> {
    let expr = params.get_all("expr");
    let selected = if expr.is_empty() {
        params.get_all("expr[]")
    } else {
        expr
    };
    selected.into_iter().map(str::to_string).collect()
}

fn tag_autocomplete_reply(result: Result<Vec<String>, TagError>) -> Reply {
    match result {
        Ok(values) => encode_json(200, &values),
        Err(error) => Reply::error(400, error.message),
    }
}

fn handle_auto_complete_tags(params: &QueryParams, state: &AppState) -> Reply {
    let catalog = match load_catalog(state) {
        Ok(catalog) => catalog,
        Err(reply) => return reply,
    };
    let exprs = tag_autocomplete_exprs(params);
    let tag_prefix = params.get("tagPrefix").unwrap_or("");
    tag_autocomplete_reply(tags::auto_complete_tags(
        &catalog,
        &exprs,
        tag_prefix,
        params.get("limit"),
    ))
}

fn handle_auto_complete_values(params: &QueryParams, state: &AppState) -> Reply {
    let tag = params.get("tag").unwrap_or("");
    if tag.is_empty() {
        return Reply::error(400, "no tag specified");
    }
    let catalog = match load_catalog(state) {
        Ok(catalog) => catalog,
        Err(reply) => return reply,
    };
    let exprs = tag_autocomplete_exprs(params);
    let value_prefix = params.get("valuePrefix").unwrap_or("");
    tag_autocomplete_reply(tags::auto_complete_values(
        &catalog,
        &exprs,
        tag,
        value_prefix,
        params.get("limit"),
    ))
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
    let raw_from = match resolve_time(from_expr, reference_now) {
        Ok(value) => value,
        Err(error) => return Reply::error(400, error),
    };
    let raw_until = match resolve_time(until_expr, reference_now) {
        Ok(value) => value,
        Err(error) => return Reply::error(400, error),
    };
    // Both pinned oracles reject a zero-width window with HTTP 400 and swap
    // reversed bounds before querying.
    if raw_from == raw_until {
        return Reply::error(400, "Invalid empty time range");
    }
    let mut from = raw_from.min(raw_until);
    let mut until = raw_from.max(raw_until);
    // Contract DROP-TIME-03: future-dated samples must never be visible
    // through render queries, regardless of whether ingest stored them.
    if until > reference_now {
        until = reference_now;
    }
    if until <= from {
        return encode_json(200, &Vec::<JsonSeries>::new());
    }
    // Enforce MAX_RANGE_SECONDS on the requested window before retention
    // clipping shrinks it; an oversized request is still rejected with 400.
    if until - from > state.config.max_range_seconds {
        return Reply::error(
            400,
            format!(
                "requested range {}s exceeds MAX_RANGE_SECONDS {}s",
                until - from,
                state.config.max_range_seconds
            ),
        );
    }
    // Whisper fetch bounds: a window entirely beyond retention returns no
    // data, and a window crossing the retention boundary is clipped to it.
    let oldest = reference_now.saturating_sub(state.config.retention_seconds);
    if until < oldest {
        return encode_json(200, &Vec::<JsonSeries>::new());
    }
    if from < oldest {
        from = oldest;
    }
    let max_data_points = match params.get("maxDataPoints") {
        Some(value) => match value.parse::<u64>() {
            Ok(parsed) => Some(parsed),
            Err(_) => return Reply::error(400, "maxDataPoints must be a non-negative integer"),
        },
        None => None,
    };
    let window = match align_window(
        from,
        until,
        state.config.default_step_seconds,
        max_data_points,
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
    let evaluate_started = Instant::now();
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
    crate::trace_timing("evaluate", evaluate_started.elapsed());
    let encode_started = Instant::now();
    let reply = match format.as_str() {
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
            let payload: Vec<JsonSeries> = all_series
                .iter()
                .map(|series| JsonSeries {
                    target: series.name.clone(),
                    datapoints: series
                        .values
                        .iter()
                        .enumerate()
                        .map(|(index, value)| {
                            (*value, series.start + index as i64 * series.step as i64)
                        })
                        .collect(),
                    tags: series.tags.clone(),
                })
                .collect();
            encode_json(200, &payload)
        }
    };
    crate::trace_timing("encode", encode_started.elapsed());
    reply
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
            retention_seconds: 86_400,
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
}
