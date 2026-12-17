# graphite-api-rs

Rust port of the `graphite-api` query/render surface backed by ClickHouse, for
the Brownfield Graphite golden-signal slice (BRO-4).

**Status: partial drop-in slice — not a full drop-in replacement.** The
implemented query/render/tag surface passes every conformance signal applicable
to its claimed capabilities under the approved drop-in contract v0.1.0
(`graphite-rs-stack/docs/contract/drop-in.md`), and the core grid, starter
function, legacy `movingAverage`, and tag contract behaviors are model-checked
in Lean 4. Signals still skipped in a full stack run are owned by other
components: `pickle-ingest` (ingest port) and `config-valid`/`config-invalid`
(go-carbon config check). Items that are not proven or not implemented are
listed explicitly in [Compatibility matrix](#compatibility-matrix),
[`docs/lean-proofs.md`](docs/lean-proofs.md), and
[`docs/oracle-behaviour.md`](docs/oracle-behaviour.md).

## What it implements

- `GET /render` — Graphite render API.
  - Parameters: repeated `target`, `from`, `until`, `format=json|msgpack|csv`,
    optional `maxDataPoints`, optional absolute `now`.
  - `POST` with `application/x-www-form-urlencoded` is accepted for the same
    endpoints.
  - Graphite-web grid semantics `(from, until]`: the lower bound is exclusive,
    the upper bound is inclusive, a series starts at the first stored sample
    strictly after `from`, missing steps render as `null`, and the grid
    continues through `until`. Empty windows return no series.
  - Future clipping (`DROP-TIME-03`): `until` is clamped to the reference
    wall-clock `now`; windows starting after `now` return `[]`.
- `GET /metrics/find?query=...&format=json|msgpack` — path discovery returning
  `path`, `is_leaf`, and `intervals` (msgpack shape consumed by graphite-web's
  remote finder).
- `GET /metrics` — Graphite metric discovery (equivalent to `/metrics/find`;
  HTTP 400 without `query`). Prometheus is served on the dedicated
  `PROMETHEUS_ADDR` listener.
- `GET /metrics/expand?query=...` — expanded leaf metric list.
- `GET /metrics/index.json` — canonical metric names.
- `GET /version` — API version string.
- `GET /healthz`, `GET /readyz` on the Graphite port (`9112`-style Prometheus
  listener also serves `/health` and `/healthz`).
- **graphite-web remote-storage compatibility** — graphite-web's `RemoteReader`
  requests raw series with `local=1`/`noCache=1` and evaluates Graphite
  functions locally, expecting each fetched series aligned to the requested
  grid with leading `null`s (which graphite-web trims for its final output).
  Requests carrying `local=1` or `noCache=1` therefore receive leading-null
  padding back to the first grid slot after `from`; direct API/conformance
  requests keep the contract `DROP-API-02` first-in-window-sample start.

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
| `summarize` | Epoch-aligned interval buckets; `sum`, `avg`, `min`, `max`, `last`; emits only non-empty buckets. |
| `seriesByTag` | Equality tag predicates; returns canonical tagged series and `tags` maps. |
| `minSeries` (plus `sum`/`avg`/`max`/`min` aliases) | Stack golden-fixture function set. |

Tag handling normalizes on read: stored metric names with `;k=v` segments are
parsed, keys are sorted lexicographically, repeated keys keep the last value,
malformed segments (no `key=value`) are dropped from discovery and render, and
the JSON `tags` object includes `name` plus the canonical tags.

### ClickHouse query safety and bounds

- Metric names are never interpolated into SQL: points are fetched with
  `metric IN ({m0:String}, ...)` and values travel as ClickHouse HTTP
  `param_mN` query parameters.
- Database and table names are validated as simple SQL identifiers before use
  as backtick-quoted identifiers.
- Reads use `FINAL` for `ReplacingMergeTree` duplicate collapse.
- Requests are bounded by `MAX_RANGE_SECONDS` (default 31 days) and a
  100,000 grid-point cap; non-finite values are rejected.
- Integration tests assert the generated SQL contains placeholders, contains
  no literal metric name, and carries the metric name in `param_mN`.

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
10.0` plus `+Inf`. There is no response cache, so no cache metrics are exported.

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

### Lean 4 compatibility proofs

```bash
cd proofs/lean
lake build
```

Requires the Lean toolchain pinned by `proofs/lean/lean-toolchain`
(`leanprover/lean4:v4.37.1`). See [`docs/lean-proofs.md`](docs/lean-proofs.md)
for theorem coverage and the exact list of unproven surfaces.

### CI

`.github/workflows/ci.yml` runs formatting, clippy, unit + integration tests,
the live ClickHouse verification (ClickHouse service container), and
`lake build` for the Lean proofs. Golden-signal parity is gated by
`graphite-rs-stack`'s `rust-compose` CI job against `targets/graphite-rs-stack.json`.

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

Legend: **Proven** = Linux model theorem checked by `lake build`; **Tested** =
covered by Rust unit/integration tests, live ClickHouse verification, and/or a
recorded golden-signal conformance pass; **Partial** = some cases
proven/tested but with named gaps; **Unproven** = not verified in this
environment.

| Surface | Behavior | Evidence | Status |
| --- | --- | --- | --- |
| Render grid (`DROP-API-02`) | `(from, until]` membership, first-sample start, trailing null padding, empty window → no series | `Grid.lean` (`from_excluded`, `until_included`, `grid_head`, `grid_last_mem`, `renderValuesOf_get`); unit tests; conformance (`plaintext-gauge`, `function-*`); live run | Proven (model) + tested |
| JSON response shape (`DROP-API-01`, `DROP-API-03`) | `target`, `datapoints` as `[value, timestamp]`, strictly increasing timestamps | `Grid.lean` (`grid_strictMono`, `renderValuesOf_length`); integration tests; conformance | Proven (ordering) + tested |
| `sumSeries` / `averageSeries` / `maxSeries` (`DROP-FN-01`) | Missing operands ignored; aligned combine values | `Functions.lean` (`sumAt_*`, `averageAt_*`, `maxAt_*`, `combine_contract_example`); golden fixture; conformance `function-combine` | Proven + tested |
| `minSeries` | Missing operands ignored | `Functions.lean` (`minAt_*`); golden fixture; live run | Tested (model rules proven for missing operands) |
| `diffSeries` (`DROP-FN-01`) | Both present → `a-b`; first missing + second present → second unchanged | `Functions.lean` (`diffAt_pinned_edge`, `combine_contract_example`); conformance `function-combine` | Proven + tested |
| `scale`, `offset` (`DROP-FN-02`) | Nulls preserved, present values transformed, canonical names | `Functions.lean` (`scale_*`, `offset_*`); golden fixture; conformance `function-transforms` | Proven + tested |
| `aliasByNode`, `alias` (`DROP-FN-02`) | Node selection / replacement names | `Functions.lean` (`alias_by_node_contract_example`, `alias_contract_example`); conformance `function-transforms` | Tested + concrete model check |
| `keepLastValue`, `transformNull` (`DROP-FN-03`) | Carry forward / replace missing, leading nulls preserved | `Functions.lean` (general `keepLastGo_*`, `transformNull_*`); conformance `function-gaps` | Proven + tested |
| `derivative` | First-order difference | `Functions.lean` (`derivative_contract_example`); golden fixture | Tested + concrete model check |
| `nonNegativeDerivative` (`DROP-FN-04`) | First null, increase delta, reset null | `Functions.lean` (`nonNeg_*`); golden fixture; conformance `function-counter` | Proven + tested |
| `divideSeries` | Dividend list ÷ one divisor series | Golden fixture; live run | Tested only |
| `movingAverage` (`DROP-FN-06`, graphite-web) | Trailing window including current step; xFilesFactor | `Functions.lean` (`moving_average_first_point`, `moving_average_contract_example`); golden fixture; conformance `function-moving-average` | Proven (contract example) + tested |
| `movingAverage` (legacy `graphite-api` override) | First null and one-step lag via `GRAPHITE_API_PROFILE=graphite-api` | `Functions.lean` (`moving_average_legacy_contract_example`, `moving_average_profile_divergence`); conformance legacy-profile run | Proven (contract example) + tested |
| `summarize` (`DROP-FN-05`) | Epoch-aligned buckets, non-empty emission, exact spaced name | `Functions.lean` (`summarize_contract_example`, name theorem); conformance `function-summarize` | Proven (contract example) + tested |
| Tags / `seriesByTag` (`DROP-TAG-01`, `DROP-TAG-02`) | Canonical sorted names, last duplicate wins, invalid segment rejected, `tags` includes `name`, direct canonical query | `Tags.lean` (concrete contract examples + general `Nat` insertion-sort proof); integration tests; conformance `tags-normalization` | Partial: contract examples proven; general String last-write-wins theorem not formalized (tested) |
| Future clipping (`DROP-TIME-03`) | Render never exposes future-dated samples; future window returns `[]` | Unit test; conformance `future-clipped` (with ingest rejection + API clamp) | Tested (not Lean-modeled in this repo) |
| `maxDataPoints` | Step consolidation aligned to default step | Unit + live verification (`maxDataPoints=5`) | Tested only (excluded from contract, no Lean model) |
| Msgpack / CSV formats | Field names and CSV escaping | Integration tests; live msgpack find | Tested only (excluded from contract) |
| Graphite `/metrics` discovery | `query` required (`400` without), JSON/msgpack find, `/metrics/expand`, `/version` | Unit/integration tests; live verification | Tested only (outside drop-in contract) |
| Prometheus listener | Contract names/labels/buckets, dedicated `PROMETHEUS_ADDR`, initialized functions/routes, unknown → `other` | `metrics.rs` unit tests; integration test; live verification; stack `metric_smoke.py` compatible | Tested only (explicitly excluded from drop-in contract) |
| ClickHouse parameterization | `param_mN` placeholders, identifier validation, `FINAL`, bounds | Integration test asserts SQL/params; unit tests on parsers/config | Tested only (no Lean model of SQL) |
| Config compatibility | Env contract matches demo stack; invalid values fail fast; `GRAPHITE_API_CONFIG` rejected clearly; profile switch | Config unit tests | Partial: legacy YAML/Python config shapes not supported |
| Ingest / storage assertions (`DROP-ING-*`, `DROP-TIME-01/02`, `DROP-STO-*`) | Plaintext/pickle ingest, retention, raw ClickHouse rows | Owned by ingest/go-carbon port; conformance passes against the stack's interim ingest with `RETENTION_SECONDS=86400` | Out of scope for this API / other components |
| Config check signals (`DROP-CFG-*`) | go-carbon reference config accept / invalid reject | Owned by go-carbon port; skipped by the API target | Out of scope for this API / other components |
| graphite-web remote storage | Leading-null grid alignment for graphite-web `RemoteReader` fetch (`local=1`/`noCache=1`) so locally evaluated functions match golden outputs | Unit test; local graphite-web 1.2.1-pre2 + `scripts/verify.py` check: `12/12` golden targets match end to end | Tested (outside drop-in contract) |
| Stack Compose / Grafana e2e | Full containerized graphite-web + Grafana dashboard path | Local native graphite-web verified (`12/12` golden targets); full Compose + Grafana not executable here (no Podman/Docker runtime); wired in `graphite-rs-stack` CI | **Partial**: local graphite-web path tested; containerized Grafana path **unproven here** |

## Known gaps and deviations

1. **Retention and pickle/config signals belong to other components** — the
   API passes the 13 conformance signals applicable to `ingest.plaintext`,
   `render`, `tags`, and `storage` using the stack's interim ingest with
   `RETENTION_SECONDS=86400`. `pickle-ingest` needs an ingest port with pickle
   support; `config-valid`/`config-invalid` test go-carbon configuration.
2. **Legacy `graphite-api` YAML/Python config files** — not parsed;
   `GRAPHITE_API_CONFIG` is rejected explicitly and environment configuration is
   used. The legacy `movingAverage` override is available via
   `GRAPHITE_API_PROFILE=graphite-api`.
3. **graphite-web remote fetch padding** — the API pads leading `null`s only when `local=1` or `noCache=1` is present (graphite-web `RemoteReader`). Direct Graphite render clients and the conformance suite never receive that padding.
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
   `RETENTION_SECONDS=86400` to match the reference `60s:24h` profile. Query
   time only hides future samples and out-of-window points.
7. **Image rendering / PNG** — only `json`, `msgpack`, and `csv` render
   formats are supported; graphical functions and PNG output are out of scope.
8. **Compose e2e not run in the handoff environment** — Podman/Docker were
   unavailable; validation here ran the binary and stack interim ingest against
   a real local ClickHouse instance, plus the full `graphite-rs-stack`
   conformance suite with a no-lifecycle local target.
