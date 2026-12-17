# Reference behaviour and deliberate deviations

## References used

- Primary reference profile: Graphite-web / Whisper semantics as pinned by the
  `graphite-rs-stack` conformance contract draft 0.1.0 (`DROP-API-*`,
  `DROP-FN-*`, `DROP-TAG-*`, `DROP-VAL-01`).
- Legacy profile: `brutasse/graphite-api` 1.1.3 — only referenced for the
  documented `movingAverage` divergence, which this port does not implement as
  a target-selectable mode.
- Stack golden fixtures: `fixtures/golden/signals.json` and
  `fixtures/golden/functions.json` (identical to `graphite-rs-stack`).

## Response and time behaviour

- **Window membership** — lowercase bound exclusive, upper bound inclusive:
  `(from, until]`. A stored sample exactly at `from` is excluded; a sample at
  `until` is included. This matches Whisper's fetch intervals and
  `DROP-API-02`.
- **Grid** — timestamps are aligned to `step` (default 60 s). A series begins
  at the first bucket containing an in-window sample (leading empty steps are
  not emitted) and continues through `until`, with missing buckets rendered as
  `null`. Empty windows produce no series.
- **Consolidation** — when `maxDataPoints` forces a larger step, points are
  averaged per bucket; the step is rounded up to a multiple of the default
  step.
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

1. **Legacy `movingAverage` override** — not implemented. This port targets the
   `graphite-web` profile (trailing window including the current step).
2. **Legacy config files** — environment variables only; legacy graphite-api
   YAML/Python configuration is not accepted.
3. **Tag canonicalization at read time** — raw stored names are normalized when
   queried; invalid tagged records are hidden. If two raw variants of the same
   canonical tagged series both exist in ClickHouse and share a timestamp, the
   bucket average is emitted instead of last-write-wins; canonicalizing on
   ingest avoids this.
4. **No response cache**, **no image/PNG rendering**, **no graphical
   functions**, and **no non-starter function catalog** beyond the table in
   the README.
5. **Storage retention and future clipping** are not enforced here; ClickHouse
   TTL is asynchronous (30 days in the demo schema), so effective 24-hour
   retention/clipping belongs to the ingest/storage port.
