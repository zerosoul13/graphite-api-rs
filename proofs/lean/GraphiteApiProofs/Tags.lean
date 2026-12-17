import GraphiteApiProofs.Grid

/-!
# Tag canonicalization model (`DROP-TAG-01`, `DROP-TAG-02`)

Models `series::normalize_metric_name` in `crates/api/src/series.rs`:

- a tagged name is `base;k1=v1;k2=v2`
- keys in the canonical name are sorted lexicographically
- a repeated key keeps the last submitted value
- a segment without `key=value` form invalidates the record
- the JSON `tags` object contains `name` (the base) plus every canonical tag

The contract examples are checked by kernel/native reduction; the insertion
sort over `Nat` keys is proved sorted for all inputs as an abstract model of
lexicographic key order. The Rust unit and integration tests cross-check the
same properties on `String` keys and on stored ClickHouse rows.
-/

namespace GraphiteApiProofs

/-- Parse one `key=value` tag segment. -/
def parseSegment (segment : String) : Option (String × String) :=
  match segment.splitOn "=" with
  | [key, value] =>
      if key.isEmpty || value.isEmpty then none else some (key, value)
  | _ => none

theorem parse_segment_valid :
    parseSegment "host=web1" = some ("host", "web1") := by native_decide

theorem parse_segment_invalid_no_eq : parseSegment "broken" = none := by native_decide

theorem parse_segment_invalid_empty_key : parseSegment "=web1" = none := by native_decide

theorem parse_segment_invalid_empty_value : parseSegment "host=" = none := by native_decide

/-- Parse all tag segments after the base name; any malformed segment rejects
the whole record (`DROP-TAG-02`). -/
def parseTags : List String → Option (List (String × String))
  | [] => some []
  | segment :: rest =>
      match parseSegment segment with
      | none => none
      | some tag =>
          match parseTags rest with
          | none => none
          | some tags => some (tag :: tags)

theorem parse_tags_valid_web1 :
    parseTags (("host=web1;region=us").splitOn ";") =
      some [("host", "web1"), ("region", "us")] := by native_decide

theorem parse_tags_invalid_segment :
    parseTags (("host=web1;broken").splitOn ";") = none := by native_decide

/-- First-match lookup used by the rendered tag map. -/
def lookup (key : String) : List (String × String) → Option String
  | [] => none
  | (k, v) :: rest => if k = key then some v else lookup key rest

/-- Last-occurrence lookup: the value Graphite keeps for a repeated tag key. -/
def lastValue (key : String) : List (String × String) → Option String
  | [] => none
  | (k, v) :: rest =>
      match lastValue key rest with
      | some later => some later
      | none => if k = key then some v else none

/-- Keep the last occurrence of each key, preserving the order of those last
occurrences. -/
def dedupLast : List (String × String) → List (String × String)
  | [] => []
  | (k, v) :: rest =>
      let tail := dedupLast rest
      if tail.any (fun p => decide (p.1 = k)) then tail else (k, v) :: tail

/-- Contract `DROP-TAG-01` duplicate rule: repeated `host` keeps the last
value `web1`. -/
theorem duplicate_tag_last_wins_contract_example :
    lookup "host"
        (dedupLast [("region", "us"), ("host", "web2"), ("host", "web1")]) =
      some "web1" := by native_decide

/-- `lastValue` agrees with `dedupLast` on the contract example. -/
theorem last_value_contract_example :
    lastValue "host" [("region", "us"), ("host", "web2"), ("host", "web1")] =
      some "web1" := by native_decide

def insertTag (p : String × String) : List (String × String) → List (String × String)
  | [] => [p]
  | q :: rest =>
      if compare p.1 q.1 ≠ Ordering.gt then p :: q :: rest else q :: insertTag p rest

def sortTags : List (String × String) → List (String × String)
  | [] => []
  | p :: rest => insertTag p (sortTags rest)

def renderTags (base : String) (tags : List (String × String)) : String :=
  tags.foldl (fun acc (pair : String × String) => acc ++ ";" ++ pair.1 ++ "=" ++ pair.2) base

/-- Contract tag example (`DROP-TAG-01`, `docs/contract/functions.md` section 9):
keys sorted lexicographically, repeated `host` keeps the last value `web1`. -/
theorem canonical_tagged_name_contract_example :
    renderTags "gold.tagged.cpu"
        (sortTags
          (dedupLast
            [("region", "us"), ("host", "web2"), ("host", "web1")])) =
      "gold.tagged.cpu;host=web1;region=us" := by native_decide

def isSortedKeys : List (String × String) → Bool
  | [] => true
  | [_] => true
  | a :: b :: rest => (compare a.1 b.1 != Ordering.gt) && isSortedKeys (b :: rest)

theorem canonical_tagged_name_keys_sorted_contract_example :
    isSortedKeys
        (sortTags
          (dedupLast
            [("region", "us"), ("host", "web2"), ("host", "web1")])) = true := by
  native_decide

/-- JSON `tags` object: the implicit `name` tag plus the canonical tags. -/
def outputTags (base : String) (tags : List (String × String)) :
    List (String × String) :=
  ("name", base) :: tags

theorem output_tags_includes_name_and_tags :
    lookup "name"
        (outputTags "gold.tagged.cpu"
          (sortTags
            (dedupLast
              [("region", "us"), ("host", "web2"), ("host", "web1")]))) =
      some "gold.tagged.cpu" ∧
    lookup "host"
        (outputTags "gold.tagged.cpu"
          (sortTags
            (dedupLast
              [("region", "us"), ("host", "web2"), ("host", "web1")]))) =
      some "web1" ∧
    lookup "region"
        (outputTags "gold.tagged.cpu"
          (sortTags
            (dedupLast
              [("region", "us"), ("host", "web2"), ("host", "web1")]))) =
      some "us" := by native_decide

/-! ## Abstract sortedness proof over `Nat` keys -/

def insertNat (x : Nat) : List Nat → List Nat
  | [] => [x]
  | y :: rest => if x ≤ y then x :: y :: rest else y :: insertNat x rest

theorem insertNat_mem (x : Nat) (l : List Nat) (y : Nat)
    (hy : y ∈ insertNat x l) : y = x ∨ y ∈ l := by
  induction l with
  | nil =>
      simp [insertNat] at hy
      exact Or.inl hy
  | cons z rest ih =>
      by_cases hxz : x ≤ z
      · simp [insertNat, hxz] at hy
        rcases hy with rfl | rfl | hmem
        · exact Or.inl rfl
        · exact Or.inr (List.mem_cons_self)
        · exact Or.inr (List.mem_cons_of_mem z hmem)
      · simp [insertNat, hxz] at hy
        rcases hy with rfl | hmem
        · exact Or.inr (List.mem_cons_self)
        · rcases ih hmem with rfl | h
          · exact Or.inl rfl
          · exact Or.inr (List.mem_cons_of_mem z h)

theorem insertNat_pairwise (x : Nat) (l : List Nat) (hsorted : l.Pairwise (· ≤ ·)) :
    (insertNat x l).Pairwise (· ≤ ·) := by
  induction l with
  | nil => simp [insertNat]
  | cons y rest ih =>
      have hsorted_rest : rest.Pairwise (· ≤ ·) := (List.pairwise_cons.mp hsorted).2
      have hy_all : ∀ z ∈ rest, y ≤ z := (List.pairwise_cons.mp hsorted).1
      by_cases hxy : x ≤ y
      · show (if x ≤ y then x :: y :: rest else y :: insertNat x rest).Pairwise (· ≤ ·)
        rw [if_pos hxy]
        apply List.pairwise_cons.mpr
        refine ⟨?_, hsorted⟩
        intro z hz
        rcases List.mem_cons.mp hz with rfl | hz
        · exact hxy
        · exact Nat.le_trans hxy (hy_all z hz)
      · show (if x ≤ y then x :: y :: rest else y :: insertNat x rest).Pairwise (· ≤ ·)
        rw [if_neg hxy]
        have hyx : y ≤ x := Nat.le_of_not_ge hxy
        apply List.pairwise_cons.mpr
        refine ⟨?_, ih hsorted_rest⟩
        intro z hz
        rcases insertNat_mem x rest z hz with rfl | hzrest
        · exact hyx
        · exact hy_all z hzrest

/-- Insertion sort over `Nat` keys produces a sorted list. -/
theorem insertion_sort_nat_sorted (l : List Nat) :
    (l.foldr insertNat []).Pairwise (· ≤ ·) := by
  induction l with
  | nil => simp
  | cons x rest ih =>
      simp only [List.foldr_cons]
      exact insertNat_pairwise x (rest.foldr insertNat []) ih

end GraphiteApiProofs
