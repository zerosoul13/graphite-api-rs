//! Live ClickHouse readiness regression test for `/readyz`.
//!
//! Ignored by default because it needs a live ClickHouse HTTP endpoint. The CI
//! `rust` job provides one and runs it with `--ignored`; locally:
//!
//! ```text
//! CLICKHOUSE_URL=http://127.0.0.1:8123 CLICKHOUSE_USER=brownfield \
//! CLICKHOUSE_PASSWORD=brownfield-demo \
//! cargo test --test live_readiness -- --ignored --nocapture
//! ```

use graphite_api::config::{ApiProfile, Config};
use graphite_api::http::{AppState, QueryParams, dispatch};
use graphite_api::metrics::ApiMetrics;
use graphite_api::query::ClickHouseSource;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
struct Admin {
    url: String,
    user: String,
    password: String,
}

impl Admin {
    fn execute(&self, sql: &str) {
        match ureq::post(&self.url)
            .set("X-ClickHouse-User", &self.user)
            .set("X-ClickHouse-Key", &self.password)
            .set("Content-Type", "text/plain; charset=utf-8")
            .send_string(sql)
        {
            Ok(response) => {
                let status = response.status();
                let body = response.into_string().unwrap_or_default();
                assert_eq!(status, 200, "SQL failed: {sql}: {body}");
            }
            Err(ureq::Error::Status(status, response)) => {
                let body = response.into_string().unwrap_or_default();
                panic!("SQL failed (HTTP {status}): {sql}: {body}");
            }
            Err(error) => panic!("SQL request failed: {sql}: {error}"),
        }
    }

    fn try_execute(&self, sql: &str) {
        let _ = ureq::post(&self.url)
            .set("X-ClickHouse-User", &self.user)
            .set("X-ClickHouse-Key", &self.password)
            .set("Content-Type", "text/plain; charset=utf-8")
            .send_string(sql);
    }
}

struct LiveCleanup {
    admin: Admin,
    database: String,
    table: String,
    hold: String,
}

impl Drop for LiveCleanup {
    fn drop(&mut self) {
        for sql in [
            format!("DROP TABLE IF EXISTS `{}`.`{}`", self.database, self.hold),
            format!("DROP TABLE IF EXISTS `{}`.`{}`", self.database, self.table),
        ] {
            self.admin.try_execute(&sql);
        }
    }
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn build_state(
    clickhouse_url: &str,
    database: &str,
    table: &str,
    user: &str,
    password: &str,
) -> AppState {
    let config = Config {
        clickhouse_url: clickhouse_url.to_string(),
        database: database.to_string(),
        table: table.to_string(),
        user: user.to_string(),
        password: password.to_string(),
        http_addr: "127.0.0.1:0".into(),
        prometheus_addr: "127.0.0.1:0".into(),
        default_step_seconds: 60,
        max_range_seconds: 31 * 24 * 60 * 60,
        retention_seconds: 86_400,
        profile: ApiProfile::GraphiteWeb,
    };
    let metrics = Arc::new(ApiMetrics::new());
    let source = Arc::new(ClickHouseSource::new(config.clone(), metrics.clone()));
    AppState::new(config, source, metrics)
}

fn assert_readyz(state: &AppState, expected: u16, context: &str) {
    let reply = dispatch("/readyz", &QueryParams::default(), state);
    assert_eq!(
        reply.status,
        expected,
        "{context}: body {}",
        String::from_utf8_lossy(&reply.body)
    );
}

fn render(state: &AppState, now: i64) -> graphite_api::http::Reply {
    let params = QueryParams::parse(&format!(
        "target=live.readiness.probe&from={}&until={}&format=json&now={now}",
        now - 180,
        now
    ));
    dispatch("/render", &params, state)
}

#[test]
#[ignore = "requires live ClickHouse; set CLICKHOUSE_URL"]
fn live_clickhouse_missing_and_renamed_table_readiness_recovers() {
    let clickhouse_url = std::env::var("CLICKHOUSE_URL").expect(
        "CLICKHOUSE_URL must point at a live ClickHouse HTTP endpoint for this \u{2018}ignored\u{2019} test",
    );
    let user = env_or("CLICKHOUSE_USER", "default");
    let password = env_or("CLICKHOUSE_PASSWORD", "");
    let database = env_or("CLICKHOUSE_DATABASE", "graphite");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let table = format!("metrics_bro55_{}_{}", std::process::id(), nonce);
    let hold = format!("{table}_hold");
    let admin = Admin {
        url: clickhouse_url.clone(),
        user: user.clone(),
        password: password.clone(),
    };
    let _cleanup = LiveCleanup {
        admin: admin.clone(),
        database: database.clone(),
        table: table.clone(),
        hold: hold.clone(),
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;

    // Missing configured table in an existing database: ClickHouse `SELECT 1`
    // succeeds, but readiness and render must both fail.
    let missing_table_state = build_state(&clickhouse_url, &database, &table, &user, &password);
    assert_readyz(&missing_table_state, 503, "missing table baseline");
    let missing_render = render(&missing_table_state, now);
    assert_eq!(
        missing_render.status,
        503,
        "missing table render: {}",
        String::from_utf8_lossy(&missing_render.body)
    );

    // Missing configured database is likewise not ready.
    let missing_database = format!("bro55_missing_{}_{}", std::process::id(), nonce);
    let missing_db_state =
        build_state(&clickhouse_url, &missing_database, &table, &user, &password);
    assert_readyz(&missing_db_state, 503, "missing database");

    admin.execute(&format!(
        "CREATE TABLE `{database}`.`{table}` \
         (metric String, value Float64, timestamp DateTime('UTC'), \
          received_at DateTime64(3, 'UTC') DEFAULT now64(3)) \
         ENGINE = ReplacingMergeTree(received_at) ORDER BY (metric, timestamp)"
    ));
    admin.execute(&format!(
        "INSERT INTO `{database}`.`{table}` (metric, value, timestamp) \
         VALUES ('live.readiness.probe', 7.5, toDateTime({now}))"
    ));

    let state = build_state(&clickhouse_url, &database, &table, &user, &password);
    assert_readyz(&state, 200, "created table");
    let healthy_render = render(&state, now);
    assert_eq!(
        healthy_render.status,
        200,
        "healthy render: {}",
        String::from_utf8_lossy(&healthy_render.body)
    );
    assert!(
        String::from_utf8_lossy(&healthy_render.body).contains("live.readiness.probe"),
        "render body: {}",
        String::from_utf8_lossy(&healthy_render.body)
    );

    // Renamed configured table: connectivity stays up, readiness and render fail.
    admin.execute(&format!(
        "RENAME TABLE `{database}`.`{table}` TO `{database}`.`{hold}`"
    ));
    assert_readyz(&state, 503, "renamed table");
    let renamed_render = render(&state, now);
    assert_eq!(
        renamed_render.status,
        503,
        "renamed table render: {}",
        String::from_utf8_lossy(&renamed_render.body)
    );
    assert!(
        String::from_utf8_lossy(&renamed_render.body).contains("Unknown table"),
        "renamed render body: {}",
        String::from_utf8_lossy(&renamed_render.body)
    );

    // Restoring the table recovers readiness and rendering without a restart.
    admin.execute(&format!(
        "RENAME TABLE `{database}`.`{hold}` TO `{database}`.`{table}`"
    ));
    assert_readyz(&state, 200, "restored table");
    let restored_render = render(&state, now);
    assert_eq!(
        restored_render.status,
        200,
        "restored render: {}",
        String::from_utf8_lossy(&restored_render.body)
    );
}
