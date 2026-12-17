//! Native Prometheus instrumentation for the Graphite API.
//!
//! Metric names follow the shared Brownfield metric contract used by the demo
//! stack and its dashboards:
//!
//! - `brownfield_graphite_api_http_requests_total{route}`
//! - `brownfield_graphite_api_http_responses_total{status}`
//! - `brownfield_graphite_api_http_errors_total`
//! - `brownfield_graphite_api_http_request_duration_seconds` (histogram)
//! - `brownfield_graphite_api_render_function_requests_total{function}`
//! - `brownfield_graphite_api_clickhouse_queries_total`
//! - `brownfield_graphite_api_clickhouse_query_errors_total`
//! - `brownfield_graphite_api_clickhouse_query_rows_total`
//! - `brownfield_graphite_api_clickhouse_query_duration_seconds` (histogram)
//! - `brownfield_graphite_api_build_info`
//!
//! There is no response cache in this slice, so no cache hit/miss metrics are
//! exported.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

pub struct Histogram {
    buckets: [AtomicU64; BUCKETS.len()],
    sum_micros: AtomicU64,
    count: AtomicU64,
}

impl Histogram {
    fn new() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            sum_micros: AtomicU64::new(0),
            count: AtomicU64::new(0),
        }
    }

    pub fn observe(&self, seconds: f64) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_micros.fetch_add(
            (seconds.max(0.0) * 1_000_000.0).round() as u64,
            Ordering::Relaxed,
        );
        for (index, bound) in BUCKETS.iter().enumerate() {
            if seconds <= *bound {
                self.buckets[index].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn render(&self, name: &str, help: &str, out: &mut String) {
        out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} histogram\n"));
        for (index, bound) in BUCKETS.iter().enumerate() {
            out.push_str(&format!(
                "{name}_bucket{{le=\"{bound}\"}} {}\n",
                self.buckets[index].load(Ordering::Relaxed)
            ));
        }
        let count = self.count.load(Ordering::Relaxed);
        out.push_str(&format!("{name}_bucket{{le=\"+Inf\"}} {count}\n"));
        out.push_str(&format!(
            "{name}_sum {}\n{name}_count {count}\n",
            self.sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0
        ));
    }
}

pub struct ApiMetrics {
    render_requests: AtomicU64,
    find_requests: AtomicU64,
    index_requests: AtomicU64,
    other_requests: AtomicU64,
    http_errors: AtomicU64,
    clickhouse_queries: AtomicU64,
    clickhouse_query_errors: AtomicU64,
    clickhouse_query_rows: AtomicU64,
    render_functions: Mutex<HashMap<String, u64>>,
    http_statuses: Mutex<HashMap<u16, u64>>,
    request_duration: Histogram,
    clickhouse_query_duration: Histogram,
}

impl ApiMetrics {
    pub fn new() -> Self {
        Self {
            render_requests: AtomicU64::new(0),
            find_requests: AtomicU64::new(0),
            index_requests: AtomicU64::new(0),
            other_requests: AtomicU64::new(0),
            http_errors: AtomicU64::new(0),
            clickhouse_queries: AtomicU64::new(0),
            clickhouse_query_errors: AtomicU64::new(0),
            clickhouse_query_rows: AtomicU64::new(0),
            render_functions: Mutex::new(HashMap::new()),
            http_statuses: Mutex::new(HashMap::new()),
            request_duration: Histogram::new(),
            clickhouse_query_duration: Histogram::new(),
        }
    }

    pub fn inc_route(&self, route: &str) {
        match route {
            "render" => self.render_requests.fetch_add(1, Ordering::Relaxed),
            "metrics_find" => self.find_requests.fetch_add(1, Ordering::Relaxed),
            "metrics_index" => self.index_requests.fetch_add(1, Ordering::Relaxed),
            _ => self.other_requests.fetch_add(1, Ordering::Relaxed),
        };
    }

    pub fn inc_http_error(&self) {
        self.http_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_status(&self, status: u16) {
        if let Ok(mut statuses) = self.http_statuses.lock() {
            *statuses.entry(status).or_insert(0) += 1;
        }
    }

    pub fn observe_request(&self, seconds: f64) {
        self.request_duration.observe(seconds);
    }

    pub fn inc_function(&self, function: &str) {
        if let Ok(mut functions) = self.render_functions.lock() {
            *functions.entry(function.to_string()).or_insert(0) += 1;
        }
    }

    pub fn observe_clickhouse_query(&self, rows: usize, seconds: f64, ok: bool) {
        self.clickhouse_queries.fetch_add(1, Ordering::Relaxed);
        if ok {
            self.clickhouse_query_rows
                .fetch_add(rows as u64, Ordering::Relaxed);
        } else {
            self.clickhouse_query_errors.fetch_add(1, Ordering::Relaxed);
        }
        self.clickhouse_query_duration.observe(seconds);
    }

    pub fn render_function_count(&self, function: &str) -> u64 {
        self.render_functions
            .lock()
            .ok()
            .and_then(|map| map.get(function).copied())
            .unwrap_or(0)
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        push_counter_header(
            &mut out,
            "brownfield_graphite_api_http_requests_total",
            "HTTP requests handled by the Graphite API, by route.",
        );
        for (route, value) in [
            ("render", self.render_requests.load(Ordering::Relaxed)),
            ("metrics_find", self.find_requests.load(Ordering::Relaxed)),
            ("metrics_index", self.index_requests.load(Ordering::Relaxed)),
            ("other", self.other_requests.load(Ordering::Relaxed)),
        ] {
            out.push_str(&format!(
                "brownfield_graphite_api_http_requests_total{{route=\"{route}\"}} {value}\n"
            ));
        }
        push_counter_header(
            &mut out,
            "brownfield_graphite_api_http_responses_total",
            "HTTP responses by status code.",
        );
        let mut statuses: Vec<(u16, u64)> = self
            .http_statuses
            .lock()
            .map(|map| map.iter().map(|(k, v)| (*k, *v)).collect())
            .unwrap_or_default();
        statuses.sort();
        for (status, value) in statuses {
            out.push_str(&format!(
                "brownfield_graphite_api_http_responses_total{{status=\"{status}\"}} {value}\n"
            ));
        }
        push_counter(
            &mut out,
            "brownfield_graphite_api_http_errors_total",
            "HTTP responses with a 4xx or 5xx status.",
            self.http_errors.load(Ordering::Relaxed),
        );
        push_counter(
            &mut out,
            "brownfield_graphite_api_clickhouse_queries_total",
            "ClickHouse queries issued by the Graphite API.",
            self.clickhouse_queries.load(Ordering::Relaxed),
        );
        push_counter(
            &mut out,
            "brownfield_graphite_api_clickhouse_query_errors_total",
            "Failed ClickHouse queries.",
            self.clickhouse_query_errors.load(Ordering::Relaxed),
        );
        push_counter(
            &mut out,
            "brownfield_graphite_api_clickhouse_query_rows_total",
            "Rows returned by ClickHouse queries.",
            self.clickhouse_query_rows.load(Ordering::Relaxed),
        );
        push_counter_header(
            &mut out,
            "brownfield_graphite_api_render_function_requests_total",
            "Graphite function invocations in render requests, by function.",
        );
        let mut functions: Vec<(String, u64)> = self
            .render_functions
            .lock()
            .map(|map| map.iter().map(|(k, v)| (k.clone(), *v)).collect())
            .unwrap_or_default();
        functions.sort();
        for (function, value) in functions {
            out.push_str(&format!(
                "brownfield_graphite_api_render_function_requests_total{{function=\"{}\"}} {value}\n",
                escape_label(&function)
            ));
        }
        self.request_duration.render(
            "brownfield_graphite_api_http_request_duration_seconds",
            "Graphite API HTTP request duration.",
            &mut out,
        );
        self.clickhouse_query_duration.render(
            "brownfield_graphite_api_clickhouse_query_duration_seconds",
            "ClickHouse query duration from the Graphite API.",
            &mut out,
        );
        out.push_str(&format!(
            "# HELP brownfield_graphite_api_build_info Build information.\n# TYPE brownfield_graphite_api_build_info gauge\nbrownfield_graphite_api_build_info{{component=\"graphite-api\",version=\"{VERSION}\"}} 1\n"
        ));
        out
    }
}

impl Default for ApiMetrics {
    fn default() -> Self {
        Self::new()
    }
}

fn push_counter_header(out: &mut String, name: &str, help: &str) {
    out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} counter\n"));
}

fn push_counter(out: &mut String, name: &str, help: &str, value: u64) {
    push_counter_header(out, name, help);
    out.push_str(&format!("{name} {value}\n"));
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_histogram_buckets_and_function_labels() {
        let metrics = ApiMetrics::new();
        metrics.inc_route("render");
        metrics.inc_function("sumSeries");
        metrics.observe_clickhouse_query(3, 0.02, true);
        metrics.observe_clickhouse_query(0, 0.03, false);
        metrics.inc_status(200);
        metrics.inc_http_error();
        metrics.observe_request(0.01);
        let output = metrics.render();
        assert!(output.contains("brownfield_graphite_api_http_requests_total{route=\"render\"} 1"));
        assert!(output.contains("brownfield_graphite_api_http_responses_total{status=\"200\"} 1"));
        assert!(output.contains(
            "brownfield_graphite_api_render_function_requests_total{function=\"sumSeries\"} 1"
        ));
        assert!(output.contains(
            "brownfield_graphite_api_clickhouse_query_duration_seconds_bucket{le=\"0.025\"} 1"
        ));
        assert!(output.contains("brownfield_graphite_api_clickhouse_query_rows_total 3"));
        assert!(output.contains("brownfield_graphite_api_clickhouse_query_errors_total 1"));
        assert!(output.contains("brownfield_graphite_api_http_errors_total 1"));
    }
}
