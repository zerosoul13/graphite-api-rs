# graphite-api-rs soak

Generated 2026-12-17T22:46:44+00:00 from `graphite-api-rs` commit `21b3723d20658c5fb3b8cbecce3cd4da92d1469b` (clean); status **PASS**.

Subject: `graphite-api-rs` 4de61e19e32a9ae7… reading ClickHouse 27.1.1.490 at `http://127.0.0.1:18125` (database `graphite_bench_soak`). Machine: AMD Ryzen 7 5700G with Radeon Graphics, 16 CPUs, kernel 6.18.58.1-microsoft-standard-WSL2, Python 3.13.5; server CPUs [0, 1], load CPUs [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15].

Methodology: open-loop mixed render traffic across all 18 measured queries (raw passthrough + starter functions), scheduled at 40.0 req/s for 180.0 s with 4 client threads. RSS is sampled every 5.0 s; request validity checks HTTP 200, JSON shape, series and point counts. Retention probes cover the API's query-time contract (active window, `from` exclusive / `until` inclusive, stale point outside the active window hidden, future clipping, `MAX_RANGE_SECONDS` rejection); ingest-side 24h retention is owned by go-carbon-rs and its BRO-19 soak.

## Sustained load

| Metric | Sustained phase | Post-restart phase |
| --- | --- | --- |
| Planned / completed requests | 7200 / 7200 | 400 / 400 |
| Failed requests | 0 | 0 |
| Achieved rate req/s | 40.003 | 40.066 |
| Latency p50 / p95 / p99 ms | 8.522 / 12.573 / 14.887 | 8.617 / 12.462 / 14.989 |
| Latency max ms | 105.82 | 19.46 |
| Schedule lag p95 / max ms | 0.10 / 6.13 | 0.10 / 0.13 |
| CPU s / CPU ms per request | 8.86 / 1.2306 | 0.46 / 1.15 |
| RSS baseline / final / peak / growth MB | 4.67 / 4.94 / 4.96 / 0.27 | 4.53 / 4.89 / 4.89 / 0.36 |
| ClickHouse queries / errors | 15200 / 0 | 844 / 0 |
| HTTP requests/errors counter delta | 7200 / 0 | 400 / 0 |
| ClickHouse query histogram p50 / p95 ms | 2.75 / 7.25 | 2.78 / 7.52 |

## Retention and window probes

| Probe | Before restart | After restart | Detail |
| --- | --- | --- | --- |
| `active_in_window` | PASS | PASS | ok |
| `from_is_exclusive` | PASS | PASS | ok |
| `until_is_inclusive` | PASS | PASS | ok |
| `stale_point_outside_active_window` | PASS | PASS | stale 25h-old point not visible in active 6h window |
| `future_point_clipped` | PASS | PASS | future-dated point hidden by render future clipping |
| `range_cap_rejected` | PASS | PASS | request exceeding MAX_RANGE_SECONDS rejected with 400 |

## Restart

- Stop: exit status `-15` within 0.001 s (killed=False); no graceful-shutdown hook, so SIGTERM terminates the stateless process.
- ClickHouse rows unchanged while stopped: PASS (22594 rows).
- Restart readiness: 0.154 s; canonical responses identical: PASS.
- ClickHouse rows unchanged after post-restart load: PASS (22594 rows).

## Assertions

**PASS** — 17/17 assertions passed.

| Assertion | Status | Detail |
| --- | --- | --- |
| `sustained_all_completed` | PASS | 7200/7200 requests completed |
| `sustained_zero_request_errors` | PASS | 0 failed requests |
| `sustained_response_shapes` | PASS | 0 shape errors |
| `sustained_clickhouse_errors` | PASS | 0 ClickHouse query errors |
| `sustained_http_errors` | PASS | 0 HTTP errors counter delta |
| `sustained_counters_match_requests` | PASS | http_requests delta=7200 completed=7200 |
| `sustained_latency_budget` | PASS | p95=12.573 ms <= 500.0 ms |
| `peak_rss_budget` | PASS | peak=4.96 MB <= 128.0 MB |
| `rss_growth_budget` | PASS | growth=0.27 MB <= +/-32.0 MB |
| `retention_probes_before_restart` | PASS | 6/6 probes passed |
| `retention_probes_after_restart` | PASS | 6/6 probes passed |
| `process_stopped` | PASS | returncode=-15, killed=False |
| `data_unchanged_while_stopped` | PASS | before={'rows': 22594, 'unique_pairs': 22594, 'value_sum': 22850427.0, 'min_timestamp': 1797453600, 'max_timestamp': 1797549213}, during={'rows': 22594, 'unique_pairs': 22594, 'value_sum': 22850427.0, 'min_timestamp': 1797453600, 'max_timestamp': 1797549213} |
| `responses_unchanged_across_restart` | PASS | canonical probe responses identical |
| `post_restart_all_completed` | PASS | 400/400 completed, 0 failed, 0 shape errors |
| `post_restart_clickhouse_errors` | PASS | 0 ClickHouse query errors |
| `data_unchanged_after_soak` | PASS | before={'rows': 22594, 'unique_pairs': 22594, 'value_sum': 22850427.0, 'min_timestamp': 1797453600, 'max_timestamp': 1797549213}, after={'rows': 22594, 'unique_pairs': 22594, 'value_sum': 22850427.0, 'min_timestamp': 1797453600, 'max_timestamp': 1797549213} |

## Notes

- The subject API is read-only; ClickHouse data is shared with the benchmark setup and must be unchanged across the entire soak. Effective retention is enforced at ingest (go-carbon-rs); query-time window/future-clipping/range bounds are asserted here.
- SIGTERM has no custom handler in `graphite-api-rs`; the process exits via signal and restarts cleanly from stateless configuration. Exit status is recorded rather than requiring exit code 0.
