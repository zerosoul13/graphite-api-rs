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
