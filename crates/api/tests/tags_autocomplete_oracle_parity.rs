//! Oracle parity tests for `/tags/autoComplete/tags` and
//! `/tags/autoComplete/values`.
//!
//! Replays the request -> response cases in
//! `fixtures/oracle/tags-autocomplete.json`, generated from the pinned
//! graphite-web 1.1.10 tag views/TagDB by
//! `scripts/generate_tags_oracle_parity.py`, against a mock ClickHouse catalog
//! seeded with the same canonical metric names.

use graphite_api::config::Config;
use graphite_api::http::AppState;
use graphite_api::metrics::ApiMetrics;
use graphite_api::query::ClickHouseSource;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use tiny_http::{Header, Response, Server};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/oracle/tags-autocomplete.json")
}

fn spawn_seeded_clickhouse(metadata: String) -> String {
    let server = Server::http("127.0.0.1:0").expect("bind mock ClickHouse");
    let addr = server.server_addr().to_ip().expect("socket address");
    thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let response_body = if body.contains("GROUP BY metric") {
                metadata.clone()
            } else if body.contains("SELECT 1") {
                "1\n".to_string()
            } else {
                String::new()
            };
            let header = Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap();
            let _ = request.respond(Response::from_string(response_body).with_header(header));
        }
    });
    format!("http://{addr}")
}

fn build_state(clickhouse_url: &str) -> Arc<AppState> {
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
    Arc::new(AppState::new(config, source, metrics))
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

fn response_parts(response: ureq::Response) -> (u16, String, String) {
    let status = response.status();
    let content_type = response.header("Content-Type").unwrap_or("").to_string();
    let body = response.into_string().expect("response body");
    (status, content_type, body)
}

fn request(method: &str, api: &str, path: &str, query: &str) -> (u16, String, String) {
    if method == "POST" {
        let target = format!("{api}{path}");
        match ureq::post(&target)
            .set("Content-Type", "application/x-www-form-urlencoded")
            .send_string(query)
        {
            Ok(response) => response_parts(response),
            Err(ureq::Error::Status(_, response)) => response_parts(response),
            Err(error) => panic!("POST {target} failed: {error}"),
        }
    } else {
        let target = if query.is_empty() {
            format!("{api}{path}")
        } else {
            format!("{api}{path}?{query}")
        };
        match ureq::get(&target).call() {
            Ok(response) => response_parts(response),
            Err(ureq::Error::Status(_, response)) => response_parts(response),
            Err(error) => panic!("GET {target} failed: {error}"),
        }
    }
}

#[test]
fn tags_autocomplete_matches_pinned_graphite_web_oracle() {
    let raw = std::fs::read_to_string(fixture_path()).expect("read tags parity fixture");
    let fixture: Value = serde_json::from_str(&raw).expect("parse tags parity fixture");
    assert_eq!(fixture["oracle"], "graphite-web 1.1.10");

    let mut metadata = String::new();
    for seed in fixture["seed"].as_array().expect("seed array") {
        metadata.push_str(&format!(
            "{}\t{}\t{}\n",
            seed["name"].as_str().expect("seed name"),
            seed["min_ts"].as_i64().expect("seed min_ts"),
            seed["max_ts"].as_i64().expect("seed max_ts"),
        ));
    }
    let state = build_state(&spawn_seeded_clickhouse(metadata));
    let api = spawn_api_server(state);

    let cases = fixture["cases"].as_array().expect("cases array");
    assert!(!cases.is_empty());
    for case in cases {
        let id = case["id"].as_str().expect("case id");
        let method = case["method"].as_str().expect("case method");
        let path = case["path"].as_str().expect("case path");
        let query = case["query"].as_str().unwrap_or("");
        let expected_status = case["status"].as_u64().expect("case status") as u16;
        let expected = &case["body"];

        let (status, content_type, body) = request(method, &api, path, query);
        assert_eq!(status, expected_status, "{id}: body {body}");
        assert!(
            content_type.starts_with("application/json"),
            "{id}: content type {content_type:?}"
        );
        let actual: Value = serde_json::from_str(&body)
            .unwrap_or_else(|error| panic!("{id}: invalid JSON body {body:?}: {error}"));
        assert_eq!(&actual, expected, "{id}: JSON response mismatch");
    }
}
