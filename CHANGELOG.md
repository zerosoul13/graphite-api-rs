# Changelog

All notable changes to `graphite-api-rs` are recorded here. This project follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and uses
`vMAJOR.MINOR.PATCH` release tags that match the workspace version. New changes
go under `## [Unreleased]` and move into a dated `## [X.Y.Z] - YYYY-MM-DD`
section before tagging.

## [Unreleased]

### Added

- Expanded Graphite function library beyond the starter set
  (`docs/functions.md`): 72 new graphite-web 1.1.10 registry entries covering
  alias/name transforms, value/rate transforms, moving-window aggregates,
  combine/percent/aggregate helpers, series filters, sorting/ranking,
  percentile/removal transforms, and grouping, plus `transformNull`'s
  `referenceSeries` argument and `pct`/`log` aliases.
- `consolidate`/`maxDataPoints` contract clause (`docs/functions.md` §3):
  render-stage JSON consolidation matching graphite-web 1.1.10
  `renderViewJson`, with per-series `consolidateBy`/`cumulative` state through
  the function pipeline, `maxDataPoints == 1` handling, global-range nudge
  alignment, and all supported consolidation functions.
- Graphite-web 1.1.10 oracle parity fixture
  (`fixtures/oracle/functions.json`, 121 cases) and integration test
  (`crates/api/tests/oracle_function_parity.rs`), HTTP maxDataPoints pipeline
  test, and model-level Lean proofs in
  `proofs/lean/GraphiteApiProofs/FunctionsLibrary.lean`.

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

### Changed

- `maxDataPoints` no longer changes query-grid step selection; targets evaluate
  on the normal grid and JSON output is consolidated afterwards, matching the
  graphite-web 1.1.10 oracle. `msgpack`/`csv` ignore `maxDataPoints` like the
  oracle's JSON view.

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
