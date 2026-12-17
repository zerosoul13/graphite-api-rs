# graphite-api-rs query/render benchmark

Generated 2026-12-17T22:43:27+00:00 from `graphite-api-rs` commit `0c5d6d0bbf3cb3a28003699b1d808b30ed2bf667` (clean).

Oracle: graphite-web 1.1.10 (endpoint version `1.1.10`) reading Whisper; subject: `graphite-api-rs` reading ClickHouse 27.1.1.490 at `http://127.0.0.1:18125` (database `graphite_bench`, table `metrics`).

Machine: AMD Ryzen 7 5700G with Radeon Graphics, 16 CPUs, kernel 6.18.58.1-microsoft-standard-WSL2, Python 3.13.5; server processes pinned to CPUs [0, 1]; load generator pinned to CPUs [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15].

Both servers received identical deterministic render queries over the same 6-hour / 60-second grid dataset (63 series, 360 slots, 22,590 stored points). Response parity is verified before measurement. Repeats alternate server order; values shown are medians (min–max) over 3 repeats unless noted. Query latency uses a fresh loopback TCP connection per request; throughput is closed-loop with 4 concurrent clients for 1.5 s per function.

**Storage boundary:** the oracle renders from local Whisper files inside the Python process; the subject renders from ClickHouse over HTTP. Query latency, throughput, and CPU therefore compare the complete render paths over different storage engines, not two identical storage backends. ClickHouse query latency is subject-only (not a Go/Python-vs-Rust comparison). Graphite-web caches are disabled (`DEFAULT_CACHE_DURATION=0`, `FIND_CACHE_DURATION=0`, `TAGDB_CACHE_DURATION=0`) so both servers compute every request.

## Environment

```text
server CPUs:    [0, 1]
load CPUs:      [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
repeats:        3
latency iters:  25 per function per server per repeat
throughput:     4 clients x 1.5 s per function per server per repeat
loadavg start:  [1.7060546875, 1.53466796875, 1.21826171875]
loadavg end:    [1.80908203125, 1.7275390625, 1.361328125]
oracle:         graphite-web endpoint=1.1.10, python=/tmp/gw-venv/bin/python, Whisper archive=60s x 1440 (24h)
subject:        graphite-api-rs 0.1.0 sha256=4de61e19e32a9ae7…
clickhouse:     27.1.1.490 query_log=True
CH settings:    {"async_insert": "1", "log_queries": "1", "max_execution_time": "0", "max_memory_usage": "4000000000", "max_threads": "auto(16)", "readonly": "0"}
process RSS:    oracle baseline=46.72 MB peak=58.75 MB; subject baseline=3.96 MB peak=5.38 MB
dataset:        63 series, 360 slots, rows=22590, window=(1797521400, 1797543000]
```

## Summary by function

Latency is sequential p50/p95 in ms; throughput is requests/s; ClickHouse query p50/p95 is ms per SELECT issued by the subject during the throughput phase.

| Function | Oracle p50 / p95 ms | Subject p50 / p95 ms | Latency p95 ratio | Oracle req/s | Subject req/s | Subject CH query p50 / p95 ms | Parity |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `raw` | 4.68 (4.51–4.75) / 5.68 (5.58–7.09) | 7.67 (7.50–7.71) / 8.53 (8.32–8.72) | 1.501x | 240.74 (240.25–241.38) | 133.05 (130.11–134.98) | 3.00 / 4.00 | match |
| `alias` | 5.20 (5.14–5.45) / 5.96 (5.93–6.00) | 7.70 (7.65–7.74) / 8.65 (8.47–10.18) | 1.451x | 203.91 (195.95–205.63) | 131.78 (126.69–133.44) | 3.00 / 4.00 | match |
| `aliasByNode` | 5.26 (5.23–5.91) / 6.26 (5.88–7.58) | 7.76 (7.64–8.01) / 9.02 (8.30–9.91) | 1.44x | 201.33 (191.75–201.47) | 132.10 (118.08–132.34) | 3.00 / 4.00 | match |
| `scale` | 5.94 (5.39–7.36) / 7.17 (6.41–8.74) | 7.62 (7.52–7.75) / 9.47 (8.66–10.03) | 1.322x | 195.27 (182.42–195.59) | 131.36 (128.27–132.58) | 3.00 / 4.00 | match |
| `offset` | 5.34 (4.95–5.51) / 6.14 (6.02–6.35) | 7.70 (7.66–7.72) / 8.71 (8.27–8.73) | 1.418x | 201.43 (199.98–203.67) | 130.40 (129.68–132.77) | 3.00 / 4.00 | match |
| `sumSeries` | 34.67 (34.64–34.83) / 36.47 (35.76–38.32) | 11.08 (11.06–11.11) / 14.20 (12.59–14.79) | 0.389x | 28.84 (28.73–28.95) | 89.34 (88.42–92.82) | 4.00 / 5.00 | match |
| `averageSeries` | 34.85 (34.76–35.37) / 37.13 (36.98–41.53) | 11.76 (11.00–11.84) / 13.94 (11.87–15.43) | 0.375x | 28.61 (27.95–28.61) | 92.24 (77.86–92.83) | 4.00 / 5.00 | match |
| `maxSeries` | 35.12 (34.97–37.71) / 39.62 (37.31–97.06) | 11.37 (11.22–11.38) / 13.04 (12.62–13.31) | 0.329x | 27.83 (27.06–28.85) | 89.80 (85.32–92.11) | 4.00 / 5.00 | match |
| `minSeries` | 35.07 (34.60–37.17) / 36.90 (36.82–38.87) | 11.05 (11.00–12.45) / 13.81 (11.69–13.82) | 0.374x | 28.41 (25.80–28.56) | 91.28 (89.77–91.65) | 4.00 / 5.00 | match |
| `diffSeries` | 8.17 (7.97–8.30) / 9.62 (9.49–10.26) | 11.36 (11.33–12.50) / 13.67 (12.46–13.79) | 1.421x | 123.00 (117.13–126.41) | 88.86 (72.01–90.59) | 3.00 / 4.00 | match |
| `keepLastValue` | 5.53 (5.44–7.08) / 6.29 (6.22–9.62) | 7.19 (7.13–8.62) / 8.94 (7.93–10.97) | 1.422x | 205.84 (169.87–208.87) | 139.17 (126.37–141.31) | 3.00 / 4.00 | match |
| `transformNull` | 5.89 (5.34–6.08) / 7.19 (6.82–7.32) | 7.38 (7.33–7.72) / 9.00 (8.39–9.64) | 1.251x | 198.51 (175.47–201.10) | 141.41 (140.16–142.06) | 3.00 / 3.00 | match |
| `derivative` | 5.10 (4.86–5.15) / 6.41 (5.61–6.80) | 7.78 (7.70–8.33) / 8.89 (8.87–9.52) | 1.386x | 213.85 (208.99–213.89) | 130.77 (130.11–133.34) | 3.00 / 4.00 | match |
| `nonNegativeDerivative` | 5.07 (4.93–5.83) / 6.22 (6.11–7.17) | 7.85 (7.79–8.34) / 8.55 (8.40–12.26) | 1.375x | 210.64 (201.94–214.08) | 132.57 (130.47–135.50) | 3.00 / 4.00 | match |
| `divideSeries` | 7.85 (7.83–7.98) / 9.24 (9.05–9.29) | 11.52 (11.43–12.08) / 13.24 (12.50–16.24) | 1.433x | 129.68 (128.66–132.07) | 89.86 (89.43–92.13) | 3.00 / 3.00 | match |
| `movingAverage` | 7.92 (7.91–7.98) / 8.94 (8.79–9.87) | 7.76 (7.74–7.93) / 9.41 (9.22–10.24) | 1.054x | 129.49 (127.45–132.58) | 131.56 (129.28–135.34) | 3.00 / 3.00 | match |
| `summarize` | 5.49 (5.42–5.60) / 6.29 (6.21–6.88) | 7.71 (7.60–7.74) / 8.75 (8.32–8.89) | 1.392x | 195.46 (194.43–196.38) | 132.76 (132.16–133.49) | 3.00 / 4.00 | match |
| `seriesByTag` | 7.42 (7.37–7.49) / 8.09 (8.02–8.44) | 7.73 (7.54–7.90) / 8.53 (8.49–10.52) | 1.056x | 177.63 (176.27–178.72) | 133.75 (128.95–135.86) | 3.00 / 3.00 | match |

## Per-function details

| Function | Oracle loaded p95 ms | Subject loaded p95 ms | Oracle CPU ms/req | Subject CPU ms/req | Subject CH query p99 ms | Subject CH queries/run | Verification |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `raw` | 18.35 | 33.80 | 1.43 | 0.76 | 5.00 | 406.00 | 1/1 series, 360 pts, max diff 0.0 |
| `alias` | 21.73 | 35.49 | 1.51 | 0.65 | 5.00 | 402.00 | 1/1 series, 360 pts, max diff 0.0 |
| `aliasByNode` | 21.88 | 34.58 | 1.45 | 0.65 | 5.00 | 402.00 | 1/1 series, 360 pts, max diff 0.0 |
| `scale` | 22.28 | 35.56 | 1.52 | 0.69 | 6.00 | 400.00 | 1/1 series, 360 pts, max diff 0.0 |
| `offset` | 21.20 | 36.52 | 1.48 | 0.74 | 5.00 | 398.00 | 1/1 series, 360 pts, max diff 0.0 |
| `sumSeries` | 142.80 | 49.36 | 18.09 | 2.54 | 6.00 | 276.00 | 1/1 series, 360 pts, max diff 0.0 |
| `averageSeries` | 163.21 | 47.69 | 18.04 | 2.61 | 6.00 | 284.00 | 1/1 series, 360 pts, max diff 0.0 |
| `maxSeries` | 156.42 | 49.01 | 19.11 | 2.68 | 7.00 | 276.00 | 1/1 series, 360 pts, max diff 0.0 |
| `minSeries` | 163.04 | 48.66 | 18.48 | 2.68 | 7.00 | 282.00 | 1/1 series, 360 pts, max diff 0.0 |
| `diffSeries` | 50.75 | 51.00 | 2.45 | 0.94 | 5.00 | 411.00 | 1/1 series, 360 pts, max diff 0.0 |
| `keepLastValue` | 22.96 | 35.64 | 1.42 | 0.67 | 6.00 | 424.00 | 1/1 series, 360 pts, max diff 0.0 |
| `transformNull` | 23.79 | 32.37 | 1.50 | 0.65 | 5.00 | 430.00 | 1/1 series, 360 pts, max diff 0.0 |
| `derivative` | 20.89 | 37.27 | 1.46 | 0.69 | 5.00 | 398.00 | 1/1 series, 359 pts, max diff 0.0 |
| `nonNegativeDerivative` | 20.91 | 35.32 | 1.45 | 0.65 | 5.00 | 406.00 | 1/1 series, 358 pts, max diff 0.0 |
| `divideSeries` | 48.32 | 49.12 | 2.44 | 1.01 | 5.00 | 414.00 | 1/1 series, 360 pts, max diff 0.0 |
| `movingAverage` | 37.44 | 33.77 | 2.70 | 0.73 | 4.00 | 402.00 | 1/1 series, 360 pts, max diff 0.0 |
| `summarize` | 22.99 | 33.16 | 1.49 | 0.73 | 5.00 | 404.00 | 1/1 series, 37 pts, max diff 0.0 |
| `seriesByTag` | 24.41 | 33.32 | 1.86 | 0.88 | 5.00 | 408.00 | 2/2 series, 720 pts, max diff 0.0 |

All 18 functions matched oracle output (22075 measured requests total). ClickHouse query timing source(s): system.query_log. `system.query_log` uses exact quantiles of SELECT `query_duration_ms`; the Prometheus histogram fallback interpolates the shared `brownfield_graphite_api_clickhouse_query_duration_seconds` buckets.

## Gate

**PASS** — 218/218 checks passed.

### Regression vs baseline

| Scope | Metric | Baseline | Current | Change % | Threshold | Status |
| --- | --- | --- | --- | --- | --- | --- |
| `raw` | `latency_p95_ms` | 8.924 | 8.53 | -4.42 | 13.386 | PASS |
| `raw` | `latency_p50_ms` | 7.725 | 7.675 | -0.65 | 11.587 | PASS |
| `raw` | `throughput_req_s` | 135.938 | 133.054 | -2.12 | 88.36 | PASS |
| `raw` | `cpu_ms_per_request` | 0.676 | 0.758 | 12.13 | 1.352 | PASS |
| `raw` | `clickhouse_query_p95_ms` | 3.0 | 4.0 | 33.33 | 7.5 | PASS |
| `alias` | `latency_p95_ms` | 9.027 | 8.65 | -4.18 | 13.54 | PASS |
| `alias` | `latency_p50_ms` | 7.794 | 7.701 | -1.19 | 11.691 | PASS |
| `alias` | `throughput_req_s` | 135.096 | 131.778 | -2.46 | 87.812 | PASS |
| `alias` | `cpu_ms_per_request` | 0.657 | 0.647 | -1.52 | 1.314 | PASS |
| `alias` | `clickhouse_query_p95_ms` | 3.0 | 4.0 | 33.33 | 7.5 | PASS |
| `aliasByNode` | `latency_p95_ms` | 8.416 | 9.018 | 7.15 | 12.624 | PASS |
| `aliasByNode` | `latency_p50_ms` | 7.614 | 7.757 | 1.88 | 11.421 | PASS |
| `aliasByNode` | `throughput_req_s` | 133.283 | 132.103 | -0.89 | 86.634 | PASS |
| `aliasByNode` | `cpu_ms_per_request` | 0.64 | 0.647 | 1.09 | 1.28 | PASS |
| `aliasByNode` | `clickhouse_query_p95_ms` | 4.0 | 4.0 | 0.0 | 10.0 | PASS |
| `scale` | `latency_p95_ms` | 8.186 | 9.474 | 15.73 | 12.279 | PASS |
| `scale` | `latency_p50_ms` | 7.568 | 7.615 | 0.62 | 11.352 | PASS |
| `scale` | `throughput_req_s` | 129.036 | 131.358 | 1.8 | 83.873 | PASS |
| `scale` | `cpu_ms_per_request` | 0.718 | 0.693 | -3.48 | 1.436 | PASS |
| `scale` | `clickhouse_query_p95_ms` | 4.0 | 4.0 | 0.0 | 10.0 | PASS |
| `offset` | `latency_p95_ms` | 8.259 | 8.71 | 5.46 | 12.389 | PASS |
| `offset` | `latency_p50_ms` | 7.569 | 7.697 | 1.69 | 11.354 | PASS |
| `offset` | `throughput_req_s` | 132.834 | 130.4 | -1.83 | 86.342 | PASS |
| `offset` | `cpu_ms_per_request` | 0.676 | 0.739 | 9.32 | 1.352 | PASS |
| `offset` | `clickhouse_query_p95_ms` | 3.0 | 4.0 | 33.33 | 7.5 | PASS |
| `sumSeries` | `latency_p95_ms` | 12.684 | 14.203 | 11.98 | 19.026 | PASS |
| `sumSeries` | `latency_p50_ms` | 10.922 | 11.083 | 1.47 | 16.383 | PASS |
| `sumSeries` | `throughput_req_s` | 90.136 | 89.339 | -0.88 | 58.588 | PASS |
| `sumSeries` | `cpu_ms_per_request` | 2.609 | 2.536 | -2.8 | 5.218 | PASS |
| `sumSeries` | `clickhouse_query_p95_ms` | 5.0 | 5.0 | 0.0 | 12.5 | PASS |
| `averageSeries` | `latency_p95_ms` | 12.159 | 13.935 | 14.61 | 18.239 | PASS |
| `averageSeries` | `latency_p50_ms` | 11.079 | 11.758 | 6.13 | 16.619 | PASS |
| `averageSeries` | `throughput_req_s` | 94.183 | 92.242 | -2.06 | 61.219 | PASS |
| `averageSeries` | `cpu_ms_per_request` | 2.552 | 2.606 | 2.12 | 5.104 | PASS |
| `averageSeries` | `clickhouse_query_p95_ms` | 5.0 | 5.0 | 0.0 | 12.5 | PASS |
| `maxSeries` | `latency_p95_ms` | 12.41 | 13.043 | 5.1 | 18.615 | PASS |
| `maxSeries` | `latency_p50_ms` | 11.622 | 11.373 | -2.14 | 17.433 | PASS |
| `maxSeries` | `throughput_req_s` | 94.957 | 89.804 | -5.43 | 61.722 | PASS |
| `maxSeries` | `cpu_ms_per_request` | 2.534 | 2.681 | 5.8 | 5.068 | PASS |
| `maxSeries` | `clickhouse_query_p95_ms` | 5.0 | 5.0 | 0.0 | 12.5 | PASS |
| `minSeries` | `latency_p95_ms` | 12.303 | 13.808 | 12.23 | 18.455 | PASS |
| `minSeries` | `latency_p50_ms` | 11.066 | 11.046 | -0.18 | 16.599 | PASS |
| `minSeries` | `throughput_req_s` | 94.429 | 91.278 | -3.34 | 61.379 | PASS |
| `minSeries` | `cpu_ms_per_request` | 2.517 | 2.681 | 6.52 | 5.034 | PASS |
| `minSeries` | `clickhouse_query_p95_ms` | 5.0 | 5.0 | 0.0 | 12.5 | PASS |
| `diffSeries` | `latency_p95_ms` | 13.209 | 13.667 | 3.47 | 19.813 | PASS |
| `diffSeries` | `latency_p50_ms` | 11.442 | 11.36 | -0.72 | 17.163 | PASS |
| `diffSeries` | `throughput_req_s` | 91.758 | 88.864 | -3.15 | 59.643 | PASS |
| `diffSeries` | `cpu_ms_per_request` | 0.922 | 0.935 | 1.41 | 1.844 | PASS |
| `diffSeries` | `clickhouse_query_p95_ms` | 3.0 | 4.0 | 33.33 | 7.5 | PASS |
| `keepLastValue` | `latency_p95_ms` | 8.579 | 8.943 | 4.24 | 12.869 | PASS |
| `keepLastValue` | `latency_p50_ms` | 7.483 | 7.188 | -3.94 | 11.224 | PASS |
| `keepLastValue` | `throughput_req_s` | 144.457 | 139.172 | -3.66 | 93.897 | PASS |
| `keepLastValue` | `cpu_ms_per_request` | 0.636 | 0.674 | 5.97 | 1.272 | PASS |
| `keepLastValue` | `clickhouse_query_p95_ms` | 3.0 | 4.0 | 33.33 | 7.5 | PASS |
| `transformNull` | `latency_p95_ms` | 8.011 | 8.997 | 12.31 | 12.016 | PASS |
| `transformNull` | `latency_p50_ms` | 7.206 | 7.38 | 2.41 | 10.809 | PASS |
| `transformNull` | `throughput_req_s` | 144.214 | 141.413 | -1.94 | 93.739 | PASS |
| `transformNull` | `cpu_ms_per_request` | 0.682 | 0.651 | -4.55 | 1.364 | PASS |
| `transformNull` | `clickhouse_query_p95_ms` | 3.0 | 3.0 | 0.0 | 7.5 | PASS |
| `derivative` | `latency_p95_ms` | 8.39 | 8.889 | 5.95 | 12.585 | PASS |
| `derivative` | `latency_p50_ms` | 7.638 | 7.78 | 1.86 | 11.457 | PASS |
| `derivative` | `throughput_req_s` | 132.494 | 130.768 | -1.3 | 86.121 | PASS |
| `derivative` | `cpu_ms_per_request` | 0.735 | 0.69 | -6.12 | 1.47 | PASS |
| `derivative` | `clickhouse_query_p95_ms` | 4.0 | 4.0 | 0.0 | 10.0 | PASS |
| `nonNegativeDerivative` | `latency_p95_ms` | 9.073 | 8.555 | -5.71 | 13.61 | PASS |
| `nonNegativeDerivative` | `latency_p50_ms` | 7.63 | 7.852 | 2.91 | 11.445 | PASS |
| `nonNegativeDerivative` | `throughput_req_s` | 130.133 | 132.573 | 1.88 | 84.586 | PASS |
| `nonNegativeDerivative` | `cpu_ms_per_request` | 0.686 | 0.65 | -5.25 | 1.372 | PASS |
| `nonNegativeDerivative` | `clickhouse_query_p95_ms` | 4.0 | 4.0 | 0.0 | 10.0 | PASS |
| `divideSeries` | `latency_p95_ms` | 13.784 | 13.245 | -3.91 | 20.676 | PASS |
| `divideSeries` | `latency_p50_ms` | 11.889 | 11.518 | -3.12 | 17.834 | PASS |
| `divideSeries` | `throughput_req_s` | 86.19 | 89.861 | 4.26 | 56.023 | PASS |
| `divideSeries` | `cpu_ms_per_request` | 1.032 | 1.014 | -1.74 | 2.064 | PASS |
| `divideSeries` | `clickhouse_query_p95_ms` | 4.0 | 3.0 | -25.0 | 10.0 | PASS |
| `movingAverage` | `latency_p95_ms` | 8.628 | 9.415 | 9.12 | 12.942 | PASS |
| `movingAverage` | `latency_p50_ms` | 7.881 | 7.764 | -1.48 | 11.822 | PASS |
| `movingAverage` | `throughput_req_s` | 131.615 | 131.555 | -0.05 | 85.55 | PASS |
| `movingAverage` | `cpu_ms_per_request` | 0.647 | 0.728 | 12.52 | 1.294 | PASS |
| `movingAverage` | `clickhouse_query_p95_ms` | 4.0 | 3.0 | -25.0 | 10.0 | PASS |
| `summarize` | `latency_p95_ms` | 9.639 | 8.754 | -9.18 | 14.458 | PASS |
| `summarize` | `latency_p50_ms` | 7.998 | 7.705 | -3.66 | 11.997 | PASS |
| `summarize` | `throughput_req_s` | 131.216 | 132.759 | 1.18 | 85.29 | PASS |
| `summarize` | `cpu_ms_per_request` | 0.65 | 0.732 | 12.62 | 1.3 | PASS |
| `summarize` | `clickhouse_query_p95_ms` | 4.0 | 4.0 | 0.0 | 10.0 | PASS |
| `seriesByTag` | `latency_p95_ms` | 8.505 | 8.534 | 0.34 | 12.758 | PASS |
| `seriesByTag` | `latency_p50_ms` | 7.565 | 7.73 | 2.18 | 11.348 | PASS |
| `seriesByTag` | `throughput_req_s` | 132.395 | 133.751 | 1.02 | 86.057 | PASS |
| `seriesByTag` | `cpu_ms_per_request` | 0.891 | 0.882 | -1.01 | 1.782 | PASS |
| `seriesByTag` | `clickhouse_query_p95_ms` | 4.0 | 3.0 | -25.0 | 10.0 | PASS |
| `subject` | `peak_rss_mb` | 5.51 | 5.38 | -2.36 | 9.918 | PASS |

## Notes

- Graphite-web's `runserver` is threaded; `graphite-api-rs`'s `tiny_http` server handles requests on one thread. Throughput reflects the implementations as shipped.
- Each subject render performs a ClickHouse metadata query plus data fetch query(ies); ClickHouse query counts and latencies include both.
- Numbers describe the recorded shared sandbox host and configuration, not a production SLA. See `bench/README.md` for caveats and baseline reproducibility.
