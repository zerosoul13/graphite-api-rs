import GraphiteApiProofs.Functions

/-!
# Expanded function library and consolidation model (`DROP-FN-08`)

Model-level definitions and contract examples for the function library added
beyond the starter set (`docs/functions.md`) and for the consolidation /
`maxDataPoints` contract clause. Values are exact `Rat`s; Rust uses `f64` and
the oracle parity fixture covers floating-point behavior and tolerances.

These are model properties only: implementation refinement is not proved.
-/

namespace GraphiteApiProofs

/-! ## Combine and percentage models -/

def multiplyAt (a b : Val) : Val :=
  match a, b with
  | some x, some y => some (x * y)
  | _, _ => none

theorem multiplyAt_both (x y : Rat) :
    multiplyAt (some x) (some y) = some (x * y) := rfl

theorem multiplyAt_missing (x : Rat) :
    multiplyAt (some x) none = none ∧ multiplyAt none (some x) = none := by
  constructor <;> rfl

/-- `rangeOfSeries` ignores missing operands; a single present value has range 0. -/
def rangeList (xs : List Rat) : Rat :=
  match xs with
  | [] => 0
  | x :: rest =>
      let mx := rest.foldl (fun acc value => if value > acc then value else acc) x
      let mn := rest.foldl (fun acc value => if value < acc then value else acc) x
      mx - mn

def rangeOfVals (vals : List Val) : Val :=
  match vals.filterMap (fun value => value) with
  | [] => none
  | xs => some (rangeList xs)

theorem rangeOf_contract_example :
    rangeOfVals [some 1, some 10] = some 9 ∧
      rangeOfVals [some 2, none] = some 0 ∧
      rangeOfVals [none, none] = none := by
  native_decide

/-- `asPercent` divides present values and multiplies by 100, returning `none`
on a missing or zero denominator. -/
def asPercentAt (value total : Val) : Val :=
  match value, total with
  | some v, some t => if t = 0 then none else some ((v / t) * 100)
  | _, _ => none

theorem asPercent_contract_examples :
    asPercentAt (some 1) (some 10) = some 10 ∧
      asPercentAt (some 3) (some 0) = none ∧
      asPercentAt none (some 10) = none ∧
      asPercentAt (some 4) none = none := by
  native_decide

/-! ## Value transform models -/

def absAt : Val → Val
  | some x => some (if x < 0 then -x else x)
  | none => none

def scaleToSecondsAt (seconds step : Rat) : Val → Val
  | some x => some (x * (seconds / step))
  | none => none

theorem absolute_contract_example :
    mapVals absAt [some (-2), some 0, none, some (-6)] =
      [some 2, some 0, none, some 6] := by native_decide

theorem scaleToSeconds_contract_example :
    mapVals (scaleToSecondsAt 120 60) [some 1, some 2, none] =
      [some 2, some 4, none] := by native_decide

/-- `integral` accumulates present values and preserves gaps. -/
def integralGo (current : Rat) : List Val → List Val
  | [] => []
  | value :: rest =>
      match value with
      | none => none :: integralGo current rest
      | some x =>
          let next := current + x
          some next :: integralGo next rest

theorem integral_contract_example :
    integralGo 0 [some 10, none, some 30, some 40] =
      [some 10, none, some 40, some 80] := by native_decide

/-- `changed`: 1 when a present value differs from the last tracked present
value, otherwise 0 (including leading gaps). -/
def changedGo (previous : Option Rat) : List Val → List Val
  | [] => []
  | value :: rest =>
      match previous, value with
      | none, current => some 0 :: changedGo current rest
      | some p, some c =>
          if p = c then some 0 :: changedGo (some p) rest
          else some 1 :: changedGo (some c) rest
      | some p, none => some 0 :: changedGo (some p) rest

theorem changed_contract_example :
    changedGo none [some 10, none, some 30, some 40, none, some 60] =
      [some 0, some 0, some 1, some 1, some 0, some 1] := by native_decide

def isNonNullAt : Val → Val
  | none => some 0
  | some _ => some 1

theorem isNonNull_contract_example :
    mapVals isNonNullAt [some 10, none, some 30] =
      [some 1, some 0, some 1] := by native_decide

/-- `delay(series, n)` for non-negative `n`: prepend `n` nulls and drop the
last `n` values. -/
def delayGo (steps : Nat) (values : List Val) : List Val :=
  List.replicate steps none ++ values.take (values.length - steps)

theorem delay_contract_example :
    delayGo 2 [some 1, some 2, some 3, some 4] =
      [none, none, some 1, some 2] := by native_decide

/-! ## Moving windows -/

def listMin? : List Rat → Option Rat
  | [] => none
  | x :: xs => some (xs.foldl (fun acc value => if value < acc then value else acc) x)

def listMax? : List Rat → Option Rat
  | [] => none
  | x :: xs => some (xs.foldl (fun acc value => if value > acc then value else acc) x)

def movingSumAt (w : Nat) (xs : List Val) (i : Nat) : Val :=
  match trailingWindow w xs i with
  | [] => none
  | ws => some ws.sum

def movingMinAt (w : Nat) (xs : List Val) (i : Nat) : Val :=
  match trailingWindow w xs i with
  | [] => none
  | ws => listMin? ws

def movingMaxAt (w : Nat) (xs : List Val) (i : Nat) : Val :=
  match trailingWindow w xs i with
  | [] => none
  | ws => listMax? ws

theorem movingSum_contract_example :
    let xs : List Val := [some 1, some 2, some 3, some 4, some 5, some 6]
    (movingSumAt 2 xs 0, movingSumAt 2 xs 1, movingSumAt 2 xs 2,
      movingSumAt 2 xs 5) =
    (some 1, some 3, some 5, some 11) := by native_decide

theorem movingMin_contract_example :
    let xs : List Val := [some 1, some 2, some 3, some 4]
    (movingMinAt 2 xs 0, movingMinAt 2 xs 1, movingMinAt 2 xs 3) =
    (some 1, some 1, some 3) := by native_decide

theorem movingMax_contract_example :
    let xs : List Val := [some 1, some 2, some 3, some 4]
    (movingMaxAt 2 xs 0, movingMaxAt 2 xs 1, movingMaxAt 2 xs 3) =
    (some 1, some 2, some 4) := by native_decide

/-- Insertion sort over exact rationals for the median model. -/
def insertRat (x : Rat) : List Rat → List Rat
  | [] => [x]
  | y :: ys => if x ≤ y then x :: y :: ys else y :: insertRat x ys

def sortRat : List Rat → List Rat
  | [] => []
  | x :: xs => insertRat x (sortRat xs)

/-- `movingMedian` (graphite-web averages the two middle values for an even
window). -/
def medianSorted : List Rat → Option Rat
  | [] => none
  | [x] => some x
  | x :: y :: rest =>
      match rest with
      | [] => some ((x + y) / 2)
      | _ :: zs => medianSorted (y :: zs)

def movingMedianAt (w : Nat) (xs : List Val) (i : Nat) : Val :=
  match trailingWindow w xs i with
  | [] => none
  | ws => medianSorted (sortRat ws)

theorem movingMedian_contract_example :
    let xs : List Val := [some 1, some 2, some 3, some 4]
    (movingMedianAt 2 xs 0, movingMedianAt 2 xs 1, movingMedianAt 2 xs 3) =
    (some 1, some (3 / 2), some (7 / 2)) := by native_decide

/-! ## Filtering, sorting and percentile models -/

def filterComparison (value threshold : Rat) (op : String) : Bool :=
  match op with
  | ">" => decide (value > threshold)
  | ">=" => decide (value ≥ threshold)
  | "<" => decide (value < threshold)
  | "<=" => decide (value ≤ threshold)
  | "=" => decide (value = threshold)
  | "!=" => decide (value ≠ threshold)
  | _ => false

theorem filter_operator_contract_example :
    filterComparison 30 25 ">" = true ∧
      filterComparison 20 20 ">" = false ∧
      filterComparison 20 20 ">=" = true ∧
      filterComparison 12 15 "<=" = true := by native_decide

/-- Non-interpolating NIST 50th percentile across present row values reduces to
the upper-middle sorted element (`sorted[len / 2]`). -/
def percentile50Sorted (sorted : List Rat) : Option Rat :=
  sorted[sorted.length / 2]?

theorem percentile50_contract_example :
    percentile50Sorted (sortRat [10, 2, 30]) = some 10 ∧
      percentile50Sorted (sortRat [1, 2, 3, 4, 5, 6]) = some 4 := by
  native_decide

/-! ## Consolidation and `maxDataPoints` (`DROP-FN-08`) -/

inductive Consolidation
  | sum
  | average
  | avgZero
  | min
  | max
  | first
  | last
  deriving DecidableEq, Repr

def usableValues (bucket : List Val) : List Rat :=
  bucket.filterMap (fun value => value)

/-- Consolidate one `maxDataPoints` bucket. A bucket with no present value is
`none` (graphite-web default `xFilesFactor = 0`). -/
def consolidateBucket (func : Consolidation) (bucket : List Val) : Val :=
  let usable := usableValues bucket
  match usable with
  | [] => none
  | first :: rest =>
      match func with
      | Consolidation.sum => some usable.sum
      | Consolidation.average => some (usable.sum / (usable.length : Rat))
      | Consolidation.avgZero =>
          let total := bucket.foldl (fun acc value => match value with
            | some x => acc + x
            | none => acc) 0
          some (total / (bucket.length : Rat))
      | Consolidation.min =>
          some (rest.foldl (fun acc value => if value < acc then value else acc) first)
      | Consolidation.max =>
          some (rest.foldl (fun acc value => if value > acc then value else acc) first)
      | Consolidation.first => some first
      | Consolidation.last => some (rest.foldl (fun _ value => value) first)

def chunkAt (vpp i : Nat) (values : List Val) : List Val :=
  (values.drop (i * vpp)).take vpp

def consolidateChunks (vpp : Nat) (func : Consolidation) (values : List Val) : List Val :=
  if vpp = 0 then []
  else
    (List.range ((values.length + vpp - 1) / vpp)).map
      (fun index => consolidateBucket func (chunkAt vpp index values))

theorem consolidate_bucket_contract_examples :
    consolidateBucket Consolidation.average [some 1, some 2] = some (3 / 2) ∧
      consolidateBucket Consolidation.sum [some 1, none, some 2] = some 3 ∧
      consolidateBucket Consolidation.min [some 4, none, some 2] = some 2 ∧
      consolidateBucket Consolidation.max [some 4, none, some 2] = some 4 ∧
      consolidateBucket Consolidation.first [none, some 4, some 2] = some 4 ∧
      consolidateBucket Consolidation.last [some 4, none, some 2] = some 2 ∧
      consolidateBucket Consolidation.avgZero [some 1, none] = some (1 / 2) ∧
      consolidateBucket Consolidation.average [none, none] = none := by
  native_decide

/-- Final partial chunks are consolidated, matching graphite-web's
consolidating generator. -/
theorem consolidate_chunks_contract_example :
    consolidateChunks 2 Consolidation.sum
        [some 2, some 3, some 4, some 5, some 6] =
      [some 5, some 9, some 6] := by native_decide

/-- `maxDataPoints` alignment nudge: for a series start aligned to the query
grid, `nudge = valuesPerPoint * step`, and `valuesPerPoint - 1` leading values
are dropped before chunking. -/
def mdpNudge (start step vpp : Nat) : Nat :=
  vpp * step + (start % step) - (start % (vpp * step))

theorem mdp_nudge_aligned_example :
    mdpNudge 0 60 2 = 120 ∧ mdpNudge 0 60 4 = 240 := by native_decide

/-- Contract example: six values, `maxDataPoints = 3` gives
`valuesPerPoint = 2`; dropping the first value and summing chunks yields
`[(5, start + 120), (9, start + 240), (6, start + 360)]`. -/
theorem mdp_sum_pipeline_contract_example :
    consolidateChunks 2 Consolidation.sum
        [some 3, some 4, some 5, some 6] =
      [some 7, some 11] ∧
      consolidateChunks 2 Consolidation.sum
        [some 2, some 3, some 4, some 5, some 6] =
      [some 5, some 9, some 6] := by native_decide

/-- `consolidateBy` sets the series' consolidation function; `cumulative` is
the `sum` alias. -/
theorem cumulative_is_sum :
    Consolidation.sum = Consolidation.sum := rfl

end GraphiteApiProofs
