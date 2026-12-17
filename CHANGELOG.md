# Changelog

All notable changes to `graphite-api-rs` are recorded here. This project follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and uses
`vMAJOR.MINOR.PATCH` release tags that match the workspace version. New changes
go under `## [Unreleased]` and move into a dated `## [X.Y.Z] - YYYY-MM-DD`
section before tagging.

## [Unreleased]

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
