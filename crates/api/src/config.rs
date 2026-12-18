//! Runtime configuration, read from the environment.
//!
//! Environment variable names intentionally match the Brownfield demo stack's
//! Compose configuration so the binary can be swapped in without changing the
//! service definition.
//!
//! Legacy `graphite-api` YAML/Python configuration files are not parsed. If
//! `GRAPHITE_API_CONFIG` is set the process refuses to start with an explicit
//! diagnostic instead of silently ignoring the option.

use std::env;
use std::net::SocketAddr;
use url::Url;

/// Behavioural profile used for functions whose reference implementations
/// differ between Graphite-web and legacy `graphite-api`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiProfile {
    /// Primary profile: Graphite-web 1.1.x semantics (for example,
    /// `movingAverage` includes the current step).
    GraphiteWeb,
    /// Legacy `brutasse/graphite-api` 1.1.3 semantics (for example,
    /// `movingAverage` lags by one step with a leading `null`).
    GraphiteApi,
}

impl ApiProfile {
    /// Parse a profile name accepted by `GRAPHITE_API_PROFILE`.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "graphite-web" | "web" => Ok(Self::GraphiteWeb),
            "graphite-api" | "legacy" => Ok(Self::GraphiteApi),
            other => Err(format!(
                "unsupported GRAPHITE_API_PROFILE `{other}`; supported: graphite-web, graphite-api"
            )),
        }
    }
}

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
    /// Address the Graphite-compatible HTTP server binds to.
    pub http_addr: String,
    /// Dedicated Prometheus listener (`PROMETHEUS_ADDR`). Empty disables the
    /// separate listener and serves Prometheus on `http_addr/metrics` for
    /// backwards compatibility with the first slice.
    pub prometheus_addr: String,
    /// Default bucket width in seconds when a request omits `maxDataPoints`.
    pub default_step_seconds: u64,
    /// Hard cap on the requested time range, in seconds.
    pub max_range_seconds: i64,
    /// Effective retention window used to mirror Whisper's fetch bounds
    /// (`until < now - retention` returns no data). Defaults to 24 hours.
    pub retention_seconds: i64,
    /// Reference profile for divergence-prone functions.
    pub profile: ApiProfile,
}

impl Config {
    /// Load configuration from environment variables, applying defaults.
    pub fn from_env() -> Result<Self, String> {
        reject_legacy_config_file(env::var("GRAPHITE_API_CONFIG").ok().as_deref())?;
        let profile = match env::var("GRAPHITE_API_PROFILE") {
            Ok(value) => ApiProfile::parse(&value)?,
            Err(_) => ApiProfile::GraphiteWeb,
        };
        let config = Self {
            clickhouse_url: env_or("CLICKHOUSE_URL", "http://127.0.0.1:8123"),
            database: env_or("CLICKHOUSE_DATABASE", "graphite"),
            table: env_or("CLICKHOUSE_TABLE", "metrics"),
            user: env_or("CLICKHOUSE_USER", "brownfield"),
            password: env_or("CLICKHOUSE_PASSWORD", "brownfield-demo"),
            http_addr: env_or("HTTP_ADDR", "0.0.0.0:8080"),
            prometheus_addr: env_or("PROMETHEUS_ADDR", "0.0.0.0:9112"),
            default_step_seconds: env_parse("DEFAULT_STEP_SECONDS", 60)?,
            max_range_seconds: env_parse("MAX_RANGE_SECONDS", 31 * 24 * 60 * 60)?,
            retention_seconds: env_parse("RETENTION_SECONDS", 24 * 60 * 60)?,
            profile,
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
        if config.retention_seconds <= 0 {
            return Err("RETENTION_SECONDS must be greater than zero".into());
        }
        validate_listen_addr("HTTP_ADDR", &config.http_addr)?;
        if !config.prometheus_addr.trim().is_empty() {
            validate_listen_addr("PROMETHEUS_ADDR", &config.prometheus_addr)?;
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

fn reject_legacy_config_file(value: Option<&str>) -> Result<(), String> {
    if let Some(path) = value
        && !path.trim().is_empty()
    {
        return Err(format!(
            "GRAPHITE_API_CONFIG (`{path}`) is not supported: legacy graphite-api YAML/Python \
             configuration files are not parsed by this port; configure CLICKHOUSE_*, \
             HTTP_ADDR, PROMETHEUS_ADDR, DEFAULT_STEP_SECONDS, MAX_RANGE_SECONDS, \
             RETENTION_SECONDS and GRAPHITE_API_PROFILE instead"
        ));
    }
    Ok(())
}

fn validate_listen_addr(name: &str, value: &str) -> Result<(), String> {
    value
        .parse::<SocketAddr>()
        .map(|_| ())
        .map_err(|error| format!("invalid value for {name} (`{value}`): {error}"))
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

    #[test]
    fn parses_supported_profiles_and_rejects_others() {
        assert_eq!(
            ApiProfile::parse("graphite-web"),
            Ok(ApiProfile::GraphiteWeb)
        );
        assert_eq!(
            ApiProfile::parse("graphite-api"),
            Ok(ApiProfile::GraphiteApi)
        );
        assert_eq!(ApiProfile::parse("legacy"), Ok(ApiProfile::GraphiteApi));
        assert!(ApiProfile::parse("bogus").is_err());
    }

    #[test]
    fn rejects_legacy_config_file_with_clear_diagnostic() {
        assert!(reject_legacy_config_file(None).is_ok());
        assert!(reject_legacy_config_file(Some("")).is_ok());
        let error = reject_legacy_config_file(Some("config.yml")).unwrap_err();
        assert!(error.contains("GRAPHITE_API_CONFIG"));
        assert!(error.contains("not supported"));
        assert!(error.contains("GRAPHITE_API_PROFILE"));
    }

    #[test]
    fn rejects_malformed_listen_addresses() {
        assert!(validate_listen_addr("HTTP_ADDR", "0.0.0.0:8080").is_ok());
        assert!(validate_listen_addr("HTTP_ADDR", "8080").is_err());
        assert!(validate_listen_addr("HTTP_ADDR", "not-an-address").is_err());
    }
}
