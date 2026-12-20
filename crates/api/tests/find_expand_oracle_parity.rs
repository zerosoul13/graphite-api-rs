//! Oracle parity tests for `/metrics/find` and `/metrics/expand`.
//!
//! Replays the request -> response JSON cases in
//! `fixtures/oracle/metrics-find-expand.json`, generated from the pinned
//! graphite-api v1.1.3 (`00a0e5bae2c03b9b824b6e22341525ef7ee0a91c`) oracle by
//! `scripts/generate_find_expand_parity.py`, against a mock ClickHouse catalog
//! seeded with the same metric names and timestamps.
//!
//! The fixture covers only behavior defined by graphite-api 1.1.3 (`treejson`
//! and `completer` formats). Additive extensions beyond 1.1.3 (`json`,
//! `nodelist`, `msgpack`, and nodelist `position`) are covered separately below.

use graphite_api::config::Config;
use graphite_api::http::{AppState, QueryParams, dispatch};
use graphite_api::metrics::ApiMetrics;
use graphite_api::query::ClickHouseSource;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use tiny_http::{Header, Response, Server};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/oracle/metrics-find-expand.json")
}

struct SeedMetric {
    name: String,
    min_ts: i64,
    max_ts: i64,
}

fn load_fixture() -> (Value, Vec<SeedMetric>) {
    let raw = std::fs::read_to_string(fixture_path()).expect("read oracle parity fixture");
    let value: Value = serde_json::from_str(&raw).expect("parse oracle parity fixture");
    let mut metrics: BTreeMap<String, SeedMetric> = BTreeMap::new();
    for metric in value["seed"].as_array().expect("seed array") {
        let name = metric["name"].as_str().expect("seed name").to_string();
        let points = metric["points"].as_array().expect("seed points");
        let min_ts = points
            .iter()
            .map(|point| point[0].as_i64().expect("seed timestamp"))
            .min()
            .expect("seed points");
        let max_ts = points
            .iter()
            .map(|point| point[0].as_i64().expect("seed timestamp"))
            .max()
            .expect("seed points");
        metrics.insert(
            name.clone(),
            SeedMetric {
                name,
                min_ts,
                max_ts,
            },
        );
    }
    (value, metrics.into_values().collect())
}

fn spawn_seeded_clickhouse(metrics: &[SeedMetric]) -> String {
    let server = Server::http("127.0.0.1:0").expect("bind mock ClickHouse");
    let addr = server.server_addr().to_ip().expect("socket address");
    let mut metadata = String::new();
    for metric in metrics {
        metadata.push_str(&format!(
            "{}\t{}\t{}\n",
            metric.name, metric.min_ts, metric.max_ts
        ));
    }
    thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let response_body = if body.contains("SELECT 1") {
                "1\n".to_string()
            } else if body.contains("GROUP BY metric") {
                metadata.clone()
            } else {
                String::new()
            };
            let header = Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap();
            let _ = request.respond(Response::from_string(response_body).with_header(header));
        }
    });
    format!("http://{addr}")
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

fn json_equal(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Number(left), Value::Number(right)) => {
            if left.as_i64().is_some() && right.as_i64().is_some() {
                left.as_i64() == right.as_i64()
            } else {
                left.as_f64() == right.as_f64()
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left, right)| json_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right.get(key).is_some_and(|other| json_equal(value, other))
                })
        }
        _ => false,
    }
}

#[test]
fn metrics_find_and_expand_match_pinned_graphite_api_oracle() {
    let (fixture, seed) = load_fixture();
    assert_eq!(fixture["oracle"]["version"], "1.1.3");
    assert_eq!(
        fixture["oracle"]["commit"],
        "00a0e5bae2c03b9b824b6e22341525ef7ee0a91c"
    );
    let url = spawn_seeded_clickhouse(&seed);
    let state = build_state(&url);
    let cases = fixture["cases"].as_array().expect("cases array");
    assert!(!cases.is_empty());
    for case in cases {
        let id = case["id"].as_str().expect("case id");
        let endpoint = case["endpoint"].as_str().expect("case endpoint");
        let query = case["query"].as_str().expect("case query");
        let params = QueryParams::parse(query);
        let reply = dispatch(endpoint, &params, &state);
        let body_text = String::from_utf8_lossy(&reply.body).to_string();
        assert_eq!(
            reply.status,
            case["status"].as_u64().expect("case status") as u16,
            "{id}: status mismatch, body={body_text}"
        );
        let expected_content_type = case["content_type"].as_str().expect("content type");
        assert_eq!(
            reply.content_type, expected_content_type,
            "{id}: content type mismatch"
        );
        if let Some(jsonp) = case.get("jsonp").and_then(Value::as_str) {
            let prefix = format!("{jsonp}(");
            assert!(
                body_text.starts_with(&prefix) && body_text.ends_with(')'),
                "{id}: expected JSONP wrapper {prefix}...), got {body_text}"
            );
            let inner = &body_text[prefix.len()..body_text.len() - 1];
            let actual: Value = serde_json::from_str(inner).expect("parse JSONP payload");
            let expected = &case["body"];
            assert!(
                json_equal(expected, &actual),
                "{id}: JSONP payload mismatch\n expected: {expected}\n actual:   {actual}"
            );
        } else if reply.content_type == "application/json" {
            let actual: Value = serde_json::from_str(&body_text).unwrap_or_else(|error| {
                panic!("{id}: invalid JSON response: {error}: {body_text}")
            });
            let expected = &case["body"];
            assert!(
                json_equal(expected, &actual),
                "{id}: response mismatch\n expected: {expected}\n actual:   {actual}"
            );
        } else {
            assert_eq!(
                &Value::String(body_text),
                &case["body"],
                "{id}: body mismatch"
            );
        }
    }
}

#[test]
fn msgpack_find_extension_keeps_graphite_web_shape() {
    let (_, seed) = load_fixture();
    let url = spawn_seeded_clickhouse(&seed);
    let state = build_state(&url);
    let params = QueryParams::parse("query=test.*&format=msgpack");
    let reply = dispatch("/metrics/find", &params, &state);
    assert_eq!(reply.status, 200);
    assert_eq!(reply.content_type, "application/x-msgpack");
    let nodes: Vec<Value> = rmp_serde::from_slice(&reply.body).expect("msgpack find response");
    assert_eq!(nodes.len(), 3);
    let branch = nodes
        .iter()
        .find(|node| node["path"] == "test.bar")
        .expect("branch node");
    assert_eq!(branch["is_leaf"], false);
    assert!(branch.get("intervals").is_none() || branch["intervals"].is_null());
    let leaf = nodes
        .iter()
        .find(|node| node["path"] == "test.foo")
        .expect("leaf node");
    assert_eq!(leaf["is_leaf"], true);
    assert_eq!(
        leaf["intervals"],
        serde_json::json!([[1_700_000_040_i64, 1_700_000_160_i64]])
    );
}

#[test]
fn post_v113_discovery_extensions_remain_supported() {
    let (_, seed) = load_fixture();
    let url = spawn_seeded_clickhouse(&seed);
    let state = build_state(&url);

    let json_params = QueryParams::parse("query=test.*&format=json");
    let json_reply = dispatch("/metrics/find", &json_params, &state);
    assert_eq!(json_reply.status, 200);
    assert_eq!(json_reply.content_type, "application/json");
    let nodes: Value = serde_json::from_slice(&json_reply.body).expect("json find response");
    let leaf = nodes
        .as_array()
        .expect("json node array")
        .iter()
        .find(|node| node["path"] == "test.foo")
        .expect("leaf node");
    assert_eq!(leaf["is_leaf"], true);
    assert_eq!(
        leaf["intervals"],
        serde_json::json!([{ "start": 1_700_000_040_i64, "end": 1_700_000_160_i64 }])
    );

    let nodelist_params = QueryParams::parse("query=*.*.*&format=nodelist&position=0");
    let nodelist_reply = dispatch("/metrics/find", &nodelist_params, &state);
    assert_eq!(nodelist_reply.status, 200);
    let nodelist: Value =
        serde_json::from_slice(&nodelist_reply.body).expect("nodelist find response");
    assert_eq!(
        nodelist["nodes"],
        serde_json::json!(["gold", "golden", "test"])
    );

    let invalid_position = QueryParams::parse("query=test.*&format=nodelist&position=z");
    assert_eq!(
        dispatch("/metrics/find", &invalid_position, &state).status,
        400
    );
    // 1.1.3 ignores `position` for its own formats.
    let ignored_position = QueryParams::parse("query=test.*&format=completer&position=z");
    assert_eq!(
        dispatch("/metrics/find", &ignored_position, &state).status,
        200
    );
}
