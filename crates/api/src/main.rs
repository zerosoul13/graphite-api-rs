//! `graphite-api` binary entry point.

use graphite_api::config::Config;
use graphite_api::http::{AppState, serve};
use graphite_api::metrics::ApiMetrics;
use graphite_api::query::ClickHouseSource;
use std::sync::Arc;

fn main() {
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("graphite-api: configuration error: {error}");
            std::process::exit(2);
        }
    };
    let metrics = Arc::new(ApiMetrics::new());
    let source = Arc::new(ClickHouseSource::new(config.clone(), metrics.clone()));
    let state = Arc::new(AppState::new(config, source, metrics));
    if let Err(error) = serve(state) {
        eprintln!("graphite-api: {error}");
        std::process::exit(1);
    }
}
