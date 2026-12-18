# Reference behaviour and deliberate deviations

## References used

- Primary reference profile: Graphite-web / Whisper semantics as pinned by the
  `graphite-rs-stack` conformance contract 0.1.0 (approved 2026-12-17;
  `DROP-API-*`, `DROP-FN-*`, `DROP-TAG-*`, `DROP-VAL-01`).
- Legacy profile: `brutasse/graphite-api` 1.1.3 — used for the documented
  `movingAverage` divergence, selected with `GRAPHITE_API_PROFILE=graphite-api`.
- Stack golden fixtures: `fixtures/golden/signals.json` and
  `fixtures/golden/functions.json` (identical to `graphite-rs-stack`).
- Shared metrics contract: `graphite-rs-stack/docs/metrics-contract.md`
  section 3.4 (`brownfield_graphite_api_*`).

## Response and time behaviour

- **Window membership** — lower bound exclusive, upper bound inclusive:
  `(from, until]`. A stored sample exactly at `from` is excluded; a sample at
  `until` is included. This matches Whisper's fetch intervals and
  `DROP-API-02`.
- **Future clipping** — `until` is clamped to the reference wall-clock `now`
  before evaluation; a window that begins after `now` returns an empty series
  list. Future-dated samples are therefore never visible through render
  (`DROP-TIME-03`), even if an ingest path accepted them.
- **Grid** — timestamps are aligned to `step` (default 60 s). A series begins
  at the first bucket containing an in-window sample (leading empty steps are
  not emitted) and continues through `until`, with missing buckets rendered as
  `null`. Empty windows produce no series.
- **Consolidation / `maxDataPoints`** — applied to JSON output after all
  target functions evaluate (graphite-web 1.1.10 `renderViewJson`). Each series
  carries a consolidation function (default `average`; `consolidateBy`/
  `cumulative` set `sum`, `average`/`avg`, `avg_zero`, `min`, `max`, `first`,
  `last`). In-place/copy transforms preserve it; aggregators reset it to
  `average`. `maxDataPoints` uses the global start/end across all rendered
  series, nudges each series start so buckets align, drops
  `valuesPerPoint - 1` leading values, emits the final partial chunk, and
  treats `maxDataPoints == 1` as a single whole-series bucket. `msgpack`/`csv`
  ignore `maxDataPoints`, matching the JSON-path oracle. The normative clause
  is [`docs/functions.md` section 3](functions.md#3-contract-clause-consolidate--maxdatapoints).
- **Time expressions** — absolute Unix seconds, `now`, `now-1h`, `-1h`,
  `-3600`, `+30s`; units `s/m/h/d/w/mo/y` (and long names).
- **JSON render** — `[{"target": ..., "datapoints": [[value, timestamp], ...], "tags": {...}}]`.
  Untagged series emit an empty `tags` object; tagged series emit `name` plus
  canonical tags.
- **Msgpack render** — array of maps with `name`, `pathExpression`, `start`,
  `end`, `step`, `values`, `tags`.
- **Msgpack find** — array of maps with `path`, `is_leaf`, and `intervals`
  (list of `[start, end]` pairs).
- **CSV render** — `Target` header with timestamps from the first series, then
  `name,value,...` rows with empty cells for nulls and RFC-style quoting of
  names containing commas/quotes/newlines.
- **graphite-web remote fetch** — `RemoteReader` requests with `local=1`/`noCache=1`
  receive series padded with leading `null`s from the first grid slot after
  `from`, matching the grid-aligned storage view graphite-web expects before it
  evaluates functions locally. Direct clients keep the `DROP-API-02`
  first-in-window-sample start.
- **Graphite `/metrics`** — Graphite metric discovery (`/metrics/find`
  equivalent); without `query` it returns HTTP 400 with
  `{"error":"missing required query parameter"}`. Prometheus exposition lives
  only on the dedicated `PROMETHEUS_ADDR` listener (`/metrics`, `/health`,
  `/healthz`). If `PROMETHEUS_ADDR` is set to the empty string (compatibility
  mode for the first slice), `/metrics` on the Graphite port serves Prometheus.

## Function naming

Canonical names follow Graphite formatting:

- `sumSeries(a,b)`, `averageSeries(a,b)`, `maxSeries(a,b)`, `minSeries(a,b)`,
  `diffSeries(a,b)` use unique path expressions of the evaluated operands.
- `scale(metric,2)`, `offset(metric,5)`, `movingAverage(metric,2)`,
  `nonNegativeDerivative(metric)`, `keepLastValue(metric)`,
  `transformNull(metric,-1)`, `divideSeries(a,b)` use trimmed numeric
  formatting.
- `summarize(metric, "2min", "sum")` preserves the quoted arguments and adds
  spaces after commas, matching graphite-web.
- `alias(...)` replaces the name verbatim; `aliasByNode` returns the selected
  dot segments joined by `.`; `seriesByTag` returns canonical metric names.

## Deliberate deviations and limitations

1. **Legacy `movingAverage` override** — implemented as a process-level profile
   (`GRAPHITE_API_PROFILE=graphite-api`): the trailing two-point result is
   shifted one step with a leading `null`, matching the pinned `graphite-api`
   1.1.3 override in `DROP-FN-06`. The default profile is `graphite-web`.
2. **Legacy config files** — environment variables only. Setting
   `GRAPHITE_API_CONFIG` fails startup with a clear diagnostic naming the
   supported environment variables; legacy graphite-api YAML/Python
   configuration files are not parsed.
3. **Tag canonicalization at read time** — raw stored names are normalized when
   queried; invalid tagged records are hidden. If two raw variants of the same
   canonical tagged series both exist in ClickHouse and share a timestamp, the
   bucket average is emitted instead of last-write-wins; canonicalizing on
   ingest avoids this.
4. **No response cache** and **no image/PNG rendering**. The claimed function
   library beyond the starter set is listed with parity evidence in
   [`docs/functions.md`](functions.md); graphical/pass-through formatting
   functions and the remaining deferred registry entries are documented there.
   Regex functions use Rust's `regex` engine (no pattern backreferences or
   look-around; replacement backreferences are translated).
5. **Storage retention** (`DROP-STO-02`) is enforced by the ingest/storage
   port at write time; the API serves whatever ClickHouse exposes inside the
   requested non-future window. The demo ClickHouse TTL remains asynchronous
   and is not relied on for the 24-hour effective window.
6. **Prometheus metrics are not a drop-in compatibility surface** — they follow
   the separate Brownfield metrics contract and are explicitly excluded from
   the drop-in contract.
