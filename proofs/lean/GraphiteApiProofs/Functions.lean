import GraphiteApiProofs.Grid

/-!
# Starter function model (`DROP-FN-01` ... `DROP-FN-07`)

Models the per-step semantics of the starter Graphite functions in
`crates/api/src/functions.rs` using exact rational arithmetic (`Rat`). The
Rust implementation uses `f64`; the executable unit tests cover floating-point
behavior and tolerances (`1e-9`).

Series are modelled as aligned per-step value lists so that the combine,
transform, gap, counter, summarize, moving-average, and alias rules can be
proved independently of timestamp grid mechanics (see `Grid.lean`).
-/

namespace GraphiteApiProofs

abbrev Val := Option Rat

def mapVals (f : Val → Val) : List Val → List Val
  | [] => []
  | x :: xs => f x :: mapVals f xs

/-! ## Combine functions (`DROP-FN-01`) -/

/-- `sumSeries` / `averageSeries` / `maxSeries` ignore an absent operand. -/
def sumAt (a b : Val) : Val :=
  match a, b with
  | some x, some y => some (x + y)
  | some x, none => some x
  | none, some y => some y
  | none, none => none

theorem sumAt_both (x y : Rat) : sumAt (some x) (some y) = some (x + y) := rfl

theorem sumAt_missing_left (y : Rat) : sumAt none (some y) = some y := rfl

theorem sumAt_missing_right (x : Rat) : sumAt (some x) none = some x := rfl

theorem sumAt_both_missing : sumAt none none = none := rfl

def averageAt (a b : Val) : Val :=
  match a, b with
  | some x, some y => some ((x + y) / 2)
  | some x, none => some x
  | none, some y => some y
  | none, none => none

theorem averageAt_both (x y : Rat) :
    averageAt (some x) (some y) = some ((x + y) / 2) := rfl

theorem averageAt_missing_left (y : Rat) : averageAt none (some y) = some y := rfl

theorem averageAt_missing_right (x : Rat) : averageAt (some x) none = some x := rfl

def maxAt (a b : Val) : Val :=
  match a, b with
  | some x, some y => some (if x ≥ y then x else y)
  | some x, none => some x
  | none, some y => some y
  | none, none => none

theorem maxAt_missing_left (y : Rat) : maxAt none (some y) = some y := rfl

theorem maxAt_missing_right (x : Rat) : maxAt (some x) none = some x := rfl

def minAt (a b : Val) : Val :=
  match a, b with
  | some x, some y => some (if x ≤ y then x else y)
  | some x, none => some x
  | none, some y => some y
  | none, none => none

theorem minAt_missing_left (y : Rat) : minAt none (some y) = some y := rfl

theorem minAt_missing_right (x : Rat) : minAt (some x) none = some x := rfl

/-- `diffSeries`: pinned Graphite oracle edge behavior (`DROP-FN-01`): when
the first operand is absent and the second is present, the present operand is
returned unchanged. -/
def diffAt (a b : Val) : Val :=
  match a, b with
  | some x, some y => some (x - y)
  | none, some y => some y
  | some x, none => some x
  | none, none => none

theorem diffAt_both (x y : Rat) : diffAt (some x) (some y) = some (x - y) := rfl

theorem diffAt_pinned_edge (y : Rat) : diffAt none (some y) = some y := rfl

theorem diffAt_missing_right (x : Rat) : diffAt (some x) none = some x := rfl

/-- Contract combine example (`docs/contract/functions.md` section 3). -/
theorem combine_contract_example :
    let a : List Val := [some 12, some 13, some 14, none]
    let b : List Val := [some 21, some 22, some 23, some 24]
    (List.zipWith sumAt a b, List.zipWith averageAt a b, List.zipWith maxAt a b,
      List.zipWith diffAt a b) =
    ([some 33, some 35, some 37, some 24],
     [some (33 / 2), some (35 / 2), some (37 / 2), some 24],
     [some 21, some 22, some 23, some 24],
     [some (-9), some (-9), some (-9), some 24]) := by native_decide

/-! ## Value transforms (`DROP-FN-02`) -/

def scaleAt (k : Rat) : Val → Val
  | some x => some (k * x)
  | none => none

def offsetAt (k : Rat) : Val → Val
  | some x => some (x + k)
  | none => none

theorem scaleAt_some (k x : Rat) : scaleAt k (some x) = some (k * x) := rfl
theorem scaleAt_none (k : Rat) : scaleAt k none = none := rfl
theorem offsetAt_some (k x : Rat) : offsetAt k (some x) = some (x + k) := rfl
theorem offsetAt_none (k : Rat) : offsetAt k none = none := rfl

/-- `scale` preserves null steps and multiplies present values. -/
theorem scale_contract_example :
    mapVals (scaleAt 2) [some 10, some 20, some 30, some 40] =
      [some 20, some 40, some 60, some 80] := by native_decide

/-- `offset` preserves null steps and adds the delta to present values. -/
theorem offset_contract_example :
    mapVals (offsetAt 5) [some 10, some 20, some 30, some 40] =
      [some 15, some 25, some 35, some 45] := by native_decide

theorem scale_null_preserved (k : Rat) : scaleAt k none = none := rfl
theorem offset_null_preserved (k : Rat) : offsetAt k none = none := rfl

/-- `scale(metric,factor)` canonical name shape. -/
def scaleName (metric : String) (factor : Nat) : String :=
  s!"scale({metric},{factor})"

theorem scale_name_contract_example :
    scaleName "gold.function.gauge" 2 = "scale(gold.function.gauge,2)" := rfl

/-- `aliasByNode` selects a zero-based dot-separated node. -/
def aliasByNodeName (name : String) (node : Nat) : Option String :=
  (name.splitOn ".")[node]?

theorem alias_by_node_contract_example :
    aliasByNodeName "gold.function.gauge" 0 = some "gold" ∧
      aliasByNodeName "gold.function.gauge" 1 = some "function" := by
  native_decide

/-! ## Gap functions (`DROP-FN-03`) -/

def keepLastGo (prev : Val) : List Val → List Val
  | [] => []
  | cur :: rest =>
      let out := match cur with
        | some x => some x
        | none => prev
      let next := match cur with
        | some _ => cur
        | none => prev
      out :: keepLastGo next rest

theorem keepLastGo_present (prev : Val) (x : Rat) (rest : List Val) :
    keepLastGo prev (some x :: rest) = some x :: keepLastGo (some x) rest := rfl

theorem keepLastGo_missing (prev : Val) (rest : List Val) :
    keepLastGo prev (none :: rest) = prev :: keepLastGo prev rest := rfl

def repeatNone : Nat → List Val
  | 0 => []
  | n + 1 => none :: repeatNone n

/-- Leading missing steps before the first value remain missing. -/
theorem keepLastGo_leading_none (n : Nat) :
    keepLastGo none (repeatNone n) = repeatNone n := by
  induction n with
  | zero => rfl
  | succ n ih =>
      simp [repeatNone, keepLastGo_missing, ih]

/-- Contract gap example (`docs/contract/functions.md` section 5). -/
theorem keep_last_value_contract_example :
    keepLastGo none [some 10, none, some 20, none, some 30] =
      [some 10, some 10, some 20, some 20, some 30] := by native_decide

def transformNullAt (default : Rat) : Val → Val
  | some x => some x
  | none => some default

theorem transformNull_present (default x : Rat) :
    transformNullAt default (some x) = some x := rfl

theorem transformNull_missing (default : Rat) :
    transformNullAt default none = some default := rfl

/-- Contract `transformNull` example. -/
theorem transform_null_contract_example :
    mapVals (transformNullAt (-1)) [some 10, none, some 20, none, some 30] =
      [some 10, some (-1), some 20, some (-1), some 30] := by native_decide

/-- Leading grid nulls are replaced by `transformNull` rather than omitted
(`DROP-FN-03` consequence of the aligned grid). -/
theorem transform_null_leading_none (n : Nat) (default : Rat) :
    mapVals (transformNullAt default) (repeatNone n) =
      List.replicate n (some default) := by
  induction n with
  | zero => rfl
  | succ n ih =>
      simp [repeatNone, mapVals, transformNullAt, ih, List.replicate_succ]

/-! ## Counter derivatives (`DROP-VAL-01`, `DROP-FN-04`) -/

def derivativeStep (prev cur : Val) : Val :=
  match prev, cur with
  | some p, some c => some (c - p)
  | _, _ => none

def derivativeGo (prev : Val) : List Val → List Val
  | [] => []
  | cur :: rest => derivativeStep prev cur :: derivativeGo cur rest

def nonNegStep (prev cur : Val) : Val :=
  match prev, cur with
  | some p, some c => if c ≥ p then some (c - p) else none
  | _, _ => none

def nonNegGo (prev : Val) : List Val → List Val
  | [] => []
  | cur :: rest => nonNegStep prev cur :: nonNegGo cur rest

/-- The first sample has no preceding sample and yields `null`. -/
theorem nonNeg_first_is_none (x : Rat) (rest : List Val) :
    (nonNegGo none (some x :: rest)).head? = some none := rfl

/-- An increase yields `current - previous`. -/
theorem nonNeg_increase (p c : Rat) (h : p ≤ c) :
    nonNegStep (some p) (some c) = some (c - p) := by
  simp [nonNegStep, h]

/-- A decrease (counter reset) yields `null`. -/
theorem nonNeg_reset (p c : Rat) (h : ¬ p ≤ c) :
    nonNegStep (some p) (some c) = none := by
  simp [nonNegStep, h]

/-- Contract counter example (`docs/contract/functions.md` section 6). -/
theorem non_negative_derivative_contract_example :
    nonNegGo none [some 100, some 110, some 105, some 120, some 130] =
      [none, some 10, none, some 15, some 10] := by native_decide

/-- First-order derivative of the monotonically increasing golden counter. -/
theorem derivative_contract_example :
    derivativeGo none [some 1000, some 1010, some 1020] =
      [none, some 10, some 10] := by native_decide

/-! ## Moving average (`DROP-FN-06`) -/

/-- Trailing window of up to `w` steps ending at index `i` (inclusive),
containing only present (non-null) values. -/
def trailingWindow (w : Nat) (xs : List Val) (i : Nat) : List Rat :=
  (((xs.take (i + 1)).reverse.take w).filterMap (fun value => value))

def averageOf (xs : List Rat) : Rat :=
  xs.sum / (xs.length : Rat)

def movingAverageAt (w : Nat) (xs : List Val) (i : Nat) : Val :=
  match trailingWindow w xs i with
  | [] => none
  | ws => some (averageOf ws)

/-- On Graphite-web the trailing window includes the current step, so with
at least one available sample the first output step is the current value
itself (not `null` as in the legacy `graphite-api` profile). -/
theorem moving_average_first_point (w : Nat) (hw : w ≥ 1) (x : Rat) :
    movingAverageAt w [some x] 0 = some x := by
  cases w with
  | zero => omega
  | succ w =>
      have htake : ([some x] : List Val).take (0 + 1) = [some x] := rfl
      have hrev : ([some x] : List Val).reverse = [some x] := rfl
      have htake2 : ([some x] : List Val).take (w + 1) = [some x] := by
        cases w <;> rfl
      have hwin : trailingWindow (w + 1) [some x] 0 = [x] := by
        unfold trailingWindow
        rw [htake, hrev, htake2]
        rfl
      rw [movingAverageAt, hwin]
      simp only [averageOf]
      simp
      rw [Rat.div_def, Rat.add_zero]
      have hinv : (1 : Rat)⁻¹ = 1 := by rw [Rat.inv_def]; native_decide
      rw [hinv, Rat.mul_one]

/-- Contract moving-average example (`docs/contract/functions.md` section 8):
trailing two-point window on the graphite-web profile. -/
theorem moving_average_contract_example :
    let xs : List Val := [some 100, some 110, some 105, some 120, some 130]
    (movingAverageAt 2 xs 0, movingAverageAt 2 xs 1, movingAverageAt 2 xs 2,
      movingAverageAt 2 xs 3, movingAverageAt 2 xs 4) =
    (some 100, some 105, some (215 / 2), some (225 / 2), some 125) := by native_decide

theorem moving_average_contract_first_point :
    movingAverageAt 2 [some 100, some 110, some 105, some 120, some 130] 0 = some 100 := by
  native_decide

/-- Legacy `brutasse/graphite-api` 1.1.3 moves the trailing result one step to
the right and emits `null` at the first step (`DROP-FN-06` profile override). -/
def legacyMovingAverageAt (w : Nat) (xs : List Val) (i : Nat) : Val :=
  match i with
  | 0 => none
  | i + 1 => movingAverageAt w xs i

/-- Contract legacy `graphite-api` example (contract section 8.2). -/
theorem moving_average_legacy_contract_example :
    let xs : List Val := [some 100, some 110, some 105, some 120, some 130]
    (legacyMovingAverageAt 2 xs 0, legacyMovingAverageAt 2 xs 1,
      legacyMovingAverageAt 2 xs 2, legacyMovingAverageAt 2 xs 3,
      legacyMovingAverageAt 2 xs 4) =
    (none, some 100, some 105, some (215 / 2), some (225 / 2)) := by native_decide

theorem moving_average_profile_divergence :
    let xs : List Val := [some 100, some 110, some 105, some 120, some 130]
    movingAverageAt 2 xs 0 ≠ legacyMovingAverageAt 2 xs 0 := by native_decide

/-! ## Summarize (`DROP-FN-05`) -/

def bucketSum (interval : Nat) (points : List (Nat × Rat)) (k : Nat) : Rat :=
  ((points.filter (fun p => p.1 / interval = k)).map (fun p => p.2)).sum

def summarizeSpec (interval : Nat) (count : Nat) (points : List (Nat × Rat)) :
    List (Nat × Option Rat) :=
  (List.range count).map (fun k =>
    let values := (points.filter (fun p => p.1 / interval = k)).map (fun p => p.2)
    (k * interval, if values.isEmpty then none else some values.sum))

/-- Contract summarize example: epoch-aligned two-minute buckets span the
aligned grid (shifted to a 120-second-aligned base); the starter fixture's
three buckets are all non-empty. -/
theorem summarize_contract_example :
    summarizeSpec 120 3
        [(0, 100), (60, 110), (120, 105), (180, 120), (240, 130)] =
      [(0, some 210), (120, some 225), (240, some 130)] := by native_decide

/-- A trailing grid bucket with no stored samples is still emitted as `null`. -/
theorem summarize_trailing_null_bucket :
    summarizeSpec 120 4
        [(0, 100), (60, 110), (120, 105), (180, 120), (240, 130)] =
      [(0, some 210), (120, some 225), (240, some 130), (360, none)] := by
  native_decide

/-- Empty interior buckets are emitted as `null` between populated buckets. -/
theorem summarize_empty_bucket :
    summarizeSpec 120 3 [(0, 100), (240, 130)] =
      [(0, some 100), (120, none), (240, some 130)] := by native_decide

def summarizeName (name interval func : String) : String :=
  "summarize(" ++ name ++ ", \"" ++ interval ++ "\", \"" ++ func ++ "\")"

theorem summarize_name_contract_example :
    summarizeName "gold.summarize.counter" "2min" "sum" =
      "summarize(gold.summarize.counter, \"2min\", \"sum\")" := by native_decide

/-! ## Alias transform (`DROP-FN-02`) -/

/-- `alias(series,'name')` replaces the output name with the quoted string. -/
def aliasName (_original : String) (alias : String) : String := alias

theorem alias_contract_example :
    aliasName "golden.counter.requests" "Requests" = "Requests" := rfl

end GraphiteApiProofs
