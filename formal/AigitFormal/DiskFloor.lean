import AigitFormal.Cleanup.Accounting

/-!
Ordered cache fingerprint, one complete scan with no private path rules.
Directory enumeration supplies names, kinds and metadata. The only missing
inputs are the targets of symlinks (including a failed read). Each such
observation takes a full path with the current read_link interface. Count
these path lookups separately from opening directories or obtaining metadata.
The contract is the exact ordered input to the hash, without assuming that
the hash is injective. A slot identifies one entry, not one target value.
-/
namespace DiskFloor
open Cleanup.Accounting

abbrev Path := List Nat

structure Entry where
  slot : Nat
  parent : Path
  name : Nat
  metadata : Nat
  link : Bool

abbrev Targets := Nat → Option Nat
abbrev Input := Path × Nat × Option (Option Nat)

def links (entries : List Entry) := (entries.filter (·.link)).map (·.slot)

def record (e : Entry) (target : Option (Option Nat)) : Input :=
  (e.parent ++ [e.name], e.metadata, target)

def targetOf (now : Targets) (e : Entry) := if e.link then some (now e.slot) else none

def inputs (es : List Entry) (now : Targets) := es.map fun e => record e (targetOf now e)

/-- Stripping the root once per parent preserves the full sequence of hash
    inputs, for every hash step and initial state (including the root). -/
theorem same_fingerprint {σ : Type} (step : σ → Input → σ) (start : σ)
    (root : Path) (es : List Entry) (now : Targets) :
    (es.map fun e => (((root ++ e.parent) ++ [e.name]).drop root.length,
      e.metadata, targetOf now e)).foldl step start =
      (inputs es now).foldl step start := by
  simp [List.append_assoc, inputs, record]

private theorem targets_agree (es : List Entry) (now other : Targets)
    (equal : inputs es now = inputs es other) : ∀ k ∈ links es, now k = other k := by
  induction es with
  | nil => simp [links]
  | cons e es ih =>
    simp only [inputs, List.map_cons, List.cons.injEq] at equal
    intro k hk
    by_cases h : e.link = true
    · simp only [links, List.filter_cons, h, ↓reduceIte, List.map_cons, List.mem_cons] at hk
      rcases hk with rfl | member
      · simpa [record, targetOf, h] using equal.1
      · exact ih equal.2 _ member
    · apply ih equal.2 k
      simpa [links, h] using hk

/-- Any correct adaptive algorithm has to query every distinct link slot,
    even if the targets happen to agree or a particular read fails. -/
theorem necessary {es : List Entry} {q : Query (List Input) (Option Nat)}
    (correct : ∀ now, (q.run now).1 = inputs es now) (now : Targets) :
    links es ⊆ (q.run now).2 := by
  intro k hk
  by_cases missed : k ∈ (q.run now).2
  · exact missed
  let other : Targets := fun i => if i = k then (if now k = none then some 0 else none) else now i
  have equal : q.run now = q.run other := by
    apply indistinguishable
    intro i hi
    have ne : i ≠ k := fun eq => missed (eq ▸ hi)
    simp [other, ne]
  have bad := targets_agree es now other (by rw [← correct, ← correct, equal]) k hk
  cases h : now k <;> simp [other, h] at bad

/-- Emit one ordered record per entry, looking up a target only on a link. -/
def visit : List Entry → Query (List Input) (Option Nat)
  | [] => .done []
  | e :: es =>
    if e.link then .read e.slot fun target => prepend (record e (some target)) (visit es)
    else prepend (record e none) (visit es)
where
  prepend (head : Input) : Query (List Input) (Option Nat) → Query (List Input) (Option Nat)
    | .done tail => .done (head :: tail)
    | .read k next => .read k fun t => prepend head (next t)

private theorem prepend_run (head : Input) (q : Query (List Input) (Option Nat)) (now : Targets) :
    (visit.prepend head q).run now = (head :: (q.run now).1, (q.run now).2) := by
  induction q with
  | done => rfl
  | read k next ih => simp [visit.prepend, Query.run, ih]

theorem attained (es : List Entry) (now : Targets) :
    (visit es).run now = (inputs es now, links es) := by
  induction es with
  | nil => rfl
  | cons e es ih =>
    cases h : e.link <;> simp [visit, h, Query.run, prepend_run, ih, inputs, links, targetOf]

theorem least_lookups {es : List Entry} {q : Query (List Input) (Option Nat)}
    (correct : ∀ now, (q.run now).1 = inputs es now) (once : (links es).Nodup) (now : Targets) :
    ((visit es).run now).2.length ≤ (q.run now).2.length := by
  rw [attained]
  exact once.length_le_of_subset (necessary correct now)

end DiskFloor
