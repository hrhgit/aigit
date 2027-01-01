/-!
For a fixed baseline and finite menu of edits, minimize lost functionality.
Each bit selects one edit. Feasibility and loss are about the resulting
program, supplied independently of any policy for grouping edits.
-/
namespace Park.Impact

abbrev Plan := List Bool
abbrev Check := Plan → Bool

def plans : Nat → List Plan
  | 0 => [[]]
  | n + 1 =>
    let tail := plans n
    tail.map (false :: ·) ++ tail.map (true :: ·)

theorem covers (p : Plan) (n : Nat) : p ∈ plans n ↔ p.length = n := by
  induction n generalizing p with
  | zero => simp [plans]
  | succ n ih =>
    cases p with
    | nil => simp [plans]
    | cons b bs => cases b <;> simp [plans, ih]

structure Problem where
  edits : Nat
  works : Check
  loss : Plan → Nat

def Legal (q : Problem) (rule : Check) (p : Plan) : Prop :=
  p.length = q.edits ∧ q.works p = true ∧ rule p = true

def feasible (q : Problem) (rule : Check) :=
  (plans q.edits).filter fun p => q.works p && rule p

def best (q : Problem) (rule : Check) := (feasible q rule).minOn? q.loss

variable {q : Problem} {r s : Check} {p : Plan}

theorem feasible_iff : p ∈ feasible q r ↔ Legal q r p := by
  simp [feasible, covers, Legal]

theorem optimal (found : best q r = some p) :
    Legal q r p ∧ ∀ other, Legal q r other → q.loss p ≤ q.loss other := by
  unfold best at found
  refine ⟨feasible_iff.mp (List.minOn?_mem found), ?_⟩
  intro other legal
  rw [← List.minOn_eq_of_minOn?_eq_some found]
  exact List.apply_minOn_le_of_mem (feasible_iff.mpr legal)

theorem impossible : best q r = none ↔ ¬ ∃ x, Legal q r x := by
  constructor
  · rintro h ⟨x, legal⟩
    have ne := List.ne_nil_of_mem (feasible_iff.mpr legal)
    unfold best at h
    rw [List.minOn?_eq_some_minOn ne] at h
    contradiction
  · intro h
    cases e : best q r with
    | none => rfl
    | some x => exact False.elim (h ⟨x, (optimal e).1⟩)

/-- With identical functional requirements, allowing finer proposals can
    only help. This says nothing about the cost of finding or checking them. -/
theorem finer (relaxes : ∀ x, r x = true → s x = true) (legal : Legal q r p) :
    ∃ x, best q s = some x ∧ q.loss x ≤ q.loss p := by
  have valid : Legal q s p := ⟨legal.1, legal.2.1, relaxes p legal.2.2⟩
  cases e : best q s with
  | none => exact False.elim (impossible.mp e ⟨_, valid⟩)
  | some x => exact ⟨x, rfl, (optimal e).2 p valid⟩

def split : Check := fun _ => true

/-- Incomplete checks can bound the optimum without assuming that passing
    them proves correctness. A known working witness supplies the other end.
    Both bounds count the same features on the same set of editable parts. -/
theorem certified_gap {necessary : Check} {lower witness : Plan}
    (sound : ∀ x, Legal q split x → necessary x = true)
    (tested : best { q with works := necessary } split = some lower)
    (safe : Legal q split witness) :
    ∃ opt, best q split = some opt ∧ q.loss lower ≤ q.loss opt ∧
      q.loss opt ≤ q.loss witness ∧
      q.loss witness - q.loss opt ≤ q.loss witness - q.loss lower := by
  obtain ⟨opt, found, upper⟩ := finer (s := split) (fun _ h => h) safe
  have valid := (optimal found).1
  have lo : q.loss lower ≤ q.loss opt :=
    (optimal tested).2 opt ⟨valid.1, sound opt valid, rfl⟩
  exact ⟨opt, found, lo, upper, Nat.sub_le_sub_left lo _⟩

/-- The remaining gap is zero exactly when the grouping admits at least
    one unrestricted optimum. Ties between different plans are allowed. -/
theorem matches_iff {x y : Plan} (free : best q split = some x) (fixed : best q r = some y) :
    q.loss y = q.loss x ↔ ∃ z, Legal q r z ∧ q.loss z = q.loss x := by
  constructor
  · exact fun h => ⟨y, (optimal fixed).1, h⟩
  · rintro ⟨z, legal, tie⟩
    have hy := (optimal fixed).1
    exact Nat.le_antisymm (Nat.le_trans ((optimal fixed).2 z legal) (Nat.le_of_eq tie))
      ((optimal free).2 y ⟨hy.1, hy.2.1, rfl⟩)

/-! Special case: only unconditional prerequisites, including cycles.
    Start with edits that cannot be used. Follow the dependency arrows.
    This lower bound still applies with extra constraints, but is attained
    only if the resulting program also satisfies those constraints. -/
section Prerequisites
variable {α : Type} (blocked : α → Prop) (needs : α → α → Prop)

inductive Forced : α → Prop where
  | seed {a} : blocked a → Forced a
  | step {a b} : needs a b → Forced b → Forced a

def Closed (off : α → Prop) : Prop :=
  (∀ a, blocked a → off a) ∧ (∀ a b, needs a b → off b → off a)

theorem forced_least : Closed blocked needs (Forced blocked needs) ∧
    ∀ off, Closed blocked needs off → ∀ a, Forced blocked needs a → off a := by
  refine ⟨⟨fun _ => .seed, fun _ _ => .step⟩, ?_⟩
  intro off valid a path
  induction path with
  | seed h => exact valid.1 _ h
  | step edge _ ih => exact valid.2 _ _ edge ih

theorem forced_optimal (works : (α → Prop) → Prop) (loss : (α → Prop) → Nat)
    (required : ∀ off, works off → Closed blocked needs off)
    (mono : ∀ a b, (∀ i, a i → b i) → loss a ≤ loss b)
    (valid : works (Forced blocked needs)) :
    works (Forced blocked needs) ∧ ∀ off, works off → loss (Forced blocked needs) ≤ loss off :=
  ⟨valid, fun off h => mono _ _ ((forced_least blocked needs).2 off (required off h))⟩
end Prerequisites

/-! Replay of fd1d412f7. Three edits: Go hit counter, timing sender
    (same file), timing receiver. A blocked edit stays at its old version.
    Diagnostics must round-trip. Each missing optional capability costs one.
    The measured truth table is checked separately by minimum_impact.py. -/
namespace Replay

def trial (go sender receiver : Bool) : Problem where
  edits := 3
  works
    | [g, s, r] => !(go && g || sender && s || receiver && r) && s == r
    | _ => false
  loss
    | [g, s, r] => (!g).toNat + (!(s && r)).toNat
    | _ => 0

def whole : Check
  | [g, s, r] => g == s && s == r
  | _ => false

def file : Check
  | [g, s, _] => g == s
  | _ => false

def paired : Check
  | [_, s, r] => s == r
  | _ => false

def score (q : Problem) (r : Check) := (best q r).map q.loss

theorem exact_cost (g s r : Bool) :
    let q := trial g s r
    let unavoidable := g.toNat + (s || r).toNat
    score q split = some unavoidable ∧ score q paired = some unavoidable ∧
    score q whole = some (if g || s || r then 2 else 0) ∧ score q file = score q whole := by
  cases g <;> cases s <;> cases r <;> decide

/-- Give the independent feature arbitrary weight. No fixed additive
    gap for whole landings, even with only one conflict. -/
theorem arbitrary_gap (weight : Nat) :
    let q := { trial false true false with
      loss := fun p => if p.head? == some true then 1 else weight + 1 }
    score q split = some 1 ∧ score q whole = some (weight + 1) := by
  cases weight <;> simp [score, best, feasible, plans, trial, split, whole, List.minOn?,
    List.foldl, minOn]

end Replay

end Park.Impact
