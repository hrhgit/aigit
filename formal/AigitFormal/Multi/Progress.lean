import AigitFormal.Multi.Schedule
import AigitFormal.Multi.Wake

/-!
Compose the finite, concurrent sender schedule and one arbitrarily delayed
receiver. Each publication adds one immutable batch to the shared history.
Receiving a prefix means the corresponding objects and their order have
been verified. No fairness is assumed while disconnected.
-/
namespace Multi.Progress
open Exchange
open Exchange.Schedule

/-- A failed check, crash, stale parent, or duplicate can stutter.
    A successful push appends its own immutable batch. -/
theorem extends_line (work : List Batch) (s : State) (a : Action) :
    (step work s a).line = s.line ∨
      ∃ b ∈ work, a = .send b ∧ (step work s a).line = s.line ++ [b] := by
  cases a with
  | send b =>
    cases seen : s.seen b.id with
    | none => exact .inl (by simp [step, seen])
    | some n =>
      by_cases mem : b ∈ work
      · simp only [step, seen, ite_eq_left mem, push, append]
        split <;> try split
        all_goals first | exact .inl rfl | exact .inr ⟨b, mem, rfl, rfl⟩
      · exact .inl (by simp [step, seen, mem])
  | _ => exact .inl rfl

variable (work : List Batch) (plan : Nat → Action) (initial : History)
  (init : Wake.State) (signals : Nat → Wake.Action)

def line (n : Nat) := (run work plan initial n).line

theorem retained {i j : Nat} (le : i ≤ j) :
    ∃ suffix, line work plan initial j = line work plan initial i ++ suffix := by
  induction le with
  | refl => exact ⟨[], by simp⟩
  | @step j _ ih =>
    obtain ⟨tail, eq⟩ := ih
    rcases extends_line work (run work plan initial j) (plan j) with same | ⟨b, _, _, new⟩
    · exact ⟨tail, same.trans eq⟩
    · exact ⟨tail ++ [b], new.trans (by rw [← List.append_assoc, ← eq]; rfl)⟩

def Coupled : Prop :=
  init.revision = initial.length ∧
    ∀ k, signals k = .publish ↔ line work plan initial (k+1) ≠ line work plan initial k

theorem revision (source : Coupled work plan initial init signals) (n : Nat) :
    (Wake.trace init signals n).revision = (line work plan initial n).length := by
  induction n with
  | zero => exact source.1
  | succ k ih =>
    rw [Wake.trace]
    rcases extends_line work (run work plan initial k) (plan k) with same | ⟨b, _, _, new⟩
    · change line work plan initial (k+1) = line work plan initial k at same
      have no : signals k ≠ .publish := fun h => (source.2 k).mp h same
      rw [same]
      cases act : signals k <;> simp_all [Wake.step, Wake.serve] <;> grind
    · change line work plan initial (k+1) = line work plan initial k ++ [b] at new
      have yes : signals k = .publish := (source.2 k).mpr (by
        intro no
        have eq := congrArg List.length (no.symm.trans new)
        simp at eq)
      simp [new, yes, Wake.step, ih]

def applied (n : Nat) :=
  (line work plan initial n).take (Wake.trace init signals n).applied

theorem preserves_prefix (source : Coupled work plan initial init signals) (valid : Wake.Valid init)
    {i j : Nat} (le : i ≤ j) :
    let before := applied work plan initial init signals i
    let after := applied work plan initial init signals j
    after.take before.length = before := by
  have bound := Wake.trace_valid init signals valid i
  have enough := Nat.le_trans bound.1 bound.2.1
  rw [revision work plan initial init signals source] at enough
  obtain ⟨tail, eq⟩ := retained work plan initial le
  simp only [applied, List.length_take_of_le enough, List.take_take,
    Nat.min_eq_left (Wake.monotone init signals valid le).2, eq]
  exact List.take_append_of_le_length enough

/-- In addition to the sender schedule, require registration and read/apply
    opportunities only on demand. This proves actual delivery of the final
    shared history in the model, not just that a hypothetical pull would work. -/
theorem catches_up (retry : WhilePending work plan initial)
    (source : Coupled work plan initial init signals) (valid : Wake.Valid init)
    (start : Nat) (fair : Wake.FairFrom init signals start) :
    ∃ final : History, ∃ n, ∀ k ≥ n,
      line work plan initial k = final ∧ applied work plan initial init signals k = final ∧
      ∀ own : History, (∀ b ∈ own, b ∈ initial ∨ b ∈ work) → follow final own = final := by
  obtain ⟨t, stable⟩ := converges_pending work plan initial retry
  obtain ⟨n, tn, after⟩ := Wake.catches_every_revision init signals valid start fair t
  refine ⟨line work plan initial t, n, fun k kn => ?_⟩
  obtain ⟨same, caught⟩ := stable k (Nat.le_trans tn kn)
  change line work plan initial k = line work plan initial t at same
  refine ⟨same, ?_, (stable t (Nat.le_refl t)).2⟩
  have enough := after k kn
  rw [revision work plan initial init signals source] at enough
  rw [applied, same, List.take_of_length_le enough]

/-- While isolated, the very same local observation is compatible with
    two different remote tips. Even a correct local landing cannot certify
    the remote tip or immediate agreement. -/
theorem offline {S : Type} (observation : S) (report : S → History)
    (base : History) (remote : Batch) :
    ¬ (report observation = base ∧ report observation = base ++ [remote]) := by
  rintro ⟨unchanged, moved⟩
  have eq := congrArg List.length (unchanged.symm.trans moved)
  simp at eq

/-- IDs must name immutable batches. Otherwise presence of an ID alone
    cannot certify that the receiver retained the intended content. -/
def Fixed (xs : History) : Prop :=
  ∀ a ∈ xs, ∀ b ∈ xs, a.id = b.id → a = b

private theorem push_unique (h : History) (n : Nat) (b : Batch)
    (nd : (h.map Batch.id).Nodup) : ((push h n b).map Batch.id).Nodup := by
  unfold push append
  split
  · split
    · exact nd
    · rename_i fresh
      have absent : b.id ∉ h.map Batch.id := by simpa [List.mem_map] using fresh
      rw [List.map_append, List.nodup_append]
      refine ⟨nd, by simp, ?_⟩
      intro x hx y hy eq
      simp only [List.map_singleton, List.mem_singleton] at hy
      exact absent ((eq.trans hy) ▸ hx)
  · exact nd

theorem origin (unique : (initial.map Batch.id).Nodup) (n : Nat) :
    let h := line work plan initial n
    h ⊆ initial ++ work ∧ (h.map Batch.id).Nodup := by
  induction n with
  | zero => exact ⟨fun _ h => List.mem_append_left work h, unique⟩
  | succ n ih =>
    obtain ⟨sub, nd⟩ := ih
    let s := run work plan initial n
    change (s.line.map Batch.id).Nodup at nd
    change (step work s (plan n)).line ⊆ _ ∧ _
    constructor
    · rcases extends_line work s (plan n) with same | ⟨b, mem, _, new⟩
      · rw [same]
        exact sub
      · rw [new]
        intro x hx
        rcases List.mem_append.mp hx with old | last
        · exact sub old
        · rw [List.mem_singleton.mp last]
          exact List.mem_append_right _ mem
    · change ((step work s (plan n)).line.map Batch.id).Nodup
      cases plan n with
      | send b =>
        cases obs : s.seen b.id with
        | none => simpa only [step, obs] using nd
        | some m =>
          by_cases mem : b ∈ work
          · simpa only [step, obs, ite_eq_left mem] using push_unique s.line m b nd
          · simpa only [step, obs, ite_eq_right mem] using nd
      | _ => exact nd

structure Replica where
  init : Wake.State
  signals : Nat → Wake.Action

def Connected (r : Replica) : Prop :=
  Coupled work plan initial r.init r.signals ∧ Wake.Valid r.init ∧
    ∃ t, Wake.FairFrom r.init r.signals t

/-- All receivers in any finite deployment reach the same ordered history.
    It contains all and only the actual batches, with each ID exactly once.
    Copying an old ID with different contents violates the Fixed premise. -/
theorem replicas (retry : WhilePending work plan initial)
    (unique : (initial.map Batch.id).Nodup) (fixed : Fixed (initial ++ work))
    (rs : List Replica) (up : ∀ r ∈ rs, Connected work plan initial r) :
    ∃ final : History, (final.map Batch.id).Nodup ∧
      (∀ b, b ∈ final ↔ b ∈ initial ++ work) ∧
      ∃ t, ∀ k ≥ t, line work plan initial k = final ∧
        ∀ r ∈ rs, applied work plan initial r.init r.signals k = final := by
  obtain ⟨t, stable⟩ := stabilizes work plan initial
  let final := line work plan initial t
  obtain ⟨fromInputs, nd⟩ := origin work plan initial unique t
  refine ⟨final, nd, ?_, ?_⟩
  · intro b
    refine ⟨fun h => fromInputs h, fun mem => ?_⟩
    rcases List.mem_append.mp mem with old | pending
    · exact retains_initial work plan initial b old t
    · obtain ⟨a, ha, eq⟩ := List.mem_map.mp (all_sent work plan initial retry t stable b pending)
      rw [← fixed a (fromInputs ha) b mem eq]
      exact ha
  · induction rs with
    | nil => exact ⟨t, fun k h => ⟨stable k h, by simp⟩⟩
    | cons r rs ih =>
      obtain ⟨n, all⟩ := ih fun x hx => up x (List.mem_cons_of_mem r hx)
      obtain ⟨source, valid, start, fair⟩ := up r (by simp)
      obtain ⟨_, m, caught⟩ := catches_up work plan initial r.init r.signals retry source valid start fair
      refine ⟨max n m, fun k h => ?_⟩
      obtain ⟨same, rest⟩ := all k (by omega)
      obtain ⟨shared, localCopy, _⟩ := caught k (by omega)
      refine ⟨same, ?_⟩
      intro x hx
      rcases List.mem_cons.mp hx with rfl | mem
      · exact localCopy.trans (shared.symm.trans same)
      · exact rest _ mem

theorem ambiguous_id (id : Nat) :
    let a : Batch := ⟨id, [1], []⟩
    let b : Batch := ⟨id, [], [1]⟩
    append [a] b = [a] ∧ b ∉ append [a] b ∧ ¬ Fixed [a,b] := by
  simp [append, Fixed]

end Multi.Progress
