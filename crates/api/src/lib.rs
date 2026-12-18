//! Drop-in Graphite query/render API in Rust, backed by ClickHouse.
//!
//! This crate implements the first slice of a [`graphite-api`](https://github.com/brutasse/graphite-api)
//! compatible HTTP surface:
//!
//! - `/metrics/find` and `/metrics/index.json` for metric discovery.
//! - `/render` for the starter Graphite function set.
//! - `/metrics` for Prometheus instrumentation.
//! - `/healthz` and `/readyz` for liveness and readiness probes.
//!
//! ClickHouse queries are parameterized (metric names are never interpolated)
//! and bounded by `MAX_RANGE_SECONDS` plus a 100,000 data-point cap.

pub mod config;
pub mod consolidate;
pub mod functions;
pub mod http;
pub mod metrics;
pub mod query;
pub mod series;
