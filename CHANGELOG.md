# Changelog

All notable changes to `graphite-api-rs` are recorded here. This project follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and uses
`vMAJOR.MINOR.PATCH` release tags that match the workspace version. New changes
go under `## [Unreleased]` and move into a dated `## [X.Y.Z] - YYYY-MM-DD`
section before tagging.

## [Unreleased]

### Fixed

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

### Changed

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

### Added

- Oracle-parity `/metrics/find` and `/metrics/expand` discovery for the
  graphite-api v1.1.3 (`0886b7a`) subset: `treejson` default, `completer`,
  `nodelist`, `json`, validation error shapes, JSONP, Python `fnmatch`/brace/
  `**` glob matching, canonical tagged leaf matching, `leavesOnly`/
  `groupByExpr`/multi-query expansion, and the msgpack `RemoteFinder` extension.
  Adds the pinned-oracle parity fixture (`fixtures/oracle/metrics-find-expand.json`),
  its generator (`scripts/generate_find_expand_parity.py`), and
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

## [0.1.0] - 2026-12-17

### Added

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
