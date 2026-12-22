# graphite-api-rs

> **Status: `Partial slice`** — Oracle: `graphite-web` v`1.1.10` (`6d5d845303eba9d1a2feeec58176420543374991`). Proof last verified `2026-12-20`. Query/render/tag slice passes conformance; the 78 Lean theorems/lemmas are model-level specification checks (28 use `native_decide`), not implementation refinement, so implementation refinement is pending and no capability is Proven drop-in.

Rust port of the `graphite-api` query/render surface backed by ClickHouse, for
the Brownfield Graphite golden-signal slice (BRO-4). The legacy `graphite-api`
oracle profile is pinned at v`1.1.3` (`00a0e5bae2c03b9b824b6e22341525ef7ee0a91c`)
by the approved drop-in contract v0.1.0
(`graphite-rs-stack/docs/contract/drop-in.md`). The implemented query/render/tag
surface passes every conformance signal applicable to its claimed capabilities. The
core grid, starter function, legacy `movingAverage`, and tag contract behaviors are
model-checked in Lean 4 as 78 model-level **specification checks** (properties of the
Lean model and contract examples, 28 checked with `native_decide`); none binds this
Rust code to Lean, and **implementation refinement — that this Rust code refines the
Lean model — is not proved**, so no surface is **Proven drop-in**. Signals still
skipped in a full stack run are owned by other components: `pickle-ingest` (ingest
port) and `config-valid`/`config-invalid` (go-carbon config check). Items that are not
proven or not implemented are listed explicitly in
[Compatibility matrix](#compatibility-matrix), [`docs/lean-proofs.md`](docs/lean-proofs.md),
and [`docs/oracle-behaviour.md`](docs/oracle-behaviour.md).

### Proof status vocabulary

Shared across the Brownfield component READMEs (README Proof Wall standard, BRO-10):

| Status | Meaning |
| --- | --- |
| **Proven drop-in** | Behaves as the pinned oracle does, backed by parity/conformance evidence **and** a Lean 4 implementation-refinement proof linking the Rust code to the contract model. |
| **Tested (proof pending)** | Parity/conformance evidence shows behaviour matches the pinned oracle; the Lean implementation-refinement proof is absent or partial. Model-only Lean is noted "specification check (model scope only)"; it is not implementation refinement. |
| **Partial** | Only part of the capability is implemented or matches, or evidence covers only a subset; open, tracked for closure. |
| **Gap** | In-contract capability that is missing or mismatched; open, tracked for closure. |
| **Out of scope** | Deliberately excluded from the drop-in claim, documented in an ADR or the drop-in contract §2. |

No row in this repository is currently **Proven drop-in**.

## What it implements

- `GET /render` — Graphite render API.
  - Parameters: repeated `target`, `from`, `until`, `format=json|msgpack|csv`,
    optional `maxDataPoints`, optional absolute `now`.
  - `POST` with `application/x-www-form-urlencoded` is accepted for the same
    endpoints.
  - Graphite-web grid semantics `(from, until]`: the lower bound is
    exclusive, the upper bound is inclusive, and an existing series renders on
    the full aligned grid from the first step-aligned slot strictly after
    `from` through `until`. Missing and leading steps render as `null`; an
    existing series over a window with no samples returns the aligned (all
    `null`) grid rather than `[]`. Unknown metrics, windows entirely in the
    future, or windows entirely beyond `RETENTION_SECONDS` return `[]`.
  - Future clipping (`DROP-TIME-03`): `until` is clamped to the reference
    wall-clock `now`; windows starting after `now` return `[]`.
  - Retention bounds (`DROP-API-02`, `DROP-STO-02`): the render fetch mirrors
    Whisper's retention check using `RETENTION_SECONDS` (default 24 hours);
    windows crossing the retention boundary are clipped to it.
- `GET /metrics/find?query=...&format=treejson|completer` —
  metric discovery/autocomplete matching the pinned `graphite-api` v1.1.3
  (`00a0e5b`) oracle: default `treejson`, `wildcards`, `from`/`until`
  validation, `errors` JSON shape, JSONP callbacks on `jsonify` paths, Python
  per-segment `fnmatch` matching with 1.1.3's single-pass `{a,b}` brace
  expansion, and canonical tagged leaf names. Additive extensions beyond
  1.1.3: `format=json` (ClickHouse stored coverage `[min_ts, max_ts + 60]`
  intervals), `format=nodelist` with `position`, and `format=msgpack` for
  graphite-web's `RemoteFinder` (shape `path`, `is_leaf`, `intervals`).
- `GET /metrics` — Graphite metric discovery (alias of `/metrics/find`; missing
  `query` returns the oracle's `400` `{"errors":{"query":"this parameter is
  required."}}`). Prometheus is served on the dedicated `PROMETHEUS_ADDR`
  listener.
- `GET /metrics/expand?query=...` — expanded metric list matching the pinned
  `graphite-api` v1.1.3 oracle: repeated `query`, `leavesOnly`, `groupByExpr`,
  and `errors` JSON validation.
- `GET`/`POST /tags/autoComplete/tags` — Graphite-web tag autocomplete used by
  graphite-web's `RemoteFinder` (Grafana Graphite datasource tag fetch):
  `tagPrefix`, `limit`, repeated `expr`/`expr[]`, and `local` are accepted and
  the response is a deterministically sorted JSON string list (an empty match
  is `[]`, never 404).
- `GET`/`POST /tags/autoComplete/values` — Graphite-web tag value autocomplete:
  `tag` (required; `400 {"error":"no tag specified"}` when absent), `valuePrefix`,
  `limit`, repeated `expr`/`expr[]`, and `local`; returns a sorted JSON string
  list.
- `GET /metrics/index.json` — canonical metric names.
- `GET /version` — API version string.
- `GET /healthz`, `GET /readyz` on the Graphite port (`9112`-style Prometheus
  listener also serves `/health` and `/healthz`). `/readyz` checks ClickHouse
  connectivity (`SELECT 1`) and probes the configured
  `CLICKHOUSE_DATABASE.CLICKHOUSE_TABLE` (`SELECT 1 FROM <db>.<table> LIMIT 0`),
  returning HTTP 503 when the database/table is missing, renamed, or unreadable
  (including auth failures) and recovering to 200 when it is restored.
- **graphite-web remote-storage compatibility** — every render response is now
  aligned to the requested grid with leading `null`s, so graphite-web's
  `RemoteReader` (`local=1`/`noCache=1`) and direct API/conformance clients
  observe the same `DROP-API-02` grid shape.

### Starter functions

Approved contract set (`graphite-rs-stack/docs/contract/functions.md`):

| Function | Notes |
| --- | --- |
| `sumSeries`, `averageSeries`, `maxSeries` | Align operands on the query grid and ignore missing operands. |
| `diffSeries` | Pinned Graphite edge behavior: first operand missing + second present returns the present operand unchanged. |
| `scale`, `offset` | Preserve nulls and timestamps. |
| `aliasByNode` | Zero-based (negative allowed) dot-separated node selection. |
| `alias` | Replaces the output name. |
| `keepLastValue` | Carries the last present value forward; optional max gap argument. |
| `transformNull` | Replaces nulls with the supplied default (0 when omitted). |
| `derivative` | First-order difference; first step and steps after a gap are null. |
| `nonNegativeDerivative` | First step null, increase yields delta, decrease yields null (optional max/min arguments supported). |
| `divideSeries` | Dividend list divided by a single divisor series. |
| `movingAverage` | Trailing window including the current step on the default `graphite-web` profile; `GRAPHITE_API_PROFILE=graphite-api` selects the pinned legacy one-step-lag override. |
| `summarize` | Epoch-aligned interval buckets spanning the aligned grid; `sum`, `avg`, `min`, `max`, `last`; empty and trailing buckets emit `null`. |
| `seriesByTag` | Equality tag predicates; returns canonical tagged series and `tags` maps. |
| `minSeries` (plus `sum`/`avg`/`max`/`min` aliases) | Stack golden-fixture function set. |

Tag handling normalizes on read: stored metric names with `;k=v` segments are
parsed, keys are sorted lexicographically, repeated keys keep the last value,
malformed segments (no `key=value`) are dropped from discovery and render, and
the JSON `tags` object includes `name` plus the canonical tags. Tag autocomplete
is served over the same canonical ClickHouse-backed tag data: every valid metric
contributes its implicit `name` tag and `;k=v` tags, repeated `expr`/`expr[]`
predicates support `=`, `!=`, `=~`, and `!=~` (start-anchored), and results are
unique, lexicographically sorted, and limited (default 100).

### ClickHouse query safety and bounds

- Metric names and glob patterns are never interpolated into SQL. Exact-name
  reads use chunked `metric IN ({m0:String}, ...)` with values in ClickHouse
  HTTP `param_mN` parameters (at most 400 names per query). Wildcard `/render`
  patterns are translated to a superset RE2 regex passed as `param_f0` and
  applied with `match(metric, {f0:String})`; Rust re-checks (or falls back to
  chunked exact names for reordered tagged raw names), so semantics and results
  stay identical while a broad wildcard does not fan out into one HTTP
  parameter per matched series (BRO-212).
- Database and table names are validated as simple SQL identifiers before use
  as backtick-quoted identifiers.
- Point-value reads use `FINAL` for `ReplacingMergeTree` duplicate collapse.
  The metadata catalog query omits `FINAL`: `min`/`max` of `timestamp` are
  invariant under duplicate collapse because duplicates share the
  `(metric, timestamp)` ordering key, so `GROUP BY metric` returns identical
  bounds without a full-table merge scan.
- ClickHouse HTTP response bodies are read through `Response::into_reader`
  rather than `Response::into_string()`, which caps bodies at 10 MiB and
  failed with `failed to read ClickHouse response: response too big for
  into_string` on large metric catalogs (BRO-192).
- The canonical metric catalog is cached for up to 2 s (mirroring graphite-web
  `FIND_CACHE_DURATION = 2`) once it holds at least 10,000 metrics; smaller
  catalogs are queried on every request so read-after-write visibility stays
  immediate.
- Requests are bounded by `MAX_RANGE_SECONDS` (default 31 days) and a
  100,000 grid-point cap; non-finite values are rejected.
- Integration tests assert the generated SQL contains placeholders, contains
  no literal metric name, carries wildcard regexes in `param_f0`, and keeps
  exact-name parameters in `param_mN`.
- Set `GRAPHITE_API_TRACE_TIMINGS=1` to log per-stage `/render` timings to
  stderr (`catalog_metadata_query`, `catalog_build`, `glob_match`,
  `series_expand`, `clickhouse_read`, `assemble`, `encode`). Off by default.

## Prometheus instrumentation

Implements the shared Brownfield metrics contract
(`graphite-rs-stack/docs/metrics-contract.md` section 3.4) on a dedicated
listener (`PROMETHEUS_ADDR`, compose value `0.0.0.0:9112`), keeping Graphite
`/metrics` discovery on the API port:

| Metric | Type | Labels |
| --- | --- | --- |
| `brownfield_graphite_api_build_info` | gauge | `component`, `version` |
| `brownfield_graphite_api_http_requests_total` | counter | `method`, `route`, `status` |
| `brownfield_graphite_api_http_request_duration_seconds` | histogram | `method`, `route` |
| `brownfield_graphite_api_query_errors_total` | counter | `route` |
| `brownfield_graphite_api_http_errors_total` | counter | — |
| `brownfield_graphite_api_render_function_requests_total` | counter | `function` |
| `brownfield_graphite_api_clickhouse_queries_total` | counter | — |
| `brownfield_graphite_api_clickhouse_query_errors_total` | counter | — |
| `brownfield_graphite_api_clickhouse_query_rows_total` | counter | — |
| `brownfield_graphite_api_clickhouse_query_duration_seconds` | histogram | — |

Routes are `render`, `find`, `expand`, `index`, `version`, `root`, `other`.
Methods normalize to `GET`, `POST`, `HEAD`, `OPTIONS`, `other`. Starter
functions (the contract set plus stack golden fixtures) and `other` are
initialized to zero; unknown function names collapse to `other`. Histograms use
the shared buckets `0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
10.0` plus `+Inf`. There is no render response cache, and the internal
large-catalog metadata cache exports no cache metrics.

## Configuration

Environment variables (names match the `graphite-rs-stack` Compose contract so
the binary is swappable):

| Variable | Default | Notes |
| --- | --- | --- |
| `CLICKHOUSE_URL` | `http://127.0.0.1:8123` | ClickHouse HTTP endpoint |
| `CLICKHOUSE_DATABASE` | `graphite` | Simple identifier |
| `CLICKHOUSE_TABLE` | `metrics` | Simple identifier |
| `CLICKHOUSE_USER` | `brownfield` | Sent as `X-ClickHouse-User` |
| `CLICKHOUSE_PASSWORD` | `brownfield-demo` | Sent as `X-ClickHouse-Key` |
| `HTTP_ADDR` | `0.0.0.0:8080` | Graphite-compatible listen address |
| `PROMETHEUS_ADDR` | `0.0.0.0:9112` | Dedicated Prometheus listener; empty string falls back to serving Prometheus on `HTTP_ADDR/metrics` |
| `DEFAULT_STEP_SECONDS` | `60` | Must be > 0 |
| `MAX_RANGE_SECONDS` | `2678400` (31 days) | Must be > 0 |
| `RETENTION_SECONDS` | `86400` (24 hours) | Must be > 0; Whisper-compatible render window bound |
| `GRAPHITE_API_PROFILE` | `graphite-web` | `graphite-web` or `graphite-api` (legacy `movingAverage` override) |

Legacy `graphite-api` YAML/Python configuration files are not parsed. Setting
`GRAPHITE_API_CONFIG` is rejected at startup with an explicit diagnostic that
names the supported environment variables; invalid values fail fast with exit
code 2.

## Build, test, and run

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin graphite-api
./target/release/graphite-api   # listens on HTTP_ADDR and PROMETHEUS_ADDR
```

### Live verification against ClickHouse

`scripts/verify_live.py` seeds 116 points (the 80 golden-signal fixture points
plus the starter-contract function/tag fixtures) into `graphite.metrics`,
creates the schema if needed, then verifies the running binary, including the
dedicated Prometheus listener and Graphite `/metrics` discovery:

```bash
cargo build --release --bin graphite-api
CLICKHOUSE_URL=http://127.0.0.1:8123 \
CLICKHOUSE_USER=brownfield CLICKHOUSE_PASSWORD=brownfield-demo \
HTTP_ADDR=127.0.0.1:8080 PROMETHEUS_ADDR=127.0.0.1:9112 \
./target/release/graphite-api &
CLICKHOUSE_URL=http://127.0.0.1:8123 \
CLICKHOUSE_USER=brownfield CLICKHOUSE_PASSWORD=brownfield-demo \
GRAPHITE_API_URL=http://127.0.0.1:8080 \
GRAPHITE_API_PROMETHEUS_URL=http://127.0.0.1:9112 \
python3 scripts/verify_live.py
```

The live readiness regression test (missing database/table, renamed table, and
recovery) is `#[ignore]`d by default and runs in the CI `rust` job with
`--ignored`:

```bash
CLICKHOUSE_URL=http://127.0.0.1:8123 \
CLICKHOUSE_USER=brownfield CLICKHOUSE_PASSWORD=brownfield-demo \
CLICKHOUSE_DATABASE=graphite \
cargo test --test live_readiness -- --ignored --nocapture
```

### Golden-signal conformance suite

Run from `graphite-rs-stack` (the suite home) against a running stack or local
processes. With the Compose stack:

```bash
python3 -m conformance run \
  --target targets/graphite-rs-stack.json \
  --report reports/graphite-rs-stack.json
```

Against locally started processes, copy the target and add
`--no-lifecycle`. The local run on 2026-12-17 (interim stack ingest +
this API + ClickHouse 27.1.1, capabilities `ingest.plaintext`, `render`,
`tags`, `storage`) passed **13/13 applicable signals**; `pickle-ingest`,
`config-valid`, and `config-invalid` were skipped because the stack does not
claim those capabilities yet. The legacy `graphite-api` profile run
(`GRAPHITE_API_PROFILE=graphite-api`) passed the `function-moving-average`
signal's pinned override.

### Lean 4 compatibility proofs (model-level specification checks; implementation refinement not proved)

```bash
cd proofs/lean
lake build
```

Requires the Lean toolchain pinned by `proofs/lean/lean-toolchain`
(`leanprover/lean4:v4.37.1`). See [`docs/lean-proofs.md`](docs/lean-proofs.md)
for theorem coverage and the exact list of unproven surfaces. The project has 78
theorems/lemmas with 0 `sorry`: all are model-level **specification checks** of the
Lean model and contract examples, 28 are checked with `native_decide` (17 in
`Functions.lean`, 11 in `Tags.lean`), and none binds the Rust implementation to the
Lean model. They do **not** prove implementation refinement; that proof is pending.

### CI

`.github/workflows/ci.yml` runs formatting, clippy, unit + integration tests,
the live ClickHouse verification (ClickHouse service container), the short
query/render performance gate (`bench/bench.py`, against the pinned graphite-web
1.1.10 oracle), and `lake build` for the Lean proofs. Golden-signal parity is
gated by `graphite-rs-stack`'s `rust-compose` CI job against
`targets/graphite-rs-stack.json`. The weekly/manual
`.github/workflows/bench.yml` runs the full benchmark, baseline regression
gate, and soak; see [Performance and soak](#performance-and-soak) and
[`bench/README.md`](bench/README.md).

## Performance and soak

Performance claims for `graphite-api-rs` are measured by the reproducible harness in
[`bench/`](bench/README.md) against the pinned upstream oracle: **graphite-web 1.1.10**
(`6d5d845303eba9d1a2feeec58176420543374991`) reading Whisper 1.1.10 files (`60s:24h`
archive). The subject is the `graphite-api-rs` release binary reading ClickHouse.
Response parity is verified before measurement; the 18 measured render queries cover raw
passthrough plus `alias`, `aliasByNode`, `scale`, `offset`, `sumSeries`, `averageSeries`,
`maxSeries`, `minSeries`, `diffSeries`, `keepLastValue`, `transformNull`, `derivative`,
`nonNegativeDerivative`, `divideSeries`, `movingAverage`, `summarize`, and `seriesByTag`.

Published run (2026-12-17, commit `0c5d6d0`, AMD Ryzen 7 5700G, 16 CPUs, kernel
6.18.58.1-microsoft-standard-WSL2, shared sandbox VM; 3 alternating repeats pinned to 2
CPUs; deterministic 63-series × 360-slot / 6-hour dataset = 22,590 points; Graphite-web
caches disabled; ClickHouse 27.1.1.490 with `system.query_log` enabled; 25 sequential
latency iterations and 1.5 s × 4 closed-loop clients per function per server per repeat).
Values are medians; min–max ranges, CPU per request, loaded p95, and per-run evidence are in
[`bench/results/latest.md`](bench/results/latest.md) and
[`bench/results/latest.json`](bench/results/latest.json). All 18 queries matched the oracle
exactly (`max_abs_diff=0.0`).

| Function | Oracle p50 / p95 ms | Subject p50 / p95 ms | Oracle req/s | Subject req/s | Subject CH query p50 / p95 ms |
| --- | --- | --- | --- | --- | --- |
| `raw` | 4.68 / 5.68 | 7.67 / 8.53 | 240.74 | 133.05 | 3.00 / 4.00 |
| `alias` | 5.20 / 5.96 | 7.70 / 8.65 | 203.91 | 131.78 | 3.00 / 4.00 |
| `aliasByNode` | 5.26 / 6.26 | 7.76 / 9.02 | 201.33 | 132.10 | 3.00 / 4.00 |
| `scale` | 5.94 / 7.17 | 7.62 / 9.47 | 195.27 | 131.36 | 3.00 / 4.00 |
| `offset` | 5.34 / 6.14 | 7.70 / 8.71 | 201.43 | 130.40 | 3.00 / 4.00 |
| `sumSeries` | 34.67 / 36.47 | 11.08 / 14.20 | 28.84 | 89.34 | 4.00 / 5.00 |
| `averageSeries` | 34.85 / 37.13 | 11.76 / 13.94 | 28.61 | 92.24 | 4.00 / 5.00 |
| `maxSeries` | 35.12 / 39.62 | 11.37 / 13.04 | 27.83 | 89.80 | 4.00 / 5.00 |
| `minSeries` | 35.07 / 36.90 | 11.05 / 13.81 | 28.41 | 91.28 | 4.00 / 5.00 |
| `diffSeries` | 8.17 / 9.62 | 11.36 / 13.67 | 123.00 | 88.86 | 3.00 / 4.00 |
| `keepLastValue` | 5.53 / 6.29 | 7.19 / 8.94 | 205.84 | 139.17 | 3.00 / 4.00 |
| `transformNull` | 5.89 / 7.19 | 7.38 / 9.00 | 198.51 | 141.41 | 3.00 / 3.00 |
| `derivative` | 5.10 / 6.41 | 7.78 / 8.89 | 213.85 | 130.77 | 3.00 / 4.00 |
| `nonNegativeDerivative` | 5.07 / 6.22 | 7.85 / 8.55 | 210.64 | 132.57 | 3.00 / 4.00 |
| `divideSeries` | 7.85 / 9.24 | 11.52 / 13.24 | 129.68 | 89.86 | 3.00 / 3.00 |
| `movingAverage` | 7.92 / 8.94 | 7.76 / 9.41 | 129.49 | 131.56 | 3.00 / 3.00 |
| `summarize` | 5.49 / 6.29 | 7.71 / 8.75 | 195.46 | 132.76 | 3.00 / 4.00 |
| `seriesByTag` | 7.42 / 8.09 | 7.73 / 8.53 | 177.63 | 133.75 | 3.00 / 3.00 |

Peak RSS was 58.75 MB for the Graphite-web oracle process and 5.38 MB for the
`graphite-api-rs` process. Wildcard 20-series aggregations are faster on the Rust subject
(`sumSeries` p95 14.20 ms vs 36.47 ms; 89.34 vs 28.84 req/s) because Graphite-web fetches
and processes 20 Whisper files in Python, while simple single-series queries are faster on
Graphite-web (`raw` p50 4.68 ms vs 7.67 ms; 240.74 vs 133.05 req/s) because every subject
render issues a ClickHouse metadata SELECT plus a data SELECT over HTTP and `tiny_http`
serves one request at a time. ClickHouse SELECT p50/p95 was 3–4 / 3–5 ms across all
functions.

Soak (2026-12-17, commit `21b3723`, 180 s at 40 req/s = 7,200 requests + 400
post-restart requests, all 18 queries mixed): **PASS — 17/17 assertions** — zero failed
requests, zero ClickHouse query errors, sustained p95 12.57 ms, peak RSS 4.96 MB (0.27 MB
growth), 15,200 ClickHouse queries with zero errors; all six retention/window probes
passed before and after restart (`from` exclusive / `until` inclusive, stale 25h-old point
outside the active window, future clipping, `MAX_RANGE_SECONDS` rejection); SIGTERM stop
exit `-15` left 22,594 ClickHouse rows unchanged, restart became ready in 0.15 s with
identical canonical responses, and the post-restart phase passed at p95 12.46 ms. See
[`bench/results/soak-latest.md`](bench/results/soak-latest.md).

**Caveats:** the oracle renders from local Whisper files inside the Python process and the
subject from ClickHouse over HTTP, so latency/throughput/CPU compare complete render paths
over different storage engines; ClickHouse query latency is subject-only (not a
Python-vs-Rust storage comparison). Graphite-web's dev server is threaded while
`graphite-api-rs` is single-threaded. Effective 24h ingest retention is owned by ingest
(verified by the go-carbon-rs soak, BRO-19 counterpart); the API is read-only and its soak
covers query-time window/future-clipping/range bounds. `graphite-api-rs` has no custom
SIGTERM handler, so the soak records termination by signal and verifies clean restart; the
import-only Cairo stub covers graphite-web's unused image renderer on hosts without Cairo.
The full benchmark, baseline regression gate, and soak are wired into the weekly/manual
`bench.yml` workflow and PRs run the short `performance-gate` job; hosted-runner calibration
and CLI `--profile graphite-api` legacy-oracle benchmarking remain pending. Numbers are
evidence for the recorded shared host, not a production SLA.

## Stack integration (`graphite-rs-stack`)

`graphite-rs-stack/docker/graphite-api.Dockerfile` builds this repository at a
pinned commit and runs the binary as the `graphite-api` Compose service. It
keeps the service name and ports (`8080` Graphite API, `9112` Prometheus),
preserves the msgpack find shape (`name`, `pathExpression`, `start`, `end`,
`step`, `values`), and consumes the same `CLICKHOUSE_*` environment contract.
The stack's golden render checks use the contract `(from, until]` window
(`from = seed_start - 60`, `until = seed_start + 19*60` for the 20-point
fixtures).

## Compatibility matrix

Statuses use the shared vocabulary above. Model-level Lean specification checks are
cited as evidence but never satisfy **Proven drop-in** without an
implementation-refinement proof; none exists yet in this repository, so every row is
**Tested (proof pending)**, **Partial**, or **Out of scope**. Every Lean citation is
marked "specification check (model scope only)"; 28 of the 78 declarations use
`native_decide` and none binds this Rust code. The per-clause proof-status table is
[`docs/proof-status.md`](docs/proof-status.md), checked by CI; the stack-wide
implementation-refinement definition, plan, cost and decision are in
[graphite-rs-stack ADR 0002](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/adr/0002-lean-implementation-refinement-proof-bar.md)
and the
[Lean implementation-refinement plan](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/plan/lean-implementation-refinement.md).

| Capability | Oracle (pinned version) | Rust | Evidence | Status |
| --- | --- | --- | --- | --- |
| Render grid (`DROP-API-02`) | Yes | Aligned `(from, until]` grid from the first aligned slot after `from`; leading/trailing `null` padding; existing series over an empty-data window returns the aligned `null` grid; future/out-of-retention windows return `[]` | Specification check (model scope only): [`Grid.lean`](proofs/lean/GraphiteApiProofs/Grid.lean) theorems (`from_excluded`, `until_included`, `grid_head`, `grid_last_mem`, `renderValuesOf_get`, `grid_length`, `empty_data_window_renders_aligned_nulls`); unit tests; conformance [`plaintext-gauge`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/plaintext-gauge) and `function-*`; BRO-49 aligned the grid with both pinned Graphite-web 1.1.10 / graphite-api 1.1.3 (adversarial `raw-leading-gap`, `raw-no-samples-window`, stack cases) | **Tested (proof pending)** |
| JSON response shape (`DROP-API-01`, `DROP-API-03`) | Yes | `target`, `datapoints` as `[value, timestamp]`, strictly increasing timestamps | Specification check (model scope only): [`Grid.lean`](proofs/lean/GraphiteApiProofs/Grid.lean) (`grid_strictMono`, `renderValuesOf_length`); integration tests [`http_integration.rs`](crates/api/tests/http_integration.rs); conformance | **Tested (proof pending)** |
| `sumSeries` / `averageSeries` / `maxSeries` (`DROP-FN-01`) | Yes | Missing operands ignored; aligned combine values | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`sumAt_*`, `averageAt_*`, `maxAt_*`, `combine_contract_example`); golden fixture; conformance [`function-combine`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-combine) | **Tested (proof pending)** |
| `minSeries` | Yes | Missing operands ignored | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`minAt_*`); golden fixture; live run | **Tested (proof pending)** |
| `diffSeries` (`DROP-FN-01`) | Yes | Both present → `a-b`; first missing + second present → second unchanged | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`diffAt_pinned_edge`, `combine_contract_example`); conformance [`function-combine`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-combine) | **Tested (proof pending)** |
| `scale`, `offset` (`DROP-FN-02`) | Yes | Nulls preserved, present values transformed, canonical names | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`scale_*`, `offset_*`); golden fixture; conformance [`function-transforms`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-transforms); BRO-48 adversarial corpus covers `%g` name formatting (`1e+06`, `1e-06`) and `0.0`/negative/overflow transforms | **Tested (proof pending)** |
| `aliasByNode`, `alias` (`DROP-FN-02`) | Yes | Node selection / replacement names | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`alias_by_node_contract_example`, `alias_contract_example`) concrete examples only, no general theorem; conformance [`function-transforms`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-transforms); BRO-48 adversarial corpus: out-of-range node returns 200 with empty target in graphite-web, 500 in graphite-api, 400 in Rust (BRO-50); tracked in [#2](https://github.com/zerosoul13/graphite-api-rs/issues/2) and BRO-50 | **Partial** |
| `keepLastValue`, `transformNull` (`DROP-FN-03`) | Yes | Carry forward / replace missing steps on the aligned grid; leading grid nulls stay null for `keepLastValue` and become the replacement for `transformNull` | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`keepLastGo_*`, `transformNull_*`, `keepLastGo_leading_none`, `transform_null_leading_none`); conformance [`function-gaps`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-gaps); BRO-49 adversarial gap cases match both pinned oracles | **Tested (proof pending)** |
| `derivative` | Yes | First-order difference | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`derivative_contract_example`) concrete example only; golden fixture; tracked in [#2](https://github.com/zerosoul13/graphite-api-rs/issues/2) | **Partial** |
| `nonNegativeDerivative` (`DROP-FN-04`) | Yes | First null, increase delta, reset null | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`nonNeg_*`); golden fixture; conformance [`function-counter`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-counter) | **Tested (proof pending)** |
| `divideSeries` | Yes | Dividend list ÷ one divisor series | [Golden fixture](fixtures/golden/functions.json); [live verification](scripts/verify_live.py); no Lean model yet | **Tested (proof pending)** |
| `movingAverage` (`DROP-FN-06`, graphite-web) | Yes | Trailing window including current step; xFilesFactor | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`moving_average_first_point`, `moving_average_contract_example`) first-point rule and contract example only, general xFilesFactor behavior unproven; golden fixture; conformance [`function-moving-average`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-moving-average); BRO-48 adversarial corpus: non-positive window arguments return 200 in both oracles while Rust returns 400 (BRO-50); tracked in [#2](https://github.com/zerosoul13/graphite-api-rs/issues/2) and BRO-50 | **Partial** |
| `movingAverage` (legacy `graphite-api` override) | Yes (legacy `graphite-api` profile: one-step lag) | First null and one-step lag via `GRAPHITE_API_PROFILE=graphite-api` | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`moving_average_legacy_contract_example`, `moving_average_profile_divergence`) contract example only; conformance legacy-profile run; tracked in [#2](https://github.com/zerosoul13/graphite-api-rs/issues/2) | **Partial** |
| `summarize` (`DROP-FN-05`) | Yes | Epoch-aligned buckets spanning the aligned grid, including empty and trailing `null` buckets, exact spaced name | Specification check (model scope only): [`Functions.lean`](proofs/lean/GraphiteApiProofs/Functions.lean) (`summarize_contract_example`, `summarize_trailing_null_bucket`, `summarize_empty_bucket`, name theorem) contract examples only; conformance [`function-summarize`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/function-summarize); BRO-49 adversarial summarize cases match both pinned oracles; tracked in [#2](https://github.com/zerosoul13/graphite-api-rs/issues/2) | **Tested (proof pending)** |
| Tags / `seriesByTag` (`DROP-TAG-01`, `DROP-TAG-02`) | Yes | Canonical sorted names, last duplicate wins, invalid segment rejected, `tags` includes `name`, direct canonical query | Specification check (model scope only): [`Tags.lean`](proofs/lean/GraphiteApiProofs/Tags.lean) (concrete contract examples + general `Nat` insertion-sort proof; general String last-write-wins not formalized); integration tests; conformance [`tags-normalization`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/tags-normalization); BRO-48 adversarial corpus verifies implicit `name` tag on untagged series and function argument tags (`scale`/`offset`/`transformNull`/`derivative`/`nonNegativeDerivative`/`movingAverage`/`summarize`, `aggregatedBy`); tracked in [#2](https://github.com/zerosoul13/graphite-api-rs/issues/2) | **Partial** |
| Tag autocomplete (`/tags/autoComplete/tags`, `/tags/autoComplete/values`) | Yes (graphite-web 1.1.10 tag views/TagDB) | Tag names/values from the canonical ClickHouse metric catalog including implicit `name`; `tagPrefix`/`valuePrefix`, `limit` (default 100), repeated `expr`/`expr[]` with `=`, `!=`, `=~`, `!=~`; sorted JSON list, empty result `[]`; `tag` required for values | Oracle parity fixture [tags-autocomplete.json](fixtures/oracle/tags-autocomplete.json) generated from pinned graphite-web 1.1.10 by [generate_tags_oracle_parity.py](scripts/generate_tags_oracle_parity.py); parity tests [tags_autocomplete_oracle_parity.rs](crates/api/tests/tags_autocomplete_oracle_parity.rs); integration tests [http_integration.rs](crates/api/tests/http_integration.rs); live verification [verify_live.py](scripts/verify_live.py) (exact Grafana `RemoteFinder` request); no Lean model yet | **Tested (proof pending)** |
| Future clipping (`DROP-TIME-03`) | Yes | Render never exposes future-dated samples; future window returns `[]` | Unit test; conformance [`future-clipped`](https://github.com/zerosoul13/graphite-rs-stack/tree/main/signals/future-clipped) (with ingest rejection + API clamp); not Lean-modeled in this repo | **Tested (proof pending)** |
| `maxDataPoints` | Yes | Step consolidation aligned to default step | Excluded by [contract §6](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#6-explicit-exclusions); unit + live verification (`maxDataPoints=5`) | **Out of scope** |
| Msgpack / CSV formats | Yes | Field names and CSV escaping implemented | Excluded by [contract §6](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#6-explicit-exclusions); integration tests; live msgpack find | **Out of scope** |
| `/metrics/find` and `/metrics` discovery (`api.metrics-find`) | Yes (`graphite-api` v1.1.3, `00a0e5b`) | 1.1.3 formats `treejson` default and `completer`; `wildcards`/`from`/`until` validation and `errors` JSON; Python per-segment `fnmatch` and single-pass `{a,b}` brace matching; canonical tagged leaf names. Additive extensions beyond 1.1.3: `json` (ClickHouse stored coverage intervals), `nodelist` + `position`, and `msgpack` for graphite-web `RemoteFinder` | Oracle parity fixture [metrics-find-expand.json](fixtures/oracle/metrics-find-expand.json) generated from pinned graphite-api 1.1.3 (`00a0e5b`), 62 cases, by [generate_find_expand_parity.py](scripts/generate_find_expand_parity.py); parity tests [find_expand_oracle_parity.rs](crates/api/tests/find_expand_oracle_parity.rs) plus separate additive-extension tests; integration tests; no Lean model yet; contract §6 no longer excludes the endpoint (BRO-236) | **Tested (proof pending)** |
| `/metrics/expand` (`api.metrics-expand`) | Yes (`graphite-api` v1.1.3, `00a0e5b`) | Repeated `query`, `leavesOnly`, `groupByExpr`, branch+leaf results, `errors` JSON validation, JSONP | Oracle parity fixture [metrics-find-expand.json](fixtures/oracle/metrics-find-expand.json) generated from pinned graphite-api 1.1.3 (`00a0e5b`) by [generate_find_expand_parity.py](scripts/generate_find_expand_parity.py); parity tests [find_expand_oracle_parity.rs](crates/api/tests/find_expand_oracle_parity.rs); integration tests; no Lean model yet; contract §6 no longer excludes the endpoint (BRO-236) | **Tested (proof pending)** |
| `/metrics/index.json`, `/version` | Yes (`graphite-api` v1.1.3) | Canonical metric list and version string | Outside the starter contract — [contract §6](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#6-explicit-exclusions); integration tests; live verification | **Out of scope** |
| Prometheus listener | No (additive) | Contract names/labels/buckets, dedicated `PROMETHEUS_ADDR`, initialized functions/routes, unknown → `other` | Additive — not oracle parity; [`metrics.rs`](crates/api/src/metrics.rs) unit tests; integration test; live verification; stack `metric_smoke.py` compatible | **Tested (proof pending)** |
| ClickHouse parameterization | Not applicable (storage backend) | `param_mN` placeholders, identifier validation, `FINAL`, bounds | Integration test asserts SQL/params ([`http_integration.rs`](crates/api/tests/http_integration.rs)); unit tests on parsers/config; no Lean model of SQL | **Tested (proof pending)** |
| Config compatibility | Yes (`graphite-api` env contract) | Env contract matches demo stack; invalid values fail fast; `GRAPHITE_API_CONFIG` rejected clearly; profile switch | Config unit tests; legacy YAML/Python config shapes not supported; no Lean model; tracked in [#2](https://github.com/zerosoul13/graphite-api-rs/issues/2) | **Partial** |
| Ingest / storage assertions (`DROP-ING-*`, `DROP-TIME-01/02`, `DROP-STO-*`) | Yes (stack oracle) | Owned by ingest/go-carbon port; conformance passes against pinned go-carbon-rs ingest (`15ffb0e`, `60s:24h` schema) | Owned by another component — [contract §3.1](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#31-profiles-and-claimed-capabilities), [§6](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#6-explicit-exclusions) | **Out of scope** |
| Config check signals (`DROP-CFG-*`) | Yes (go-carbon oracle) | Owned by go-carbon port; skipped by the API target | Owned by another component — [contract §3.1](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#31-profiles-and-claimed-capabilities), [§6](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#6-explicit-exclusions) | **Out of scope** |
| graphite-web remote storage | Yes (graphite-web `RemoteReader`, `local=1`/`noCache=1`) | Universal aligned grid with leading nulls matches what `RemoteReader` expects, so locally evaluated functions match golden outputs | Outside the starter contract — [contract §3.1](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#31-profiles-and-claimed-capabilities), [§6](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/contract/drop-in.md#6-explicit-exclusions); local graphite-web 1.2.1-pre2 check: `12/12` golden targets match end to end | **Out of scope** |
| Stack Compose / Grafana e2e | Yes (full containerized stack) | Local native graphite-web path verified (`12/12` golden targets); full Compose + Grafana not executable in this environment; wired in `graphite-rs-stack` CI | Local native verification; tracked in [stack #4](https://github.com/zerosoul13/graphite-rs-stack/issues/4) | **Partial** |

## Known gaps and deviations

1. **Retention and pickle/config signals belong to other components** — the
   API passes the 13 conformance signals applicable to `ingest.plaintext`,
   `render`, `tags`, and `storage` using pinned go-carbon-rs ingest
   (`15ffb0e`). `pickle-ingest` needs an ingest port with pickle
   support; `config-valid`/`config-invalid` test go-carbon configuration.
2. **Legacy `graphite-api` YAML/Python config files** — not parsed;
   `GRAPHITE_API_CONFIG` is rejected explicitly and environment configuration is
   used. The legacy `movingAverage` override is available via
   `GRAPHITE_API_PROFILE=graphite-api`.
3. **Aligned grid for all clients** — render responses emit the full aligned grid with leading `null`s for direct clients and graphite-web `RemoteReader` alike (contract `DROP-API-02`); the former `local=1`/`noCache=1`-only padding shim was removed after BRO-49.
4. **Tag canonicalization on read** — raw stored names are canonicalized by
   this API. If two different raw tag orderings canonicalize to the same
   series and share a timestamp, `grid_from_points` averages the duplicate
   points in the bucket rather than applying last-write-wins; canonicalizing
   at ingest avoids this. Invalid tagged records are hidden from discovery and
   render.
5. **No cache** — no cache is implemented, so no cache hit/miss Prometheus
   metrics are exported.
6. **Ingest-side retention** — effective 24-hour retention (`DROP-STO-02`)
   must be enforced by ingest; the stack Compose config sets
   `RETENTION_SECONDS=86400` to match the reference `60s:24h` profile. The
   render path mirrors Whisper's fetch bounds with `RETENTION_SECONDS`
   (default `86400`): windows entirely older than that return `[]` and windows
   crossing the boundary are clipped, while future samples stay hidden.
7. **Image rendering / PNG** — only `json`, `msgpack`, and `csv` render
   formats are supported; graphical functions and PNG output are out of scope.
8. **Compose e2e not run in the handoff environment** — Podman/Docker were
   unavailable; validation here ran the binary and pinned go-carbon-rs ingest
   against a real local ClickHouse instance, plus the full `graphite-rs-stack`
   conformance suite with a no-lifecycle local target.
9. **Discovery parity and contract §6** — `/metrics/find` (plus the `/metrics`
   alias) and `/metrics/expand` match the pinned `graphite-api` v1.1.3
   (`00a0e5b`) oracle formats, validation errors, and matching semantics, and
   are recorded as **Tested (proof pending)**. Drop-in contract §6 no longer
   excludes the metrics/find discovery APIs (BRO-236). `format=json`,
   `format=nodelist` with `position`, and `format=msgpack` on `/metrics/find`
   are additive extensions beyond 1.1.3's `treejson`/`completer` surface
   (`msgpack` is consumed by graphite-web's `RemoteFinder`); they are covered
   by separate extension tests, not asserted as 1.1.3 oracle behavior.
   Malformed tagged names are hidden by read-time tag canonicalization as
   noted above.
10. **Discovery leaf intervals** — ClickHouse-backed leaves report stored data
    coverage `[min_ts, max_ts + 60]` in `intervals`, whereas Whisper exposes a
    wall-clock retention/mtime window. The oracle parity generator pins the
    finder clock, file mtimes, and archive retention so the oracle interval
    equals the ClickHouse coverage mapping for exact `format=json` extension
    comparison.

## Releasing

Component tags (`vMAJOR.MINOR.PATCH`) are gated by the shared
[release gate checklist](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/release-gate.md)
and reusable workflow: `.github/workflows/release.yml` calls
`graphite-rs-stack/.github/workflows/component-release.yml`, which verifies
version/CHANGELOG/stack-pin consistency and runs every proof-bar gate before
publishing release notes (with provenance and known gaps), binaries, SBOM and
the container image. See [CHANGELOG.md](CHANGELOG.md) for the release history.
