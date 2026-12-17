//! Runtime configuration, read from the environment.
//!
//! Environment variable names intentionally match the Brownfield demo stack's
//! Compose configuration so the binary can be swapped in without changing the
//! service definition.

use std::env;
use url::Url;

/// Runtime configuration for the Graphite API.
#[derive(Clone, Debug)]
pub struct Config {
    /// ClickHouse HTTP endpoint, e.g. `http://clickhouse:8123`.
    pub clickhouse_url: String,
    /// ClickHouse database holding the metric table.
    pub database: String,
    /// ClickHouse table holding metric points.
    pub table: String,
    /// ClickHouse user.
    pub user: String,
    /// ClickHouse password.
    pub password: String,
    /// Address the HTTP server binds to.
    pub http_addr: String,
    /// Default bucket width in seconds when a request omits `maxDataPoints`.
    pub default_step_seconds: u64,
    /// Hard cap on the requested time range, in seconds.
    pub max_range_seconds: i64,
}

impl Config {
    /// Load configuration from environment variables, applying defaults.
    pub fn from_env() -> Result<Self, String> {
        let config = Self {
            clickhouse_url: env_or("CLICKHOUSE_URL", "http://127.0.0.1:8123"),
            database: env_or("CLICKHOUSE_DATABASE", "graphite"),
            table: env_or("CLICKHOUSE_TABLE", "metrics"),
            user: env_or("CLICKHOUSE_USER", "brownfield"),
            password: env_or("CLICKHOUSE_PASSWORD", "brownfield-demo"),
            http_addr: env_or("HTTP_ADDR", "0.0.0.0:8080"),
            default_step_seconds: env_parse("DEFAULT_STEP_SECONDS", 60)?,
            max_range_seconds: env_parse("MAX_RANGE_SECONDS", 31 * 24 * 60 * 60)?,
        };
        if !valid_identifier(&config.database) || !valid_identifier(&config.table) {
            return Err(
                "CLICKHOUSE_DATABASE and CLICKHOUSE_TABLE must be simple SQL identifiers".into(),
            );
        }
        if config.default_step_seconds == 0 {
            return Err("DEFAULT_STEP_SECONDS must be greater than zero".into());
        }
        if config.max_range_seconds <= 0 {
            return Err("MAX_RANGE_SECONDS must be greater than zero".into());
        }
        Url::parse(&config.clickhouse_url)
            .map_err(|error| format!("invalid CLICKHOUSE_URL: {error}"))?;
        Ok(config)
    }

    /// Render a backtick-quoted, validated `database`.`table` reference for SQL.
    pub fn table_ref(&self) -> String {
        format!("`{}`.`{}`", self.database, self.table)
    }
}

fn env_or(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_string())
}

fn env_parse<T: std::str::FromStr>(name: &str, default: T) -> Result<T, String> {
    match env::var(name) {
        Ok(value) => value
            .parse::<T>()
            .map_err(|_| format!("invalid value for {name}: {value}")),
        Err(_) => Ok(default),
    }
}

/// Whether `value` is a simple SQL identifier (letter/underscore, then
/// alphanumerics/underscores). Used to keep identifiers out of interpolated SQL.
pub fn valid_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_identifiers() {
        assert!(valid_identifier("graphite"));
        assert!(valid_identifier("_metrics_2"));
        assert!(!valid_identifier(""));
        assert!(!valid_identifier("graphite.metrics"));
        assert!(!valid_identifier("metrics; DROP TABLE"));
    }
}
