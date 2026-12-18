# Graphite function library: prioritized inventory and consolidation contract

Status: **Tested (proof pending)** for the claimed function set and the
`consolidate`/`maxDataPoints` clause. Oracle: **graphite-web 1.1.10**
(`6d5d845303eba9d1a2feeec58176420543374991`, primary render oracle), with
**`brutasse/graphite-api` 1.1.3** (`0886b7a`) as the legacy API oracle.
Model-level Lean theorems are in
[`proofs/lean/GraphiteApiProofs/Functions.lean`](../proofs/lean/GraphiteApiProofs/Functions.lean);
implementation refinement is not proved, so this is not **Proven drop-in**.

## 1. Registry accounting and prioritization

The pinned oracle registries expose 154 `SeriesFunctions` render entries in
graphite-web 1.1.10 and 126 entries in legacy graphite-api 1.1.3 (each also has
3 `PieFunctions` entries; the two registries overlap heavily, and the union is
~284 function/alias rows once aliases are counted separately). This port
claims **90/154** graphite-web registry entries: 18 existing starter/alias
entries and **72 new entries** added by BRO-36. Every claimed new function is
exercised by the oracle parity fixture
[`fixtures/oracle/functions.json`](../fixtures/oracle/functions.json) and
[`crates/api/tests/oracle_function_parity.rs`](../crates/api/tests/oracle_function_parity.rs)
(121 cases executed against graphite-web 1.1.10, plus the existing starter
contract/golden tests). The remaining 63 registry entries are deferred with
rationale in section 4.

Priority is based on common Grafana/Graphite dashboard usage: value/alias
transforms first, then moving windows, aggregation/percent combine helpers,
series filters/sorting/grouping, and finally percentile/removal transforms.

## 2. Claimed functions and aliases

### 2.1 Starter set (unchanged claims)

`alias`, `aliasByNode`, `scale`, `offset`, `sumSeries` (`sum`),
`averageSeries` (`avg`, plus existing `average`), `maxSeries` (`max`),
`minSeries` (`min`), `diffSeries` (`diff`), `derivative`,
`nonNegativeDerivative`, `divideSeries`, `movingAverage`, `summarize`,
`keepLastValue`, `transformNull` (also accepts graphite-web's optional
`referenceSeries` third argument), and `seriesByTag`.

Evidence: the starter conformance suite plus
[`fixtures/golden/functions.json`](../fixtures/golden/functions.json),
[`scripts/verify_live.py`](../scripts/verify_live.py), and the unit tests in
[`crates/api/src/functions.rs`](../crates/api/src/functions.rs).
`transformNull`'s `referenceSeries` form is additionally covered by the oracle
fixture (`transformNull-ref-present`, `transformNull-ref-gap`).

### 2.2 Newly claimed functions (all in graphite-web 1.1.10 registry)

| Family | Functions | Aliases | Why / dashboard priority | Parity cases |
| --- | --- | --- | --- | --- |
| Alias/name | `aliasSub`, `aliasByMetric`, `substr` | — | Most common legend cleanup after `alias`/`aliasByNode`; regex rename and node slicing are used heavily in Grafana dashboards | `aliasSub-regex`, `aliasSub-backref`, `aliasByMetric`, `substr-range`, `substr-negative`, `alias-substr-nested`, `sum-aliasByMetric-path-expr` |
| Value transforms | `scaleToSeconds`, `offsetToZero`, `pow`, `squareRoot`, `invert`, `absolute`, `log`, `round`, `perSecond`, `integral`, `delay`, `interpolate`, `changed`, `isNonNull` | `logarithm` (extension alias for `log`) | Core arithmetic/rate normalization and gap handling; `perSecond`/`integral`/`interpolate` cover rate and counter dashboards | `scaleToSeconds-120`, `scaleToSeconds-30`, `perSecond-a`, `perSecond-c-gaps`, `offsetToZero`, `pow`, `squareRoot`, `invert`, `absolute`, `log-base2`, `log-default`, `logarithm-alias`, `round-default`, `round-precision`, `integral`, `delay-positive`, `delay-negative`, `interpolate`, `interpolate-limit`, `changed`, `isNonNull` |
| Consolidation | `consolidateBy`, `cumulative` | — | Selects the consolidation function applied by `maxDataPoints`; `cumulative` is `consolidateBy(...,'sum')` | `consolidateBy`, `cumulative`, `mdp-consolidate-*`, `mdp-cumulative`, `mdp-pipeline-*` |
| Moving windows | `movingSum`, `movingMin`, `movingMax`, `movingMedian` | — | Common rolling-window aggregations; trailing window on the `graphite-web` profile with optional `xFilesFactor` | `movingSum-2`, `movingMin-2`, `movingMax-2`, `movingMedian-2`, `movingSum-3`, `movingMin-3`, `movingMax-3`, `movingMedian-3-gaps`, `movingSum-2-gaps`, `movingMin-2-gaps`, `movingMax-2-gaps`, `movingSum-120s`, `movingSum-2-xff1`, `movingMin-2-xff1`, `movingMax-2-xff1`, `movingMedian-2-xff1` |
| Combine/aggregate | `multiplySeries`, `stddevSeries`, `rangeOfSeries`, `countSeries`, `percentileOfSeries`, `powSeries`, `asPercent`, `divideSeriesLists`, `aggregate`, `aggregateWithWildcards`, `sumSeriesWithWildcards`, `averageSeriesWithWildcards`, `multiplySeriesWithWildcards` | `pct` → `asPercent` | Percent-of-total, per-series division, wildcard grouping and custom aggregation are common in mixed-metric dashboards | `multiplySeries`, `multiplySeries-single`, `stddevSeries`, `rangeOfSeries`, `countSeries-wildcard`, `percentileOfSeries-50`, `percentileOfSeries-interp`, `powSeries`, `asPercent-series-total`, `asPercent-sum-total`, `asPercent-scalar-total`, `pct-alias`, `asPercent-matched-totals`, `divideSeriesLists`, `aggregate-sum`, `aggregate-avg`, `aggregateWithWildcards`, `sumSeriesWithWildcards`, `averageSeriesWithWildcards`, `multiplySeriesWithWildcards` |
| Series filters | `filterSeries`, `maximumAbove`, `minimumAbove`, `maximumBelow`, `minimumBelow`, `currentAbove`, `currentBelow`, `averageAbove`, `averageBelow`, `limit`, `exclude`, `grep`, `removeEmptySeries`, `fallbackSeries` | — | Top-N/threshold filtering and regex selection are frequent in Grafana template dashboards | `filterSeries`, `maximumAbove`, `minimumAbove`, `maximumBelow`, `minimumBelow`, `currentAbove`, `currentBelow`, `averageAbove`, `averageBelow`, `limit`, `exclude`, `grep`, `removeEmptySeries`, `removeEmptySeries-xff1`, `fallbackSeries-missing`, `fallbackSeries-present` |
| Sorting/ranking | `highest`, `lowest`, `highestCurrent`, `highestMax`, `highestAverage`, `lowestCurrent`, `lowestAverage`, `sortBy`, `sortByName`, `sortByTotal`, `sortByMaxima`, `sortByMinima`, `mostDeviant` | — | Ranking and deterministic legend ordering | `highestCurrent`, `highestMax`, `highestAverage`, `lowestCurrent`, `lowestAverage`, `highest`, `lowest`, `sortByName`, `sortByName-natural`, `sortByTotal`, `sortByMaxima`, `sortByMinima`, `sortBy`, `mostDeviant` |
| Percentile/removal | `nPercentile`, `removeAboveValue`, `removeBelowValue`, `removeAbovePercentile`, `removeBelowPercentile` | — | Outlier/cap filtering and percentile reference lines | `nPercentile`, `removeAboveValue`, `removeBelowValue`, `removeAbovePercentile`, `removeBelowPercentile` |
| Grouping | `group`, `groupByNode`, `groupByNodes` | — | Splitting wildcard results into per-node or multi-node groups | `group`, `groupByNode-sum`, `groupByNodes-sum` |

`transformNull` also keeps its starter behavior and adds graphite-web's
`referenceSeries` third argument (`transformNull-ref-present`,
`transformNull-ref-gap`).

### 2.3 Parity evidence and reproduction

The fixture records target expression, evaluated series `name`, `start`,
`step`, `values`, and for `maxDataPoints` cases the graphite-web
`renderViewJson` `(value, timestamp)` datapoints after per-series
consolidation. The Rust integration test evaluates the same targets with the
production `Evaluator` and compares values with `1e-6` tolerance and exact
names/grids/timestamps:

```bash
cargo test --workspace --test oracle_function_parity
cargo test --workspace
```

The fixture is generated by [`scripts/oracle_parity.py`](../scripts/oracle_parity.py),
which executes graphite-web 1.1.10's `webapp/graphite/render/functions.py` and
`TimeSeries`/`renderViewJson` consolidation directly (pinned source commit
`6d5d845303eba9d1a2feeec58176420543374991`):

```bash
GRAPHITE_WEB_ROOT=/path/to/graphite-web-6d5d845 \
  python3 scripts/oracle_parity.py --out fixtures/oracle/functions.json
``` Values were also cross-checked
against the pinned graphite-api 1.1.3 oracle where the two agree; known
graphite-api divergences (for example `movingMedian` even-window and
`maxDataPoints == 1` handling) follow the graphite-web primary profile.

## 3. Contract clause: `consolidate` / `maxDataPoints`

**Clause `DROP-FN-08` — Consolidation and `maxDataPoints`.** (Proposed
contract-revision id for the v0.1.0 starter extension; v0.1.0 §6 previously
excluded `maxDataPoints`/`consolidateBy`.) On the `graphite-web` profile, `maxDataPoints` is a **JSON render-stage** operation
applied **after** every target function has evaluated on the normal query
grid. It is not part of query-grid step selection (`align_window`).

1. **Per-series consolidation function.** Every evaluated series carries a
   consolidation function, default `average`. `consolidateBy(seriesList,
   func)` sets it to one of `sum`, `average`, `avg`, `avg_zero`, `min`, `max`,
   `first`, or `last` (unknown names are rejected with HTTP 400);
   `cumulative(series)` is `consolidateBy(..., "sum")`. `consolidateBy` and
   `cumulative` rename the series to `consolidateBy(<name>,"<func>")`.
2. **Pipeline propagation.** Pointwise/in-place and copy-based transforms
   preserve the incoming consolidation function
   (`alias`, `aliasSub`, `aliasByNode`, `aliasByMetric`, `substr`, `scale`,
   `scaleToSeconds`, `offset`, `offsetToZero`, `pow`, `squareRoot`, `invert`,
   `absolute`, `log`, `round`, `keepLastValue`, `transformNull`, `changed`,
   `isNonNull`, `interpolate`, `derivative`, `nonNegativeDerivative`,
   `summarize`, `movingAverage`, `movingSum`, `movingMin`, `movingMax`,
   `movingMedian`, `delay`, `integral`, `perSecond`, `nPercentile`, filters
   and sorting/limit pass-throughs). Aggregators/combine functions that create
   a new output series reset the default to `average` (`sumSeries`,
   `averageSeries`, `maxSeries`, `minSeries`, `diffSeries`, `multiplySeries`,
   `stddevSeries`, `rangeOfSeries`, `countSeries`, `percentileOfSeries`,
   `powSeries`, `asPercent`, `divideSeries`, `divideSeriesLists`,
   `aggregate*`, `groupByNodes`). Thus
   `derivative(consolidateBy(m,"sum"))` consolidates with `sum`, while
   `sumSeries(consolidateBy(m,"sum"),b)` consolidates with `average`.
   `consolidateBy` wrapped *outside* an aggregator overrides the reset.
3. **Ordering.** Function evaluation (including `derivative`,
   `movingAverage`, `summarize`, `keepLastValue`, gap and window logic) runs
   on the unconsolidated grid first; `maxDataPoints` groups those outputs
   afterwards. `maxDataPoints` is ignored for `msgpack`/`csv` render formats
   (matching graphite-web's JSON view). `maxDataPoints=0` is treated as no
   consolidation.
4. **Global range.** For all series from all repeated `target` parameters in
   a render, let `start = min(series.start)`, `end = max(series.end)` (Rust
   `Series.end` is exclusive, like graphite-web's fetched `TimeSeries.end`),
   and `timeRange = end - start`.
5. **`maxDataPoints == 1`.** Each series is consolidated as a single bucket
   of `len(values)` points; one datapoint at the series start timestamp.
6. **`maxDataPoints > 1`.** For each series with step `s`, let
   `points = timeRange / s` (float division). If `maxDataPoints >= points`,
   the series is emitted unchanged as `(value, start + i*s)` for each value.
   Otherwise:
   - `valuesPerPoint = ceil(points / maxDataPoints)`;
   - `secondsPerPoint = valuesPerPoint * s`;
   - `nudge = secondsPerPoint + (start mod s) - (start mod secondsPerPoint)`
     (non-negative Euclidean modulo, as in Python);
   - new start = `start + nudge`; remove the first `nudge/s - 1` values;
   - group the remaining values in consecutive chunks of `valuesPerPoint`
     (the final partial chunk is included);
   - emit datapoints at `newStart + k * secondsPerPoint` while the timestamp
     is `<= series.end - s`, zipped with the consolidated chunks (the final
     label can land on the exclusive end timestamp, matching graphite-web's
     `TimeSeries.datapoints`).
7. **Bucket values.** A chunk with no present (non-null) value yields `null`
   (graphite-web default `xFilesFactor = 0`). Otherwise `sum` sums present
   values, `average`/`avg` averages present values, `min`/`max`/`first`/`last`
   operate on present values, and `avg_zero` treats nulls as zero and divides
   by the full chunk length.
8. **Naming and tags.** Consolidation does not change series names or tags;
   `consolidateBy`/`cumulative` naming follows rules in (1).

`maxDataPoints` was previously listed as out of scope because it altered
query-grid step selection before evaluation. Moving it to the render stage
matches direct parity cases (`mdp-average`, `mdp-one`, `mdp-two`,
`mdp-consolidate-sum/max/min/first/last/avgzero`, `mdp-cumulative`,
`mdp-pipeline-derivative`, `mdp-pipeline-aggregate-reset`, `mdp-align-240`,
`mdp-delay`, `mdp-multi-target`) and HTTP pipeline coverage
(`render_max_data_points_consolidates_after_functions`).

Legacy divergence: graphite-api 1.1.3 applies a similar but older
`prune_datapoints` rule (no `maxDataPoints == 1` special case and no
`avg_zero`/`first`/`last`), so the `graphite-api` legacy profile follows the
primary `graphite-web` behavior here rather than the legacy quirk.

## 4. Deferred registry entries (not claimed yet)

The remaining 63 graphite-web 1.1.10 registry entries are tracked here so the
inventory is exhaustive; none is claimed in the README matrix:

- **Time/preview or window-state functions (next wave):**
  `exponentialMovingAverage`, `constantLine`, `identity`, `aggregateLine`,
  `timeShift`, `timeSlice`, `timeStack`, `integralByInterval`,
  `smartSummarize`, `hitcount`, `movingWindow`. These need preview fetch,
  request-context start/end, or bucket-boundary behavior verified against the
  full render oracle.
- **Higher-order/series transforms (next wave):**
  `aliasByTags`, `aliasQuery`, `applyByNode`, `map`/`mapSeries`,
  `reduce`/`reduceSeries`, `groupByTags`, `useSeriesAbove`, `weightedAverage`,
  `linearRegression`, `holtWintersForecast`,
  `holtWintersConfidenceBands`, `holtWintersConfidenceArea`,
  `holtWintersAberration`, `stdev`, `averageOutsidePercentile`,
  `removeBetweenPercentile`, `setXFilesFactor`/`xFilesFactor`,
  `compressPeriodicGaps`.
- **List/aggregation helpers:** `aggregateSeriesLists`, `sumSeriesLists`,
  `diffSeriesLists`, `multiplySeriesLists`, `minMax`, `add`, `exp`, `logit`,
  `sigmoid`, `lower`, `upper`, `unique`.
- **Graphical/legend formatting (JSON surface or out of scope):** `alpha`,
  `color`, `lineWidth`, `dashed`, `stacked`, `areaBetween`, `secondYAxis`,
  `drawAsInfinite`, `verticalLine`, `threshold`, `cactiStyle`, `legendValue`, `events`. The JSON render API has no image
  output; pass-through metadata options and image-only functions are deferred
  pending an explicit JSON-surface decision.
- **Test/synthetic generators:** `time`/`timeFunction`,
  `sin`/`sinFunction`, `randomWalk`/`randomWalkFunction`.
- **Image/pie functions:** `PieFunctions` (`average`, `maximum`, `minimum`)
  are out of scope for the JSON render API.

## 5. Known gaps

- Regex-backed functions (`aliasSub`, `exclude`, `grep`) use Rust's `regex`
  engine, which has Python-compatible `re.sub`/search behavior for the
  supported syntax but does not implement backreferences or look-around in
  patterns (replacement backreferences such as `\1`/`\g<1>` are translated).
- `maxDataPoints` is applied to JSON only; `msgpack`/`csv` output formats
  ignore it, matching the graphite-web JSON-path oracle.
- All new functions are covered by model-level Lean theorems only; the
  implementation-refinement proof remains gated by BRO-14 follow-up.
