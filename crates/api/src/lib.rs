//! Drop-in Graphite query/render API in Rust, backed by ClickHouse.
//!
//! This crate implements the first slice of a [`graphite-api`](https://github.com/brutasse/graphite-api)
//! compatible HTTP surface:
//!
//! - `/metrics/find` and `/metrics/expand` for graphite-api-compatible metric
//!   discovery/autocomplete, plus `/metrics/index.json`.
//! - `/render` for the starter Graphite function set.
//! - `/metrics` on the dedicated Prometheus listener for instrumentation.
//! - `/healthz` and `/readyz` for liveness and readiness probes.
//!
//! ClickHouse queries are parameterized (metric names are never interpolated)
//! and bounded by `MAX_RANGE_SECONDS` plus a 100,000 data-point cap.

pub mod config;
pub mod functions;
pub mod http;
pub mod metrics;
pub mod query;
pub mod series;
pub mod tags;

use std::sync::OnceLock;
use std::time::Duration;

/// Opt-in per-stage timing log (`GRAPHITE_API_TRACE_TIMINGS=1`). Off by default
/// so normal request logs stay quiet; used to produce the query-path profile.
pub(crate) fn trace_timings_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("GRAPHITE_API_TRACE_TIMINGS").is_some())
}

pub(crate) fn trace_timing(stage: &str, elapsed: Duration) {
    if trace_timings_enabled() {
        eprintln!("graphite-api timing: {stage}={:.6}s", elapsed.as_secs_f64());
    }
}
