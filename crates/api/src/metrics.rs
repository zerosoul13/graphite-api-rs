//! Native Prometheus instrumentation for the Graphite API.
//!
//! Metric names, labels and buckets follow the shared Brownfield Prometheus
//! contract (`graphite-rs-stack/docs/metrics-contract.md`, section 3.4):
//!
//! - `brownfield_graphite_api_build_info{component,version}`
//! - `brownfield_graphite_api_http_requests_total{method,route,status}`
//! - `brownfield_graphite_api_http_request_duration_seconds{method,route}` (histogram)
//! - `brownfield_graphite_api_query_errors_total{route}`
//! - `brownfield_graphite_api_http_errors_total`
//! - `brownfield_graphite_api_render_function_requests_total{function}`
//! - `brownfield_graphite_api_clickhouse_queries_total`
//! - `brownfield_graphite_api_clickhouse_query_errors_total`
//! - `brownfield_graphite_api_clickhouse_query_rows_total`
//! - `brownfield_graphite_api_clickhouse_query_duration_seconds` (histogram)
//!
//! Enumerated label sets (routes and starter functions) are initialised to
//! zero at startup. Unknown functions collapse to `other` so cardinality stays
//! bounded. There is no response cache in this port, so no cache hit/miss
//! metrics are exported.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Route label values from the shared metrics contract.
pub const KNOWN_ROUTES: [&str; 7] = [
    "render", "find", "expand", "index", "version", "root", "other",
];

/// Graphite functions tracked by the shared metrics contract. The starter
/// contract functions plus the stack golden-fixture functions are enumerated
/// and initialised to zero; anything else collapses to `other`.
pub const KNOWN_FUNCTIONS: [&str; 18] = [
    "alias",
    "aliasByNode",
    "averageSeries",
    "derivative",
    "diffSeries",
    "divideSeries",
    "keepLastValue",
    "maxSeries",
    "minSeries",
    "movingAverage",
    "nonNegativeDerivative",
    "offset",
    "scale",
    "seriesByTag",
    "sumSeries",
    "summarize",
    "transformNull",
    "other",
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
        let seconds = if seconds.is_finite() && seconds >= 0.0 {
            seconds
        } else {
            0.0
        };
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_micros
            .fetch_add((seconds * 1_000_000.0).round() as u64, Ordering::Relaxed);
        for (index, bound) in BUCKETS.iter().enumerate() {
            if seconds <= *bound {
                self.buckets[index].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn render(&self, name: &str, labels: &[(&str, &str)], out: &mut String) {
        for (index, bound) in BUCKETS.iter().enumerate() {
            out.push_str(&format!(
                "{name}_bucket{} {}\n",
                labels_with_le(labels, &bound.to_string()),
                self.buckets[index].load(Ordering::Relaxed)
            ));
        }
        let count = self.count.load(Ordering::Relaxed);
        out.push_str(&format!(
            "{name}_bucket{} {count}\n",
            labels_with_le(labels, "+Inf")
        ));
        let suffix = labels_prefix(labels);
        out.push_str(&format!(
            "{name}_sum{suffix} {}\n{name}_count{suffix} {count}\n",
            self.sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0
        ));
    }
}

pub struct ApiMetrics {
    http_requests: Mutex<BTreeMap<(String, String, String), u64>>,
    query_errors: Mutex<BTreeMap<String, u64>>,
    http_errors: AtomicU64,
    clickhouse_queries: AtomicU64,
    clickhouse_query_errors: AtomicU64,
    clickhouse_query_rows: AtomicU64,
    render_functions: Mutex<BTreeMap<String, u64>>,
    request_duration: Mutex<BTreeMap<(String, String), Histogram>>,
    clickhouse_query_duration: Histogram,
}

impl ApiMetrics {
    pub fn new() -> Self {
        let mut http_requests = BTreeMap::new();
        // Initialise a zero-valued series for each enumerated route so the
        // family is visible before the first request.
        for route in KNOWN_ROUTES {
            http_requests.insert(("GET".to_string(), route.to_string(), "200".to_string()), 0);
        }
        Self {
            http_requests: Mutex::new(http_requests),
            query_errors: Mutex::new(
                KNOWN_ROUTES
                    .iter()
                    .map(|route| ((*route).to_string(), 0))
                    .collect(),
            ),
            http_errors: AtomicU64::new(0),
            clickhouse_queries: AtomicU64::new(0),
            clickhouse_query_errors: AtomicU64::new(0),
            clickhouse_query_rows: AtomicU64::new(0),
            render_functions: Mutex::new(
                KNOWN_FUNCTIONS
                    .iter()
                    .map(|function| ((*function).to_string(), 0))
                    .collect(),
            ),
            request_duration: Mutex::new(BTreeMap::new()),
            clickhouse_query_duration: Histogram::new(),
        }
    }

    /// Record one handled API request.
    pub fn observe_http(&self, method: &str, route: &str, status: u16, seconds: f64) {
        let method = normalize_method(method);
        let route = normalize_route(route);
        if let Ok(mut requests) = self.http_requests.lock() {
            *requests
                .entry((method.to_string(), route.to_string(), status.to_string()))
                .or_insert(0) += 1;
        }
        if status >= 400 {
            self.http_errors.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut errors) = self.query_errors.lock() {
                *errors.entry(route.to_string()).or_insert(0) += 1;
            }
        }
        if let Ok(mut durations) = self.request_duration.lock() {
            durations
                .entry((method.to_string(), route.to_string()))
                .or_insert_with(Histogram::new)
                .observe(seconds);
        }
    }

    /// Count a Graphite function occurrence. Unknown names collapse to `other`.
    pub fn inc_function(&self, function: &str) {
        let label = if KNOWN_FUNCTIONS.contains(&function) {
            function
        } else {
            "other"
        };
        if let Ok(mut functions) = self.render_functions.lock() {
            *functions.entry(label.to_string()).or_insert(0) += 1;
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
            "HTTP requests handled by the Graphite API, by method, route and status.",
        );
        if let Ok(requests) = self.http_requests.lock() {
            let mut entries: Vec<_> = requests.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for ((method, route, status), value) in entries {
                out.push_str(&format!(
                    "brownfield_graphite_api_http_requests_total{{method=\"{method}\",route=\"{route}\",status=\"{status}\"}} {value}\n"
                ));
            }
        }

        push_counter(
            &mut out,
            "brownfield_graphite_api_http_errors_total",
            "HTTP responses with a 4xx or 5xx status.",
            self.http_errors.load(Ordering::Relaxed),
        );

        push_counter_header(
            &mut out,
            "brownfield_graphite_api_query_errors_total",
            "Graphite API requests that returned status >= 400, by route.",
        );
        if let Ok(errors) = self.query_errors.lock() {
            for (route, value) in errors.iter() {
                out.push_str(&format!(
                    "brownfield_graphite_api_query_errors_total{{route=\"{route}\"}} {value}\n"
                ));
            }
        }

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
        if let Ok(functions) = self.render_functions.lock() {
            for (function, value) in functions.iter() {
                out.push_str(&format!(
                    "brownfield_graphite_api_render_function_requests_total{{function=\"{}\"}} {value}\n",
                    escape_label(function)
                ));
            }
        }

        out.push_str(
            "# HELP brownfield_graphite_api_http_request_duration_seconds Graphite API HTTP request duration.\n# TYPE brownfield_graphite_api_http_request_duration_seconds histogram\n",
        );
        if let Ok(durations) = self.request_duration.lock() {
            for ((method, route), histogram) in durations.iter() {
                let labels = [("method", method.as_str()), ("route", route.as_str())];
                histogram.render(
                    "brownfield_graphite_api_http_request_duration_seconds",
                    &labels,
                    &mut out,
                );
            }
        }

        out.push_str(
            "# HELP brownfield_graphite_api_clickhouse_query_duration_seconds ClickHouse query duration from the Graphite API.\n# TYPE brownfield_graphite_api_clickhouse_query_duration_seconds histogram\n",
        );
        self.clickhouse_query_duration.render(
            "brownfield_graphite_api_clickhouse_query_duration_seconds",
            &[],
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

fn normalize_method(method: &str) -> &'static str {
    match method.to_ascii_uppercase().as_str() {
        "GET" => "GET",
        "POST" => "POST",
        "HEAD" => "HEAD",
        "OPTIONS" => "OPTIONS",
        _ => "other",
    }
}

fn normalize_route(route: &str) -> &'static str {
    if KNOWN_ROUTES.contains(&route) {
        // SAFETY-free: map to the static route label.
        KNOWN_ROUTES
            .iter()
            .find(|known| **known == route)
            .copied()
            .unwrap_or("other")
    } else {
        "other"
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

fn labels_prefix(labels: &[(&str, &str)]) -> String {
    if labels.is_empty() {
        return String::new();
    }
    let rendered = labels
        .iter()
        .map(|(key, value)| format!("{key}=\"{}\"", escape_label(value)))
        .collect::<Vec<_>>()
        .join(",");
    format!("{{{rendered}}}")
}

fn labels_with_le(labels: &[(&str, &str)], le: &str) -> String {
    let mut parts = labels
        .iter()
        .map(|(key, value)| format!("{key}=\"{}\"", escape_label(value)))
        .collect::<Vec<_>>();
    parts.push(format!("le=\"{le}\""));
    format!("{{{}}}", parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_contract_metric_names_labels_and_buckets() {
        let metrics = ApiMetrics::new();
        metrics.inc_function("sumSeries");
        metrics.inc_function("notARealFunction");
        metrics.observe_clickhouse_query(3, 0.02, true);
        metrics.observe_clickhouse_query(0, 0.03, false);
        metrics.observe_http("GET", "render", 200, 0.03);
        metrics.observe_http("GET", "render", 400, 0.04);
        metrics.observe_http("POST", "find", 200, 0.01);
        let output = metrics.render();

        assert!(output.contains(
            "brownfield_graphite_api_http_requests_total{method=\"GET\",route=\"render\",status=\"200\"} 1"
        ));
        assert!(output.contains(
            "brownfield_graphite_api_http_requests_total{method=\"POST\",route=\"find\",status=\"200\"} 1"
        ));
        assert!(output.contains(
            "brownfield_graphite_api_render_function_requests_total{function=\"sumSeries\"} 1"
        ));
        assert!(output.contains(
            "brownfield_graphite_api_render_function_requests_total{function=\"other\"} 1"
        ));
        assert!(output.contains("brownfield_graphite_api_query_errors_total{route=\"render\"} 1"));
        assert!(output.contains("brownfield_graphite_api_query_errors_total{route=\"find\"} 0"));
        assert!(output.contains(
            "brownfield_graphite_api_clickhouse_query_duration_seconds_bucket{le=\"0.025\"} 1"
        ));
        assert!(output.contains("brownfield_graphite_api_clickhouse_query_rows_total 3"));
        assert!(output.contains("brownfield_graphite_api_clickhouse_query_errors_total 1"));
        assert!(output.contains("brownfield_graphite_api_http_errors_total 1"));
        assert!(output.contains(
            "brownfield_graphite_api_http_request_duration_seconds_count{method=\"GET\",route=\"render\"} 2"
        ));
        assert!(output.contains(
            "brownfield_graphite_api_http_request_duration_seconds_bucket{method=\"GET\",route=\"render\",le=\"0.05\"} 2"
        ));
        assert!(
            output.contains(
                "brownfield_graphite_api_build_info{component=\"graphite-api\",version=\""
            )
        );
        // Enumerated label sets are present at zero before any event.
        assert!(output.contains(
            "brownfield_graphite_api_render_function_requests_total{function=\"seriesByTag\"} 0"
        ));
        assert!(output.contains(
            "brownfield_graphite_api_render_function_requests_total{function=\"other\"} 1"
        ));
    }
}
