import AigitFormal.Cleanup.Accounting

/-!
A directory lists ordered entries, including failed reads (none). Each path
is represented by an identifier. An entry with no file name is a directory.
A successful rule check is a predicate on relative file names. The state
transition can be order-sensitive, e.g. computing a tree fingerprint.
All observations here belong to one snapshot, never to a later recheck.
-/
namespace Cleanup.Ordered
open Cleanup.Accounting

inductive Protection where
  | hit (name : Nat)
  | incomplete
  | clear
  deriving DecidableEq

variable {α σ : Type} (name : α → Option Nat) (matchesFile : Nat → Bool)

abbrev Row (α : Type) := List (Option α)

def protect (files : List Nat) (complete : Bool) : Protection :=
  match files.find? matchesFile with
  | some path => .hit path
  | none => if complete then .clear else .incomplete

def separate (entries : Row α) : Protection :=
  protect matchesFile (entries.filterMap (·.bind name)) (entries.all Option.isSome)

structure Seen where
  reversed : List Nat := []
  complete : Bool := true

variable (step : σ → Option α → σ)

def record (acc : σ × Seen) (entry : Option α) : σ × Seen :=
  let files := match entry.bind name with
    | none => acc.2.reversed
    | some path => path :: acc.2.reversed
  (step acc.1 entry, ⟨files, acc.2.complete && entry.isSome⟩)

private theorem collected (entries : Row α) (acc : σ × Seen) :
    entries.foldl (record name step) acc =
      (entries.foldl step acc.1,
       ⟨(entries.filterMap (·.bind name)).reverse ++ acc.2.reversed,
        acc.2.complete && entries.all Option.isSome⟩) := by
  induction entries generalizing acc with
  | nil => simp
  | cons e es ih =>
    rw [List.foldl_cons, ih]
    cases h : e.bind name <;> simp [record, h, Bool.and_assoc]

def visit (acc : σ × Seen) : List Nat → Query (σ × Protection) (Row α)
  | [] => .done (acc.1, protect matchesFile acc.2.reversed.reverse acc.2.complete)
  | k :: ks => .read k fun row => visit (row.foldl (record name step) acc) ks

variable (order : List Nat) (tree : Nat → Row α)

private theorem walk (acc : σ × Seen) :
    (visit name matchesFile step acc order).run tree =
      let final := (order.map tree).flatten.foldl (record name step) acc
      ((final.1, protect matchesFile final.2.reversed.reverse final.2.complete), order) := by
  induction order generalizing acc with
  | nil => rfl
  | cons k ks ih => simp [visit, Query.run, ih]

/-- One read per directory preserves both the arbitrary ordered computation
    and the first matching path, including the priority of hits over read errors. -/
theorem once (initial : σ) :
    (visit name matchesFile step (initial, {}) order).run tree =
      let entries := (order.map tree).flatten
      ((entries.foldl step initial, separate name matchesFile entries), order) := by
  simp [walk, collected, separate]

/-- Each directory may independently contain a matching file. Even for
    protection alone, a correct all-clear must have observed every directory. -/
theorem clear_requires_all (possible : ∃ e n, name e = some n ∧ matchesFile n = true)
    {q : Query Protection (Row α)}
    (correct : ∀ t, (q.run t).1 = separate name matchesFile (order.map t).flatten)
    (clear : (q.run tree).1 = .clear) : order ⊆ (q.run tree).2 := by
  intro k hk
  by_cases seen : k ∈ (q.run tree).2
  · exact seen
  obtain ⟨e, n, file, hit⟩ := possible
  let other := fun i => if i = k then [some e] else tree i
  have same : q.run tree = q.run other := by
    apply indistinguishable
    intro i hi
    have ne : i ≠ k := fun eq => seen (eq ▸ hi)
    simp [other, ne]
  have present : some e ∈ (order.map other).flatten := by
    exact List.mem_flatten.mpr ⟨other k, List.mem_map.mpr ⟨k, hk, rfl⟩, by simp [other]⟩
  have member : n ∈ (order.map other).flatten.filterMap (·.bind name) :=
    List.mem_filterMap.mpr ⟨some e, present, file⟩
  rw [same, correct] at clear
  unfold separate protect at clear
  split at clear
  · contradiction
  · rename_i missed
    exact False.elim (List.find?_eq_none.mp missed n member hit)

/-- Sorting by a different key or dropping a failed read changes the report. -/
theorem order_matters :
    let check := separate (α := Nat) some (fun n => decide (n > 0))
    check [some 2, some 1] ≠ check [some 1, some 2] ∧
    check [some 0, none] ≠ check [some 0] ∧
    check [none, some 1] = .hit 1 := by
  decide

end Cleanup.Ordered
