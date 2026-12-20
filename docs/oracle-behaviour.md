# Reference behaviour and deliberate deviations

## References used

- Primary reference profile: Graphite-web / Whisper semantics as pinned by the
  `graphite-rs-stack` conformance contract 0.3.0 (revision of approved 0.1.0;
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
- **Grid** — timestamps are aligned to `step` (default 60 s). The aligned grid
  starts at the first step-aligned slot strictly after `from` and continues
  through the last step-aligned slot not after `until`; the full grid is
  emitted for an existing series, with missing and leading steps rendered as
  `null`. An existing series over a window with no stored samples returns the
  aligned all-`null` grid (for a collapsed same-step window, the oracle's
  single `null` datapoint) rather than `[]`. A metric that does not exist, a
  window entirely in the future, or a window entirely beyond the effective
  retention window returns no series.
- **Retention fetch bounds** — render mirrors Whisper's `file_fetch`: a window
  with `until < now - RETENTION_SECONDS` returns `[]`, and a window crossing
  the boundary is clipped to `now - RETENTION_SECONDS` before grid alignment.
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
- **Msgpack find** — additive extension for graphite-web's `RemoteFinder`
  (`CLUSTER_SERVERS = ["...?format=msgpack"]`): array of maps with `path`,
  `is_leaf`, and `intervals` (list of `[start, end]` pairs). It is not one of
  graphite-api 1.1.3's accepted `/metrics/find` formats.
- **`/metrics/find` (graphite-api v1.1.3 `00a0e5b` parity)** — `query` is
  required; `format` defaults to `treejson`, accepts `treejson` and `completer`
  (case-sensitive), and rejects unknown values with
  `400 {"errors":{"format":"unrecognized format: ..."}}`. `wildcards`, `from`,
  and `until` are validated as Python integers (any non-zero `wildcards` value
  is truthy; `from`/`until` are validated but do not filter nodes); `position`
  is ignored, as in 1.1.3. Validation errors accumulate into
  `{"errors": {...}}` with HTTP 400. `treejson` emits wildcard nodes first when
  requested and at least two matches exist, then branches, then leaves
  (deduplicated by node name); `completer` appends `.` to branch paths and
  encodes `is_leaf` as 0/1. JSONP wraps responses produced through `jsonify`;
  `treejson` ignores `jsonp`, matching the oracle. `from` and `until` do not
  alter matching.
  Additive extensions beyond 1.1.3: `format=json` emits path-sorted
  `{path, is_leaf, intervals:[{start,end}]}`; `format=nodelist` selects one
  path position (negative allowed, validated only for this extension); and
  `format=msgpack` serves graphite-web's `RemoteFinder`.
- **`/metrics/expand` (graphite-api v1.1.3 `00a0e5b` parity)** — accepts
  repeated `query`, validates `leavesOnly` and `groupByExpr` as Python integers
  (non-zero truthy), and returns `{"results":[...]}` (sorted union) or
  `{"results":{query:[...]}}` when `groupByExpr` is truthy. Branches and leaves
  are both returned unless `leavesOnly` is truthy; errors use the
  `{"errors":{...}}` 400 shape. JSONP is supported.
- **Discovery glob semantics (graphite-api v1.1.3)** — each dot-separated path
  component is matched with Python `fnmatch`: `*`, `?`, `[seq]`/`[!seq]` classes
  with ranges (a leading `^` is a literal member, as in Python), plus 1.1.3's
  single-pass `{a,b}` brace expansion from the first `{` to the first following
  `}`. `**` is an ordinary single-component fnmatch wildcard (equivalent to
  `*`); it does not span dot segments or recurse through descendants. Empty
  path components match nothing (`""`, `.`, `..`, `test.`, and `test..foo`
  return no nodes). Backslash-escaped glob characters are stripped for matching
  and the matched path field is rewritten to the literal pattern field,
  matching the oracle's Whisper finder. Canonical tagged leaf names are matched
  as ordinary path segments (tags participate in glob matching); malformed
  tagged names are hidden by read-time canonicalization.
- **Discovery intervals** — ClickHouse-backed leaf intervals are the stored
  data coverage `[min_ts, max_ts + 60]`, not Whisper's wall-clock
  retention/mtime window. The parity fixture generator pins the oracle clock
  and archive retention so the two mappings coincide in parity comparisons.
- **CSV render** — `Target` header with timestamps from the first series, then
  `name,value,...` rows with empty cells for nulls and RFC-style quoting of
  names containing commas/quotes/newlines.
- **Tag autocomplete (`/tags/autoComplete/tags`, `/tags/autoComplete/values`)** —
  oracle graphite-web 1.1.10 tag views and `BaseTagDB` auto-completion, served
  from the canonical ClickHouse metric catalog (each valid metric contributes
  the implicit `name` tag plus its `;k=v` tags; malformed raw names are hidden).
  Both endpoints accept `GET` and form-encoded `POST`, read `expr` before falling
  back to `expr[]`, and accept but ignore `local`. `tagPrefix`/`valuePrefix`
  are literal start prefixes. Tag expressions support `=`, `!=`, `=~`, and
  `!=~` with start-anchored regexes; missing tags have value `""`, and at least
  one expression must not match the empty string. Results are unique,
  lexicographically sorted JSON string arrays limited by `limit` (default 100;
  explicit `limit=0` returns `[]`, matching graphite-web's `Store` slicing). An
  empty match is `[]`, never 404; non-GET/POST methods return 405.
  `/tags/autoComplete/values` requires a non-empty `tag` (`400
  {"error":"no tag specified"}` otherwise) and only considers series that carry
  a non-empty value for that tag.
- **graphite-web remote fetch** — `RemoteReader` requests with `local=1`/`noCache=1`
  evaluate Graphite functions locally against the same grid-aligned series with
  leading `null`s that every render client receives (`DROP-API-02`); the
  former padding shim is no longer needed.
- **Graphite `/metrics`** — Graphite metric discovery (`/metrics/find`
  equivalent); without `query` it returns HTTP 400 with
  `{"errors":{"query":"this parameter is required."}}`. Prometheus exposition lives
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
  spaces after commas, matching graphite-web. Its buckets span the aligned
  grid from the interval-aligned start through the interval-aligned end and
  include empty/trailing `null` buckets.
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
4. **No response cache** (the internal 2 s metric-catalog cache for catalogs
   with at least 10,000 metrics caches metadata, not responses), **no
   image/PNG rendering**, **no graphical functions**, and **no non-starter
   function catalog** beyond the table in the README.
5. **Storage retention** (`DROP-STO-02`) is enforced by the ingest/storage
   port at write time; the render path additionally mirrors Whisper's fetch
   bounds with `RETENTION_SECONDS` (default `86400`) so windows older than the
   effective retention return `[]` and boundary-crossing windows are clipped.
   The demo ClickHouse TTL remains asynchronous and is not relied on for the
   24-hour effective window.
6. **Prometheus metrics are not a drop-in compatibility surface** — they follow
   the separate Brownfield metrics contract and are explicitly excluded from
   the drop-in contract.
7. **Discovery endpoint extensions and interval mapping** — `/metrics/find`
   accepts additive `format=json`, `format=nodelist` (with `position`), and
   `format=msgpack` (graphite-web `RemoteFinder`) beyond graphite-api 1.1.3's
   `treejson`/`completer`, and reports ClickHouse stored data coverage in
   `intervals` instead of Whisper's wall-clock retention/mtime window. The
   parity fixture covers only 1.1.3 behavior; extensions have separate tests.
   Contract §6 no longer excludes the metrics/find APIs (BRO-236).
