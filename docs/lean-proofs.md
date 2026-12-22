# Lean 4 compatibility proofs

Project: [`proofs/lean/`](../proofs/lean) — builds with `lake build`
(toolchain `leanprover/lean4:v4.37.1`, no external dependencies).

Status on 2026-12-18: `lake build` succeeds for
`GraphiteApiProofs.Grid`, `GraphiteApiProofs.Functions`, and
`GraphiteApiProofs.Tags` (11 jobs, no `sorry`).

**Proof level: model-level specification checks only.** The project has 78
theorems/lemmas with 0 `sorry`: all are properties of the Lean model and
contract examples (specification checks), not implementation refinement. 28 of
the 78 declarations use `native_decide` (17 in `Functions.lean`, 11 in
`Tags.lean`); none binds the Rust code to the Lean model. **Implementation
refinement — that the Rust code refines these models — is not proved.** No
surface in this repository is **Proven drop-in**; tested surfaces are
**Tested (proof pending)** or **Partial** (BRO-14, 2026-12-17).
Per-clause proof status is in [`docs/proof-status.md`](proof-status.md); the
stack-wide definition of implementation refinement, model-to-code plan, cost and
decision are in
[graphite-rs-stack ADR 0002](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/adr/0002-lean-implementation-refinement-proof-bar.md)
and the
[Lean implementation-refinement plan](https://github.com/zerosoul13/graphite-rs-stack/blob/main/docs/plan/lean-implementation-refinement.md).

This repository's proofs model the clauses of the drop-in contract v0.1.0
(`graphite-rs-stack/docs/contract/drop-in.md`, including the BRO-49 aligned
render-grid, empty-data-window, and summarize-bucket-span revisions) that the
Graphite API port owns. The stack repository also carries the independent contract model in
`graphite-rs-stack/proofs/lean/` with clause traceability in its `README.md`.

## What is checked (model-level specification checks)

Model values use `Rat` (exact) and `Nat`/`Int` timestamps. Every theorem and
lemma below is a specification check of the Lean model or a contract example;
none is an implementation-refinement proof.

### `GraphiteApiProofs/Grid.lean`

| Theorem | Contract clause | Meaning |
| --- | --- | --- |
| `from_excluded`, `point_at_or_before_from_excluded` | `DROP-API-02` | A sample at the lower bound (or earlier) is outside `(from, until]`. |
| `until_included` | `DROP-API-02` | The upper bound is included when `from < until`. |
| `point_after_until_excluded` | `DROP-API-02` | Samples after `until` are excluded. |
| `grid_head` | `DROP-API-02` | The emitted grid starts at the first step-aligned slot strictly after `from`; leading steps are emitted as nulls. |
| `grid_nonempty` | `DROP-API-02` | A valid aligned grid is never empty, even over an empty-data window. |
| `grid_last_mem`, `grid_mem_upper` | `DROP-API-02` | The grid continues through `until`. |
| `grid_length`, `grid_get` | `DROP-API-02` | Grid timestamps are exactly `first + k*step` for `0 ≤ k ≤ m`. |
| `grid_strictMono` | `DROP-API-01` | JSON `datapoints` timestamps are strictly increasing for `step > 0`. |
| `renderValuesOf_get` | `DROP-API-02` | Missing steps are emitted as `none` (`null`); present steps emit the stored value. |
| `empty_data_window_renders_aligned_nulls` | `DROP-API-02` | An existing series over an empty-data window renders the full aligned grid with `none` (`null`) values rather than `[]`. |

### `GraphiteApiProofs/Functions.lean`

| Theorem | Contract clause | Meaning |
| --- | --- | --- |
| `sumAt_*`, `averageAt_*`, `maxAt_*`, `minAt_*` | `DROP-FN-01` | Combine functions ignore a missing operand; both-present formulas. |
| `combine_contract_example` | `DROP-FN-01` | Full contract combine table (`sumSeries`, `averageSeries`, `maxSeries`, `diffSeries`) including the pinned `diffSeries` edge case (24 at offset 0). |
| `diffAt_both`, `diffAt_pinned_edge` | `DROP-FN-01` | `a - b` when both present; present operand returned unchanged when the first is missing. |
| `scaleAt_*`, `offsetAt_*`, `scale_contract_example`, `offset_contract_example`, `scale_name_contract_example` | `DROP-FN-02` | Transforms preserve nulls, transform present values, and produce the canonical name. |
| `alias_by_node_contract_example`, `alias_contract_example` | `DROP-FN-02` | `aliasByNode` output names (`gold`, `function`) and `alias` replacement. |
| `keepLastGo_present`, `keepLastGo_missing`, `keepLastGo_leading_none`, `keep_last_value_contract_example` | `DROP-FN-03` | Carry-forward semantics; leading grid nulls stay null; contract gap example. |
| `transformNull_present`, `transformNull_missing`, `transform_null_leading_none`, `transform_null_contract_example` | `DROP-FN-03` | Present values unchanged; nulls, including leading grid nulls, are replaced. |
| `derivative_contract_example` | — | First-order derivative of the golden counter. |
| `nonNeg_first_is_none`, `nonNeg_increase`, `nonNeg_reset`, `non_negative_derivative_contract_example` | `DROP-VAL-01`, `DROP-FN-04` | First sample null; increase yields delta; counter reset yields null; contract example. |
| `moving_average_first_point` | `DROP-FN-06` | Graphite-web trailing window including the current step: first point is the current value (not null). |
| `moving_average_contract_example`, `moving_average_contract_first_point` | `DROP-FN-06` | Two-point trailing averages `[100, 105, 107.5, 112.5, 125]`. |
| `moving_average_legacy_contract_example` | `DROP-FN-06` (legacy override) | Legacy `graphite-api` lagging sequence `[null, 100, 105, 107.5, 112.5]`. |
| `moving_average_profile_divergence` | `DROP-FN-06` | The first step differs between the `graphite-web` and legacy `graphite-api` profiles. |
| `summarize_contract_example`, `summarize_trailing_null_bucket`, `summarize_empty_bucket`, `summarize_name_contract_example` | `DROP-FN-05` | Epoch-aligned 2-minute buckets span the aligned grid and emit `none` for empty and trailing buckets; exact spaced name. |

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
  theorem. Of the 78 declarations, 28 use `native_decide`: 17 in
  `Functions.lean` and 11 in `Tags.lean` (`Grid.lean` uses none). These are
  finite-example specification checks, never implementation-refinement
  theorems, and are noted here for honesty.
- `Rat` models `f64` arithmetic exactly; floating-point rounding, NaN/+Inf
  handling beyond the implementation's `is_finite` filters, and formatting of
  `f64` in canonical names are not modeled (covered by Rust tests).

## Unproven surfaces (explicit)

- Implementation refinement: all 78 declarations are model-level
  specification checks of the Lean model and contract examples; none binds
  this repository's Rust code to Lean, and no clause has a `refines_*` proof.
- General `String`-key canonicalization theorem for arbitrary tag lists
  (last-write-wins + sortedness is proven for the contract examples and the
  abstract `Nat` model, and tested on Rust `String` keys; a fully general
  theorem over `String` lists was **not** formalized).
- `divideSeries`, `minSeries`, `seriesByTag` selection logic, and `aliasByNode`
  for arbitrary inputs beyond the checked examples (tested in Rust; not
  generally proven in Lean).
- `maxDataPoints` step selection/consolidation.
- `xFilesFactor` thresholds beyond the trailing-window first-point case.
- Query-time clipping of future-dated samples (`DROP-TIME-03` at the render
  boundary) beyond the Rust unit/conformance tests; the ingest-side future and
  retention models live in `graphite-rs-stack/proofs/lean`.
- HTTP parsing, URL decoding, JSON/msgpack/CSV serialization shapes, the
  Whisper-compatible `RETENTION_SECONDS` window guard in `handle_render`, and
  the Prometheus metric contract (covered by Rust unit/integration and local
  graphite-web tests; the guard is a fetch-bound emulation and monitoring is
  outside the drop-in contract).
- `/metrics/find` and `/metrics/expand` discovery semantics (Python
  per-segment `fnmatch`, single-pass brace matching, response formats, error
  shapes, and tag-name matching) — not Lean-modeled in this repository; covered
  by oracle parity fixtures and integration tests against pinned graphite-api
  1.1.3 (`00a0e5b`), with additive extensions tested separately.
- ClickHouse SQL generation, `param_mN` binding, `FINAL` duplicate collapse,
  and identifier validation (covered by Rust unit/integration tests).
- Legacy `graphite-api` YAML/Python configuration file parsing — not
  implemented; `GRAPHITE_API_CONFIG` is rejected with an explicit diagnostic.
- Ingest, plaintext/pickle decoding, storage retention (`DROP-STO-02`),
  go-carbon config checks, and the full Compose/Grafana end-to-end path
  (other components / other tasks).
