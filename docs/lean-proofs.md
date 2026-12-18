# Lean 4 compatibility proofs

Project: [`proofs/lean/`](../proofs/lean) — builds with `lake build`
(toolchain `leanprover/lean4:v4.37.1`, no external dependencies).

Status on 2026-12-18: `lake build` succeeds for
`GraphiteApiProofs.Grid`, `GraphiteApiProofs.Functions`,
`GraphiteApiProofs.FunctionsLibrary`, and `GraphiteApiProofs.Tags`
(13 jobs, no `sorry`).

**Proof level: model only.** These proofs are properties of the Lean model and
contract examples. **Implementation refinement — that the Rust code refines these
models — is not proved.** No surface in this repository is **Proven drop-in**;
tested surfaces are **Tested (proof pending)** or **Partial** (BRO-14, 2026-12-17).
Per-clause proof status is in [`docs/proof-status.md`](proof-status.md); the
stack-wide definition of implementation refinement, model-to-code plan, cost and
decision are in
[graphite-rs-stack ADR 0002](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/adr/0002-lean-implementation-refinement-proof-bar.md)
and the
[Lean implementation-refinement plan](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/plan/lean-implementation-refinement.md).

This repository's proofs model the clauses of the approved drop-in contract
v0.1.0 (`graphite-rs-stack/docs/contract/drop-in.md`) that the Graphite API
port owns. The stack repository also carries the independent contract model in
`graphite-rs-stack/proofs/lean/` with clause traceability in its `README.md`.

## What is proven

Model values use `Rat` (exact) and `Nat`/`Int` timestamps.

### `GraphiteApiProofs/Grid.lean`

| Theorem | Contract clause | Meaning |
| --- | --- | --- |
| `from_excluded`, `point_at_or_before_from_excluded` | `DROP-API-02` | A sample at the lower bound (or earlier) is outside `(from, until]`. |
| `until_included` | `DROP-API-02` | The upper bound is included when `from < until`. |
| `point_after_until_excluded` | `DROP-API-02` | Samples after `until` are excluded. |
| `grid_head` | `DROP-API-02` | The emitted grid starts at the first in-window sample; leading steps are omitted. |
| `grid_last_mem`, `grid_mem_upper` | `DROP-API-02` | The grid continues through `until`. |
| `grid_length`, `grid_get` | `DROP-API-02` | Grid timestamps are exactly `first + k*step` for `0 ≤ k ≤ m`. |
| `grid_strictMono` | `DROP-API-01` | JSON `datapoints` timestamps are strictly increasing for `step > 0`. |
| `renderValuesOf_get` | `DROP-API-02` | Missing steps are emitted as `none` (`null`); present steps emit the stored value. |

### `GraphiteApiProofs/Functions.lean`

| Theorem | Contract clause | Meaning |
| --- | --- | --- |
| `sumAt_*`, `averageAt_*`, `maxAt_*`, `minAt_*` | `DROP-FN-01` | Combine functions ignore a missing operand; both-present formulas. |
| `combine_contract_example` | `DROP-FN-01` | Full contract combine table (`sumSeries`, `averageSeries`, `maxSeries`, `diffSeries`) including the pinned `diffSeries` edge case (24 at offset 0). |
| `diffAt_both`, `diffAt_pinned_edge` | `DROP-FN-01` | `a - b` when both present; present operand returned unchanged when the first is missing. |
| `scaleAt_*`, `offsetAt_*`, `scale_contract_example`, `offset_contract_example`, `scale_name_contract_example` | `DROP-FN-02` | Transforms preserve nulls, transform present values, and produce the canonical name. |
| `alias_by_node_contract_example`, `alias_contract_example` | `DROP-FN-02` | `aliasByNode` output names (`gold`, `function`) and `alias` replacement. |
| `keepLastGo_present`, `keepLastGo_missing`, `keepLastGo_leading_none`, `keep_last_value_contract_example` | `DROP-FN-03` | Carry-forward semantics; leading nulls stay null; contract gap example. |
| `transformNull_present`, `transformNull_missing`, `transform_null_contract_example` | `DROP-FN-03` | Present values unchanged, nulls replaced. |
| `derivative_contract_example` | — | First-order derivative of the golden counter. |
| `nonNeg_first_is_none`, `nonNeg_increase`, `nonNeg_reset`, `non_negative_derivative_contract_example` | `DROP-VAL-01`, `DROP-FN-04` | First sample null; increase yields delta; counter reset yields null; contract example. |
| `moving_average_first_point` | `DROP-FN-06` | Graphite-web trailing window including the current step: first point is the current value (not null). |
| `moving_average_contract_example`, `moving_average_contract_first_point` | `DROP-FN-06` | Two-point trailing averages `[100, 105, 107.5, 112.5, 125]`. |
| `moving_average_legacy_contract_example` | `DROP-FN-06` (legacy override) | Legacy `graphite-api` lagging sequence `[null, 100, 105, 107.5, 112.5]`. |
| `moving_average_profile_divergence` | `DROP-FN-06` | The first step differs between the `graphite-web` and legacy `graphite-api` profiles. |
| `summarize_contract_example`, `summarize_name_contract_example` | `DROP-FN-05` | Epoch-aligned 2-minute buckets emit `[(-240, 210), (-120, 225), (0, 130)]` and the exact spaced name. |

### `GraphiteApiProofs/FunctionsLibrary.lean` (`DROP-FN-08`, BRO-36)

| Theorem | Contract clause | Meaning |
| --- | --- | --- |
| `multiplyAt_*`, `rangeOf_contract_example` | `DROP-FN-08` | Extra combine functions: missing operands, single-present range, null range. |
| `asPercent_contract_examples` | `DROP-FN-08` | Percentage of present values; missing/zero denominators yield `none`. |
| `absolute_contract_example`, `scaleToSeconds_contract_example`, `integral_contract_example`, `changed_contract_example`, `isNonNull_contract_example`, `delay_contract_example` | `DROP-FN-08` | Value transforms preserve gaps and follow graphite-web examples. |
| `movingSum_contract_example`, `movingMin_contract_example`, `movingMax_contract_example`, `movingMedian_contract_example` | `DROP-FN-08` | Trailing-window sum/min/max and even-window median on the `graphite-web` profile. |
| `filter_operator_contract_example`, `percentile50_contract_example` | `DROP-FN-08` | Filter comparison operators and non-interpolating NIST 50th percentile selection. |
| `consolidate_bucket_contract_examples`, `consolidate_chunks_contract_example`, `mdp_nudge_aligned_example`, `mdp_sum_pipeline_contract_example`, `cumulative_is_sum` | `DROP-FN-08` | Consolidation functions (`sum`, `average`, `avg_zero`, `min`, `max`, `first`, `last`), final partial chunk, `maxDataPoints` nudge, pipeline example, `cumulative` alias. |

### `GraphiteApiProofs/Tags.lean`

| Theorem | Contract clause | Meaning |
| --- | --- | --- |
| `parse_segment_*`, `parse_tags_valid_web1`, `parse_tags_invalid_segment` | `DROP-TAG-02` | `key=value` parsing accepts valid segments and rejects `broken`, empty key, and empty value; any malformed segment rejects the record. |
| `duplicate_tag_last_wins_contract_example`, `last_value_contract_example` | `DROP-TAG-01` | Repeated `host` keeps the last value `web1`. |
| `canonical_tagged_name_contract_example` | `DROP-TAG-01` | Contract input `region=us;host=web2;host=web1` canonicalizes to `gold.tagged.cpu;host=web1;region=us`. |
| `canonical_tagged_name_keys_sorted_contract_example` | `DROP-TAG-01` | Canonical keys are sorted (`host` before `region`). |
| `output_tags_includes_name_and_tags` | `DROP-TAG-01` | JSON `tags` carries `name`, `host`, and `region`. |
| `insertion_sort_nat_sorted`, `insertNat_pairwise`, `insertNat_mem` | — | Abstract `Nat` total-order model: insertion sort over keys is sorted for all inputs. |

## Proof-method caveats

- General theorems (`Grid.lean`, general lemmas in `Functions.lean`, the `Nat`
  insertion-sort theorem) are kernel-checked.
- Concrete contract examples involving `Rat` arithmetic or `String` reduction
  use `native_decide` (Lean's `Lean.ofReduceBool`), which evaluates the
  decidable check in compiled code and adds that constant as an axiom for the
  theorem. This is standard Lean practice and is noted here for honesty.
- `Rat` models `f64` arithmetic exactly; floating-point rounding, NaN/+Inf
  handling beyond the implementation's `is_finite` filters, and formatting of
  `f64` in canonical names are not modeled (covered by Rust tests).

## Unproven surfaces (explicit)

- General `String`-key canonicalization theorem for arbitrary tag lists
  (last-write-wins + sortedness is proven for the contract examples and the
  abstract `Nat` model, and tested on Rust `String` keys; a fully general
  theorem over `String` lists was **not** formalized).
- `divideSeries`, `minSeries`, `seriesByTag` selection logic, and `aliasByNode`
  for arbitrary inputs beyond the checked examples (tested in Rust; not
  generally proven in Lean).
- `maxDataPoints` alignment/chunking beyond the concrete model examples in
  `FunctionsLibrary.lean`; the Rust implementation also applies the graphite-web
  global-range rule and per-series consolidation-function propagation, which are
  covered by the oracle parity fixture and HTTP tests.
- `xFilesFactor` thresholds beyond the trailing-window first-point case.
- Query-time clipping of future-dated samples (`DROP-TIME-03` at the render
  boundary) beyond the Rust unit/conformance tests; the ingest-side future and
  retention models live in `graphite-rs-stack/proofs/lean`.
- HTTP parsing, URL decoding, JSON/msgpack/CSV serialization shapes, the
  graphite-web remote-fetch leading-null padding shim, and the Prometheus
  metric contract (covered by Rust unit/integration and local graphite-web
  tests; the shim and monitoring contract are outside the drop-in contract).
- ClickHouse SQL generation, `param_mN` binding, `FINAL` duplicate collapse,
  and identifier validation (covered by Rust unit/integration tests).
- Legacy `graphite-api` YAML/Python configuration file parsing — not
  implemented; `GRAPHITE_API_CONFIG` is rejected with an explicit diagnostic.
- Ingest, plaintext/pickle decoding, storage retention (`DROP-STO-02`),
  go-carbon config checks, and the full Compose/Grafana end-to-end path
  (other components / other tasks).
