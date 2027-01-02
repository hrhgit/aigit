import AigitFormal.Cleanup.Accounting

/-!
Crosscheck status. One step is a first-parent commit followed by its ordered side
records. The history limit counts steps, never individual side records. Assume a
verified join to the cached first-parent tip and unchanged notes for reused rows.

After locating the prefix, each observation reveals one previously unknown
record. The order and identifiers are free, as is the certified suffix. A bit
models whether the record lands a particular change after its first warning.
There is no independent index for this fact. Count records, not Git processes,
bytes, traversal inside Git, or elapsed time. One command may return many rows.
-/
namespace CrosscheckFloor

open Cleanup.Accounting (Query indistinguishable)

/-- Keep the old steps with their side groups intact, even when a new step
    displaces a merge at the edge of the window. -/
theorem ordered_window {α : Type} (limit : Nat) (new old : List (List α)) :
    ((new.take limit) ++ (old.take limit).take (limit - new.length)).flatten =
      ((new ++ old).take limit).flatten := by
  rw [List.take_append, List.take_take, Nat.min_eq_left (Nat.sub_le _ _)]

variable {α β : Type}

/-- Return the report for new records followed by the retained cached rows. -/
def prepend (report : List β → α) (suffix : List β) : List Nat → Query α β
  | [] => .done (report suffix)
  | k :: rest => .read k fun row => prepend (fun xs => report (row :: xs)) suffix rest

theorem attained (report : List β → α) (suffix : List β) (keys : List Nat) (world : Nat → β) :
    (prepend report suffix keys).run world = (report (keys.map world ++ suffix), keys) := by
  induction keys generalizing report with
  | nil => simp [prepend, Query.run]
  | cons k rest ih => simp [prepend, Query.run, ih]

theorem unchanged (report : List β → α) (suffix : List β) (world : Nat → β) :
    (prepend report suffix []).run world = (report suffix, []) := rfl

/-- A strategy may choose later observations from earlier answers. Every unseen
    row which alone could change this answer is still necessary on this input. -/
theorem required (report : List β → α) (suffix : List β) (keys : List Nat)
    (world : Nat → β) (q : Query α β)
    (correct : ∀ w, (q.run w).1 = report (keys.map w ++ suffix))
    (sensitive : ∀ k ∈ keys, ∃ other : Nat → β,
      (∀ i, i ≠ k → world i = other i) ∧
      report (keys.map world ++ suffix) ≠ report (keys.map other ++ suffix)) :
    keys ⊆ (q.run world).2 := by
  intro k member
  by_cases read : k ∈ (q.run world).2
  · exact read
  obtain ⟨other, agree, different⟩ := sensitive k member
  have same : q.run world = q.run other := by
    apply indistinguishable
    intro i hi
    exact agree i fun eq => read (eq ▸ hi)
  exact False.elim (different (by rw [← correct world, ← correct other, same]))

/-- Even answering just whether one warning's change landed needs every new
    row in the worst case. No matching row has yet been found in the suffix. -/
def landed (rows : List Bool) : Bool := decide (true ∈ rows)

theorem least (keys : List Nat) (once : keys.Nodup) (suffix : List Bool)
    (unmatched : true ∉ suffix) (q : Query Bool Bool)
    (correct : ∀ w, (q.run w).1 = landed (keys.map w ++ suffix)) :
    let noneYet := fun _ : Nat => false
    ((prepend landed suffix keys).run noneYet).2.length ≤ (q.run noneYet).2.length := by
  intro noneYet
  rw [attained]
  apply once.length_le_of_subset
  apply required landed suffix keys noneYet q correct
  intro k member
  refine ⟨fun i => decide (i = k), ?_, ?_⟩
  · intro i ne
    simp [noneYet, ne]
  · simp [landed, noneYet, unmatched, member]

end CrosscheckFloor
