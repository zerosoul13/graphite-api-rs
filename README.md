# graphite-api-rs

Rust port of the `graphite-api` query/render surface backed by ClickHouse, for
the Brownfield Graphite golden-signal slice (BRO-4).

**Status: partial drop-in slice — not a full drop-in replacement.** The
implemented surface is tested against the golden fixtures and the draft
starter contract (`graphite-rs-stack` / BRO-1 contract 0.1.0), and the core
render-grid and starter-function behaviors are model-checked in Lean 4. Items
that are not proven or not implemented are listed explicitly in
[Compatibility matrix](#compatibility-matrix) and
[`docs/lean-proofs.md`](docs/lean-proofs.md).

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
- `GET /metrics/find?query=...&format=json|msgpack` — path discovery returning
  `path`, `is_leaf`, and `intervals` (msgpack shape consumed by
  graphite-web's remote finder).
- `GET /metrics/index.json` — canonical metric names.
- `GET /metrics` — native Prometheus exposition.
- `GET /healthz`, `GET /readyz` — liveness and ClickHouse readiness.

### Starter functions

Contract set (`graphite-rs-stack` draft contract 0.1.0):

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
| `movingAverage` | Graphite-web trailing window including the current step (first point is the current value); optional xFilesFactor. |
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
| `HTTP_ADDR` | `0.0.0.0:8080` | Listen address |
| `DEFAULT_STEP_SECONDS` | `60` | Must be > 0 |
| `MAX_RANGE_SECONDS` | `2678400` (31 days) | Must be > 0 |

Legacy `graphite-api` YAML/Python configuration files are not parsed in this
slice; configuration is environment-driven only and invalid values fail fast
with exit code 2.

## Build, test, and run

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin graphite-api
./target/release/graphite-api   # listens on HTTP_ADDR, uses CLICKHOUSE_* env
```

### Live verification against ClickHouse

`scripts/verify_live.py` seeds 116 points (the 80 golden-signal fixture points
plus the draft contract's function/tag fixtures) into `graphite.metrics`,
creates the schema if needed, then verifies the running binary:

```bash
cargo build --bin graphite-api
CLICKHOUSE_URL=http://127.0.0.1:8123 \
CLICKHOUSE_USER=brownfield CLICKHOUSE_PASSWORD=brownfield-demo \
HTTP_ADDR=127.0.0.1:8080 ./target/debug/graphite-api &
CLICKHOUSE_URL=http://127.0.0.1:8123 \
CLICKHOUSE_USER=brownfield CLICKHOUSE_PASSWORD=brownfield-demo \
GRAPHITE_API_URL=http://127.0.0.1:8080 \
python3 scripts/verify_live.py
```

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
`lake build` for the Lean proofs.

## Stack integration (`graphite-rs-stack`)

The binary speaks the contract the stack's interim `graphite-api` service
already exposes (same env vars, port 8080, `/render`, `/metrics/find`,
`/metrics/index.json`, `/readyz`, `/metrics`, msgpack field names `name`,
`pathExpression`, `start`, `end`, `step`, `values`, `tags`).

To swap it into `graphite-rs-stack` Compose, build this repo's `Dockerfile`
(service port `8080`, same `CLICKHOUSE_*`, `HTTP_ADDR`,
`DEFAULT_STEP_SECONDS`, `MAX_RANGE_SECONDS` env) and point the `graphite-api`
service at that image.

**Grid-convention note:** the stack's interim `scripts/verify.py` golden
fixtures query `from=base` and assert the first returned timestamp equals
`base`. That encodes the interim API's inclusive-`from` behavior. The draft
conformance contract (`DROP-API-02`, and graphite-web/Whisper itself) defines
`from` as exclusive and `until` as inclusive: for samples seeded at
`base..base+19*60`, the equivalent query is `from=base-60&until=base+19*60`.
Against the live binary, the stack suite's `check_metric_find` passes and all
12 golden targets pass the stack suite's `compare_render_series` comparator
under that Graphite-web window. The interim `verify.py` render check will
report timestamp-alignment failures until the stack's render check is updated
to the contract's `(from, until]` grid (owned by the conformance-suite task).

## Compatibility matrix

Legend: **Proven** = Linux model theorem checked by `lake build`; **Tested** =
covered by Rust unit/integration tests and/or live ClickHouse verification;
**Partial** = some cases proven/tested but with named gaps; **Unproven** = not
verified in this environment.

| Surface | Behavior | Evidence | Status |
| --- | --- | --- | --- |
| Render grid (`DROP-API-02`) | `(from, until]` membership, first-sample start, trailing null padding, empty window → no series | Grid.lean (`from_excluded`, `until_included`, `grid_head`, `grid_last_mem`, `renderValuesOf_get`); unit tests; live verification | Proven (model) + tested |
| JSON response shape (`DROP-API-01`, `DROP-API-03`) | `target`, `datapoints` as `[value, timestamp]`, strictly increasing timestamps | Grid.lean (`grid_strictMono`, `renderValuesOf_length`); integration tests | Proven (ordering) + tested |
| `sumSeries` / `averageSeries` / `maxSeries` (`DROP-FN-01`) | Missing operands ignored; aligned combine values | Functions.lean (`sumAt_*`, `averageAt_*`, `maxAt_*`, `combine_contract_example`); golden fixtures; live run | Proven + tested |
| `minSeries` | Missing operands ignored | Functions.lean (`minAt_*`); golden fixture; live run | Tested (model rules proven for missing operands) |
| `diffSeries` (`DROP-FN-01`) | Both present → `a-b`; first missing + second present → second unchanged | Functions.lean (`diffAt_pinned_edge`, `combine_contract_example`); live run | Proven + tested |
| `scale`, `offset` (`DROP-FN-02`) | Nulls preserved, present values transformed, canonical names | Functions.lean (`scale_*`, `offset_*`, contract examples); golden fixture; live run | Proven + tested |
| `aliasByNode`, `alias` (`DROP-FN-02`) | Node selection / replacement names | Functions.lean (`alias_by_node_contract_example`, `alias_contract_example`); live run | Tested + concrete model check |
| `keepLastValue`, `transformNull` (`DROP-FN-03`) | Carry forward / replace missing, leading nulls preserved | Functions.lean (general `keepLastGo_*`, `transformNull_*`, contract examples); live run | Proven + tested |
| `derivative` | First-order difference | Functions.lean (`derivative_contract_example`); golden fixture | Tested + concrete model check |
| `nonNegativeDerivative` (`DROP-FN-04`) | First null, increase delta, reset null | Functions.lean (`nonNeg_*`, contract example); golden fixture; live run | Proven + tested |
| `divideSeries` | Dividend list ÷ one divisor series | Golden fixture; live run | Tested only |
| `movingAverage` (`DROP-FN-06`, graphite-web) | Trailing window including current step; xFilesFactor | Functions.lean (`moving_average_first_point`, contract example); golden fixture; live run | Proven (contract example, first-point) + tested |
| `movingAverage` (legacy `graphite-api` override) | First null and one-step lag | Not implemented as a target-selectable mode | **Unsupported / unproven** |
| `summarize` (`DROP-FN-05`) | Epoch-aligned buckets, non-empty emission, exact spaced name | Functions.lean (`summarize_contract_example`, name theorem); live run | Proven (contract example) + tested |
| Tags / `seriesByTag` (`DROP-TAG-01`, `DROP-TAG-02`) | Canonical sorted names, last duplicate wins, invalid segment rejected, `tags` includes `name` | Tags.lean (concrete contract examples + general Nat insertion-sort proof); integration tests; live run | Partial: contract examples proven; general String last-write-wins theorem not formalized (tested) |
| `maxDataPoints` | Step consolidation aligned to default step | Unit + live verification (`maxDataPoints=5`) | Tested only (no Lean model) |
| Msgpack / CSV formats | Field names and CSV escaping | Integration tests; live msgpack find | Tested only |
| ClickHouse parameterization | `param_mN` placeholders, identifier validation, `FINAL`, bounds | Integration test asserts SQL/params; unit tests on parsers/config | Tested only (no Lean model of SQL) |
| Prometheus `/metrics` | HTTP requests/status/latency, functions, ClickHouse queries/rows/errors/latency | Integration test; live run | Tested only |
| Config compatibility | Env contract matches demo stack; invalid values fail fast | Config unit tests; stack README contract | Partial: legacy `graphite-api` config shapes not supported |
| Stack Compose / Grafana e2e | Full containerized graphite-web + Grafana dashboard path | Not executable in this environment (no Podman/Docker runtime) | **Unproven here**; CI runs ClickHouse live check |
| Ingest / storage assertions (`DROP-TIME-02`, `DROP-TIME-03`, `DROP-STO-02`) | Retention and future clipping | Owned by ingest/go-carbon port, not this API | Out of scope / unproven |

## Known gaps and deviations

1. **Grid convention vs interim stack `verify.py`** — `(from, until]` per
   graphite-web/Whisper and contract `DROP-API-02`; the interim stack's
   render check still assumes inclusive `from`. See the stack integration note
   above.
2. **Legacy `graphite-api` profile** — the pinned `movingAverage` override and
   legacy config-file shapes are not implemented; only the `graphite-web`
   behavior is targeted.
3. **Tag canonicalization on read** — raw stored names are canonicalized by
   this API. If two different raw tag orderings canonicalize to the same
   series and share a timestamp, `grid_from_points` averages the duplicate
   points in the bucket rather than applying last-write-wins; canonicalizing
   at ingest avoids this. Invalid tagged records are hidden from discovery and
   render.
4. **No cache** — no cache is implemented, so no cache hit/miss Prometheus
   metrics are exported.
5. **Retention / future clipping** — the API serves what ClickHouse exposes;
   the 24-hour effective retention and future-sample clipping obligations must
   be enforced by the ingest/storage port.
6. **Image rendering / PNG** — only `json`, `msgpack`, and `csv` render
   formats are supported; graphical functions and PNG output are out of scope.
7. **Compose e2e not run in the handoff environment** — Podman/Docker were
   unavailable; validation here ran the binary against a real local
   ClickHouse instance and the stack suite's comparator functions.
