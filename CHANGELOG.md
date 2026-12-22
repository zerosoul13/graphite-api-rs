# Changelog

All notable changes to `graphite-api-rs` are recorded here. This project follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and uses
`vMAJOR.MINOR.PATCH` release tags that match the workspace version. New changes
go under `## [Unreleased]` and move into a dated `## [X.Y.Z] - YYYY-MM-DD`
section before tagging.

## [Unreleased]

### Changed

- Labeled the Lean proof scope honestly (BRO-220): all 78 theorems/lemmas are
  model-level specification checks with no implementation refinement; 28 use
  `native_decide` (17 in `Functions.lean`, 11 in `Tags.lean`). README,
  `docs/lean-proofs.md`, and `docs/proof-status.md` now say so explicitly; no
  proof or capability status changed.

## [0.1.0] - 2026-12-20

### Added

- Oracle-parity `/metrics/find` and `/metrics/expand` discovery for the
  graphite-api v1.1.3 (`00a0e5b`) subset: `treejson` default, `completer`,
  validation error shapes, JSONP, Python per-segment `fnmatch`/single-pass brace
  matching, canonical tagged leaf matching, `leavesOnly`/`groupByExpr`/
  multi-query expansion, plus additive `json`, `nodelist`, and msgpack
  `RemoteFinder` extensions. Adds the pinned-oracle parity fixture
  (`fixtures/oracle/metrics-find-expand.json`), its generator
  (`scripts/generate_find_expand_parity.py`), and
  `crates/api/tests/find_expand_oracle_parity.rs`.
- Graphite-web tag autocomplete endpoints `GET`/`POST /tags/autoComplete/tags`
  and `/tags/autoComplete/values` over the canonical ClickHouse tag data
  (BRO-126): `tagPrefix`/`valuePrefix`, `limit`, repeated `expr`/`expr[]`
  predicates (`=`, `!=`, `=~`, `!=~`), sorted JSON string lists, and the exact
  Grafana Graphite datasource tag-fetch request now returns HTTP 200 instead of
  404. Includes a graphite-web 1.1.10 oracle parity fixture/regression test,
  integration tests, and live verification.
- Query/render benchmark harness (`bench/loadtest.py`, `bench/bench.py`) against
  the pinned graphite-web 1.1.10 + Whisper oracle: sequential p50/p95/p99
  latency, closed-loop throughput per function, CPU per request, peak RSS, and
  ClickHouse query latency from `system.query_log` (Prometheus histogram
  fallback), with response parity verification and Markdown/JSON reports.
- Soak harness (`bench/soak.py`) covering sustained mixed render load,
  retention/window probes (active window, `from` exclusive/`until` inclusive,
  stale point outside active window, future clipping, range cap), and restart
  with data/responses unchanged across stop and start.
- Performance budgets and regression gates (`bench/budgets.json`, committed
  baseline, `bench/README.md`) wired into a `performance-gate` PR job in
  `.github/workflows/ci.yml` and a weekly/manual full benchmark + soak workflow
  in `.github/workflows/bench.yml`.


- Rust `graphite-api` query/render slice over ClickHouse: `/render`,
  `/metrics/find`, `/metrics/expand`, `/metrics/index.json`, `/version`,
  `/healthz`, `/readyz`, and graphite-web remote-storage compatibility.
- Starter contract functions, tags/`seriesByTag`, Graphite-web grid semantics,
  JSON/msgpack/CSV formats, query bounds and parameterized ClickHouse queries.
- Shared Prometheus metric contract (`brownfield_graphite_api_*`) on the
  dedicated `PROMETHEUS_ADDR` listener, live verification and stack-suite
  scripts, and golden-signal conformance evidence (13/13 standalone,
  combined 16/16 in local stack evidence).
- Lean 4 model proofs (`proofs/lean`) for grid, starter functions, `summarize`,
  and tag normalization; implementation refinement remains unproven.
- Release gate integration: tag workflow
  `.github/workflows/release.yml` calls the shared
  `graphite-rs-stack/.github/workflows/component-release.yml` gate.

### Changed

- Re-pin `/metrics/find` and `/metrics/expand` oracle parity provenance to the
  canonical graphite-api v1.1.3 tag (`00a0e5b`, BRO-236), replacing the stale
  master (`0886b7a`) fixture. Regenerated the 62-case fixture against v1.1.3 and
  aligned discovery behavior with 1.1.3: `position` is ignored for its formats,
  empty path components match nothing, `**` is a single-component fnmatch
  wildcard rather than cross-segment recursion, and brace expansion is 1.1.3's
  single-pass `{a,b}` form. Additive extensions (`json`, `nodelist`, `msgpack`)
  remain supported and are tested separately from the 1.1.3 oracle fixture.
  Lean refinement proofs remain pending.
- Align the render grid with pinned Graphite-web 1.1.10 and graphite-api 1.1.3
  (BRO-49, contract v0.3.0): every existing series starts at the first
  step-aligned slot strictly after `from` with leading `null`s; an existing
  series over an empty-data window returns the aligned null grid instead of
  `[]`; `summarize` buckets span the aligned grid including empty and trailing
  null buckets; `movingAverage` output uses the aligned grid start; the unified
  grid removes the graphite-web `local=1`/`noCache=1` padding shim.
- Mirror Whisper's fetch bounds with `RETENTION_SECONDS` (default `86400`):
  windows entirely beyond retention return `[]` and boundary-crossing windows
  are clipped before grid alignment.


### Fixed

- Broad-wildcard `/render` queries no longer fan out into one ClickHouse HTTP
  parameter per matched series or spend quadratic time expanding matches
  (BRO-212). At a local 352,000-series / 1,408,000-row reproduction,
  `mayeloco.agent.*.metrics.1*` (39,072 matching series) previously failed with
  `ClickHouse HTTP 400: HTTP request URI invalid or too long` after 2.69 s
  (glob scan 0.58 s, quadratic raw-name dedup 1.68 s, catalog 0.43 s); it now
  returns HTTP 200 with all 39,072 series in 0.64-0.69 s cold / 0.20-0.22 s
  warm. Wildcard point reads translate the Graphite glob to a superset RE2
  regex sent as `param_f0` and push it into `match(metric, {f0:String})`
  (reordered tagged raw names fall back to chunked exact `param_mN`); exact
  reads are chunked at 400 names. `MetricCatalog::matching` uses an
  allocation-light compiled matcher for `*`/literal patterns and raw-name
  deduplication uses a set instead of `Vec::contains`. Added a 7,104-series
  broad-wildcard regression test that enforces ClickHouse's form-field/URI
  limits, matching unit tests, and opt-in per-stage timing logs
  (`GRAPHITE_API_TRACE_TIMINGS=1`). No proof or capability claim changed.
- Catalog-reading endpoints no longer return HTTP 503 when the ClickHouse
  metric catalog response exceeds 10 MiB (BRO-192): `/metrics/find`,
  `/metrics/expand`, `/metrics/index.json`, tag autocomplete, and `/render`
  previously failed with `failed to read ClickHouse response: response too big
  for into_string` because `ClickHouseSource::execute()` called `ureq` 2.12
  `Response::into_string()` (10,485,760-byte `INTO_STRING_LIMIT`) while
  `/readyz` stayed 200. Responses are now streamed via `into_reader()`, the
  metadata min/max query drops the unnecessary `FINAL` (bounds are invariant
  under `ReplacingMergeTree` duplicate collapse; point reads keep `FINAL`), and
  catalogs with at least 10,000 metrics are cached for up to 2 s (matching
  graphite-web `FIND_CACHE_DURATION`); smaller catalogs stay uncached for
  immediate read-after-write visibility. Added a >10 MiB mock-catalog
  regression test, catalog cache/SQL-shape tests, and a duplicate-row catalog
  test. Locally reproduced the exact 503 at 300,000 distinct metrics (metadata
  response 13,800,000 bytes) and verified `/metrics/find` (json, treejson,
  msgpack), `/metrics/expand`, `/metrics/index.json`, and `/render` return 200,
  with `/readyz` 200 and the live verification suite passing. No proof or
  capability claim changed.
- `/readyz` no longer reports false-green when ClickHouse is reachable but the
  configured `CLICKHOUSE_DATABASE.CLICKHOUSE_TABLE` is missing, renamed, or
  unreadable (BRO-55 / DEF-002). `ClickHouseSource::ping` still checks `SELECT 1`
  connectivity, then probes the validated, backtick-quoted configured table with
  `SELECT 1 FROM <db>.<table> LIMIT 0`; unknown-table, privilege, and auth errors
  return HTTP 503, and recovery is automatic once the table is restored. Added
  mock-fault integration coverage (missing/unreadable/auth plus `/render`
  agreement) and an ignored live ClickHouse test wired into CI.

