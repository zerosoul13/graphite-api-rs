/-!
# Render grid and window model

Models the Graphite-web `(from, until]` query grid implemented in
`crates/api/src/series.rs` (`align_window`, `grid_from_points`) and the JSON
`datapoints` ordering in `crates/api/src/http.rs`. The aligned grid always
starts at the first step-aligned slot strictly after `from`; leading and
missing steps are emitted as `none` (`null`), and an existing series over an
empty-data window renders the full aligned grid rather than an empty list.

Timestamps in these theorems are `Nat` values on an already step-aligned grid;
the delta between the query bound and the first emitted timestamp is the
alignment arithmetic covered by the unit tests in `series.rs`.
-/

namespace GraphiteApiProofs

/-- Graphite-web window membership (`DROP-API-02`): the lower bound is
exclusive and the upper bound is inclusive. -/
def inWindow (lo upper ts : Int) : Prop := lo < ts ∧ ts ≤ upper

/-- A sample located exactly at the lower bound is excluded. -/
theorem from_excluded (lo upper : Int) : ¬ inWindow lo upper lo := by
  intro h
  exact Int.lt_irrefl lo h.1

/-- A sample located at the upper bound is included when the window is non-empty. -/
theorem until_included (lo upper : Int) (h : lo < upper) :
    inWindow lo upper upper := ⟨h, Int.le_refl upper⟩

theorem point_at_or_before_from_excluded (lo upper ts : Int) (h : ts ≤ lo) :
    ¬ inWindow lo upper ts := by
  intro w
  exact Int.not_lt.mpr h w.1

theorem point_after_until_excluded (lo upper ts : Int) (h : ts > upper) :
    ¬ inWindow lo upper ts := by
  intro w
  exact Int.not_le.mpr h w.2

/-- Timestamps emitted by a rendered series. `first` is the first step-aligned
slot strictly after `from` (not the first stored sample); `m` is the number of
steps from `first` through the upper bound. Leading steps are emitted as
`none` (`null`). -/
def gridTimestamps (first step : Nat) : Nat → List Nat
  | 0 => [first]
  | m + 1 => first :: gridTimestamps (first + step) step m

theorem grid_length (first step m : Nat) :
    (gridTimestamps first step m).length = m + 1 := by
  induction m generalizing first with
  | zero => rfl
  | succ m ih => simp [gridTimestamps, ih]

/-- The grid begins at the first aligned slot after `from`; leading steps are
retained as nulls rather than omitted. -/
theorem grid_head (first step m : Nat) :
    (gridTimestamps first step m).head? = some first := by
  cases m <;> rfl

theorem add_step_eq (first step k : Nat) :
    first + step + k * step = first + (k + 1) * step := by
  rw [Nat.succ_mul]
  omega

/-- Grid timestamps are exactly `first + k * step` for `k ≤ m`. -/
theorem grid_get (first step m k : Nat) (hk : k < m + 1) :
    (gridTimestamps first step m)[k]? = some (first + k * step) := by
  induction m generalizing first k with
  | zero =>
      have hk0 : k = 0 := Nat.lt_one_iff.mp hk
      subst hk0
      simp [gridTimestamps]
  | succ m ih =>
      cases k with
      | zero => simp [gridTimestamps]
      | succ k =>
          have hk' : k < m + 1 := Nat.lt_of_succ_lt_succ hk
          simp [gridTimestamps, ih (first + step) k hk', add_step_eq]

/-- The aligned grid is never empty for a valid window, even when no samples
are stored (empty-data window). -/
theorem grid_nonempty (first step m : Nat) :
    (gridTimestamps first step m).isEmpty = false := by
  cases m <;> simp [gridTimestamps]

/-- The grid continues through `first + m * step` (`DROP-API-02`). -/
theorem grid_last_mem (first step m : Nat) :
    first + m * step ∈ gridTimestamps first step m := by
  induction m generalizing first with
  | zero => simp [gridTimestamps]
  | succ m ih =>
      have hmem := ih (first + step)
      have heq : (first + step) + m * step = first + (m + 1) * step :=
        add_step_eq first step m
      rw [heq] at hmem
      simp [gridTimestamps]
      exact Or.inr hmem

theorem grid_mem_lower (first step m t : Nat)
    (ht : t ∈ gridTimestamps first step m) : first ≤ t := by
  induction m generalizing first with
  | zero =>
      simp [gridTimestamps] at ht
      omega
  | succ m ih =>
      simp [gridTimestamps] at ht
      rcases ht with rfl | ht
      · omega
      · have := ih (first + step) ht
        omega

theorem grid_mem_upper (first step m t : Nat)
    (ht : t ∈ gridTimestamps first step m) : t ≤ first + m * step := by
  induction m generalizing first with
  | zero =>
      simp [gridTimestamps] at ht
      omega
  | succ m ih =>
      simp [gridTimestamps] at ht
      rcases ht with rfl | ht
      · omega
      · have := ih (first + step) ht
        have h1 : (first + step) + m * step = first + (m + 1) * step :=
          add_step_eq first step m
        omega

/-- JSON `datapoints` timestamps are strictly increasing for a positive step. -/
theorem grid_strictMono (first step m : Nat) (hstep : step > 0) :
    (gridTimestamps first step m).Pairwise (· < ·) := by
  induction m generalizing first with
  | zero => simp [gridTimestamps]
  | succ m ih =>
      simp [gridTimestamps]
      constructor
      · intro b hb
        have hlow := grid_mem_lower (first + step) step m b hb
        omega
      · exact ih (first + step)

/-- Project stored samples onto the grid, padding missing steps with `none`. -/
def renderValuesOf (lookup : Nat → Option Rat) (first step m : Nat) :
    List (Option Rat) :=
  (gridTimestamps first step m).map lookup

theorem renderValuesOf_length (lookup : Nat → Option Rat) (first step m : Nat) :
    (renderValuesOf lookup first step m).length = m + 1 := by
  simp [renderValuesOf, grid_length]

/-- The value emitted for grid index `k` is the sample at
`first + k * step`, or `none` (rendered as JSON `null`) when absent. -/
theorem renderValuesOf_get (lookup : Nat → Option Rat) (first step m k : Nat)
    (hk : k < m + 1) :
    (renderValuesOf lookup first step m)[k]? =
      some (lookup (first + k * step)) := by
  unfold renderValuesOf
  rw [List.getElem?_map, grid_get first step m k hk]
  rfl

/-- Grid emitted for an existing series over a window with no stored samples:
the same aligned timestamps, each paired with `none` (`null`). -/
def emptyDataGrid (first step m : Nat) : List (Nat × Option Rat) :=
  (gridTimestamps first step m).map (fun ts => (ts, none))

theorem empty_data_window_renders_aligned_nulls (first step m : Nat) :
    (emptyDataGrid first step m).length = m + 1 ∧
      (emptyDataGrid first step m).map Prod.fst = gridTimestamps first step m := by
  constructor
  · simp [emptyDataGrid, grid_length]
  · simp [emptyDataGrid, List.map_map, Function.comp_def]

end GraphiteApiProofs
