import AigitFormal.Multi.Recheck

/-!
One quiet recheck of a durable wait after a reconciled empty snapshot.
In a valid Git files store a loose name shadows its unique packed row.
A bool records a difference from the baseline. A late sync is independent
of either ref, and Git can move the ref without touching the journal.
One center snapshot checks both the watermark and the recorded main:
another reader can record a transient loose shadow, even before sync.
Count fresh source observations, not instructions, syscalls or CPU time.
The deadline model uses atomic checks and allows lost notifications.
-/
namespace EventWait

inductive Source where
  | loose | packed | center
  deriving DecidableEq

structure World where
  loose : Option Bool
  packed : Bool
  durable : Bool
  recorded : Bool

def changed (w : World) := w.loose.getD w.packed || (w.durable || w.recorded)

theorem temporary_shadow :
    let before : World := ⟨none, false, false, false⟩
    let after := {before with recorded := true}
    before.loose = after.loose ∧ before.packed = after.packed ∧
      before.durable = after.durable ∧ changed before ≠ changed after := by decide

def read (w : World) : Source → Option Bool
  | .loose => w.loose
  | .packed => some w.packed
  | .center => some (w.durable || w.recorded)

/-- A next observation can depend on all previous answers. -/
inductive Plan where
  | done (wake : Bool)
  | ask (s : Source) (next : Option Bool → Plan)

def run (w : World) : Plan → List Source × Bool
  | .done b => ([], b)
  | .ask s next =>
    let result := run w (next (read w s))
    (s :: result.1, result.2)

def Correct (p : Plan) := ∀ w, (run w p).2 = changed w

theorem same (p : Plan) (w v : World)
    (agree : ∀ s ∈ (run w p).1, read w s = read v s) : run w p = run v p := by
  induction p with
  | done => rfl
  | ask s next ih =>
    have h := agree s (by simp [run])
    simp only [run, ← h]
    rw [ih (read w s) (fun a ha => agree a (by simp [run, ha]))]

private theorem necessary {p : Plan} (good : Correct p) (w v : World) (s : Source)
    (diff : changed w ≠ changed v) (other : ∀ a, a ≠ s → read w a = read v a) :
    s ∈ (run w p).1 := by
  apply Decidable.byContradiction
  intro missing
  apply diff
  rw [← good w, ← good v, same p w v (fun a ha => other a (by rintro rfl; contradiction))]

def required (w : World) : List Source :=
  if w.loose.isSome then [.loose, .center] else [.loose, .packed, .center]

theorem lower (p : Plan) (good : Correct p) (w : World) (idle : changed w = false) :
    (required w).length ≤ (run w p).1.length := by
  have l := necessary good w {w with loose := some true} .loose
    (by rw [idle]; simp [changed]) (by intro a ne; cases a <;> simp_all [read])
  have d := necessary good w {w with durable := true} .center
    (by rw [idle]; simp [changed]) (by intro a ne; cases a <;> simp_all [read])
  have unique : (required w).Nodup := by unfold required; split <;> decide
  apply unique.length_le_of_subset
  cases h : w.loose with
  | some => simp [required, h, List.cons_subset, l, d]
  | none =>
    have k := necessary good w {w with packed := true} .packed
      (by rw [idle]; simp [changed, h]) (by intro a ne; cases a <;> simp_all [read])
    simp [required, h, List.cons_subset, l, k, d]

def probe : Plan := .ask .loose fun
  | some moved => .ask .center fun d => .done (moved || d.getD true)
  | none => .ask .packed fun k => .ask .center fun d => .done (k.getD true || d.getD true)

theorem exact_reads (w : World) : run w probe = (required w, changed w) := by
  cases h : w.loose <;> simp [probe, run, read, h, required, changed]

theorem optimal (w : World) (idle : changed w = false) :
    Correct probe ∧ ∀ p, Correct p → (run w probe).1.length ≤ (run w p).1.length := by
  refine ⟨fun v => by rw [exact_reads], ?_⟩
  intro p good
  rw [exact_reads]
  exact lower p good w idle

/-- A remembered offset suffices only if the complete current row still
    has the requested name and value. Other offsets can move. -/
theorem row_witness (row : Nat → Option (String × String)) (name value : String)
    (unique : ∀ i j a b, row i = some (name, a) → row j = some (name, b) → i = j)
    (offset : Nat) (hit : row offset = some (name, value)) :
    ∀ i v, row i = some (name, v) → v = value := by
  intro i v found
  have eq := unique i offset v value found hit
  subst i
  simp [hit] at found
  exact found.symm

/-- An empty on-disk reply may be clamped below the requested cursor. Compare
    the fresh watermark to the *returned* cursor. Monotonicity then implies
    that even the clamp has not changed, for every event filter. -/
theorem reuse_empty (lastNext prior fresh : Nat) (clamped : lastNext ≤ prior)
    (mono : prior ≤ fresh) (hit : fresh = lastNext) :
    prior = fresh ∧ ¬ ∃ seq, lastNext < seq ∧ seq ≤ fresh := by omega

theorem requested_cursor_is_insufficient :
    ∃ requested prior fresh : Nat, prior ≤ fresh ∧ fresh = requested ∧
      min requested prior ≠ min requested fresh := by
  exact ⟨2, 0, 2, by decide⟩

open Multi.Recheck in
/-- Combine the minimum per-check cost on a fixed quiet layout with the
    adaptive timing lower bound. Hints can force earlier observations. -/
theorem timed (w : World) (idle : changed w = false) (d : Nat) (pos : 0 < d)
    (hint : Nat → Bool) (n : Nat) (p : Plan) (ok : Correct p)
    (sched : Policy) (safe : Reliable sched d) (prompt : Responds sched hint) :
    let wait := policy d hint
    Reliable wait d ∧ Responds wait hint ∧
    reads wait n * (run w probe).1.length ≤ reads sched n * (run w p).1.length := by
  obtain ⟨yes, reacts, least⟩ := with_hints d pos hint
  exact ⟨yes, reacts, Nat.mul_le_mul (least sched safe prompt n) ((optimal w idle).2 p ok)⟩

end EventWait
