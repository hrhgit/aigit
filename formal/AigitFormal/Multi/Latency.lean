import AigitFormal.Multi.Wake

/-!
Bounded service is a *stronger* assumption than fairness. One tick is a
transition slot, not a millisecond. A grant of service finishes one operation:
registration, reading a complete prefix, or applying it. A connection break
clears any incomplete read, as in Wake.step.
-/
namespace Multi.Latency
open Wake

/-- Deadline from each outstanding need. Idle slots need no service. -/
def Within (init : State) (plan : Nat → Action) (start budget transit : Nat) : Prop :=
  ∀ i ≥ start, let s := trace init plan i
    plan i ≠ .disconnect ∧
    (NeedsService s → ∃ j ≥ i, j < i + budget ∧ plan j = .serve) ∧
    (s.pending = true → s.dirty = false → ∃ j ≥ i, j < i + transit ∧ plan j = .deliver)

def Latched (v : Nat) (s : State) : Prop :=
  s.subscribed = true ∧ (v ≤ s.observed ∨ s.dirty = true)

def Clear (v : Nat) (s : State) : Prop :=
  v ≤ s.observed ∨ s.applied = s.observed

def Restored (s : State) : Prop :=
  s.subscribed = true ∨ s.applied = s.observed

private theorem restored (init : State) (plan : Nat → Action) (clean : Restored init) (n : Nat) :
    Restored (trace init plan n) := by
  induction n with
  | zero => exact clean
  | succ n ih =>
    rw [trace]
    cases act : plan n <;> simp_all [Restored, step, serve] <;> grind

private theorem stays (s : State) (a : Action) (v : Nat) (live : a ≠ .disconnect)
    (ok : Valid s) (issued : v ≤ s.revision) :
    (Latched v s → Latched v (step s a)) ∧
    (Clear v s → Clear v (step s a)) ∧
    (v ≤ s.observed → v ≤ (step s a).observed) := by
  cases a <;> simp_all [Latched, Clear, step, serve, Valid] <;> grind

private theorem up (s : State) (a : Action) (live : a ≠ .disconnect)
    (linked : s.subscribed = true) : (step s a).subscribed = true := by
  cases a <;> simp_all [step, serve] <;> grind

private theorem register (s : State) (a : Action) (v : Nat) (live : a ≠ .disconnect)
    (ok : Valid s) (issued : v ≤ s.revision) (prior : s.subscribed = true → Latched v s) :
    (step s a).subscribed = true → Latched v (step s a) := by
  by_cases linked : s.subscribed = true
  · exact fun _ => (stays s a v live ok issued).1 (prior linked)
  cases a <;> simp_all [step, serve, Latched] <;> grind

private theorem deliver (s : State) (v : Nat) (ok : Valid s) (issued : v ≤ s.revision)
    (linked : s.subscribed = true) : Latched v (step s .deliver) := by
  simp only [Latched, step, Valid] at *
  grind

private theorem cleared (s : State) (v : Nat) (ok : Valid s) (issued : v ≤ s.revision)
    (clean : Restored s) : Clear v (serve s) := by
  simp only [Clear, Valid, Restored, serve] at *
  grind

private theorem read (s : State) (v : Nat) (issued : v ≤ s.revision)
    (w : Latched v s) (f : Clear v s) : v ≤ (serve s).observed := by
  simp only [serve, Latched, Clear] at w f ⊢
  grind

private theorem apply_read (s : State) (v : Nat) (seen : v ≤ s.observed)
    (linked : s.subscribed = true) : v ≤ (serve s).applied := by
  simp only [serve, linked]
  grind

variable {init : State} {plan : Nat → Action} {start budget transit : Nat}

/-- After the longer of the two budgets, registration or a notification has taken effect
    and the service opportunity for any older read has also occurred.
    These two needs can overlap. Only service time matters for reading and applying. -/
theorem deadline (ok : Valid init) (clean : Restored init)
    (bounded : Within init plan start budget transit) (i : Nat) (online : start ≤ i) :
    (trace init plan i).revision ≤ (trace init plan (i + max budget transit + 2 * budget)).applied := by
  let r := trace init plan
  let v := (r i).revision
  have now (j : Nat) (le : i ≤ j) := bounded j (Nat.le_trans online le)
  have issued (j : Nat) (le : i ≤ j) : v ≤ (r j).revision := (monotone init plan ok le).1
  have holds (j : Nat) (le : i ≤ j) :=
    stays (r j) (plan j) v (now j le).1 (trace_valid init plan ok j) (issued j le)
  have keep (P : State → Prop) (steady : ∀ j ≥ i, P (r j) → P (r (j+1)))
      {a b : Nat} (ia : i ≤ a) (ab : a ≤ b) (hit : P (r a)) : P (r b) := by
    induction ab with
    | refl => exact hit
    | @step k hk ih => exact steady k (Nat.le_trans ia hk) ih
  have latch {a b : Nat} (ha : i ≤ a) (hb : a ≤ b) :=
    keep (Latched v) (fun j hj => (holds j hj).1) ha hb
  have clear {a b : Nat} (ha : i ≤ a) (hb : a ≤ b) :=
    keep (Clear v) (fun j hj => (holds j hj).2.1) ha hb
  have seen {a b : Nat} (ha : i ≤ a) (hb : a ≤ b) :=
    keep (fun s => v ≤ s.observed) (fun j hj => (holds j hj).2.2) ha hb
  have ok₀ : Valid (r i) := trace_valid init plan ok i
  have wake : Latched v (r (i + max budget transit)) := by
    by_cases ready : Latched v (r i)
    · exact latch (Nat.le_refl _) (by omega) ready
    by_cases linked : (r i).subscribed = true
    · have wait : (r i).pending = true ∧ (r i).dirty = false := by
        unfold Latched at ready
        have rev : v = (r i).revision := rfl
        unfold Valid at ok₀
        grind
      obtain ⟨j, ij, due, act⟩ := (now i (Nat.le_refl _)).2.2 wait.1 wait.2
      apply latch (a := j+1) (Nat.le.step ij) (by omega)
      change Latched v (step (r j) (plan j))
      rw [act]
      exact deliver _ _ (trace_valid init plan ok j) (issued j ij)
        (keep (fun s => s.subscribed = true) (fun k hk => up _ _ (now k hk).1)
          (Nat.le_refl _) ij linked)
    · have off : (r i).subscribed = false := Bool.eq_false_iff.mpr linked
      obtain ⟨j, ij, due, act⟩ := (now i (Nat.le_refl _)).2.1 (.inl off)
      apply latch (a := j+1) (Nat.le.step ij) (by omega)
      apply keep (fun s => s.subscribed = true → Latched v s)
        (fun k hk => register _ _ v (now k hk).1 (trace_valid init plan ok k) (issued k hk))
        (Nat.le_refl _) (Nat.le.step ij) (fun h => (linked h).elim)
      change (step (r j) (plan j)).subscribed = true
      simp only [act, step, serve]
      (repeat' split) <;> simp_all
  have free : Clear v (r (i + max budget transit)) := by
    by_cases done : Clear v (r i)
    · exact clear (Nat.le_refl _) (by omega) done
    have busy : (r i).applied < (r i).observed := by
      unfold Clear at done
      have := ok₀.1
      omega
    obtain ⟨j, ij, due, act⟩ := (now i (Nat.le_refl _)).2.1 (.inr (.inl busy))
    apply clear (a := j+1) (Nat.le.step ij) (by omega)
    change Clear v (step (r j) (plan j))
    rw [act]
    exact cleared _ _ (trace_valid init plan ok j) (issued j ij) (restored init plan clean j)
  have got : v ≤ (r (i + max budget transit + budget)).observed := by
    by_cases done : v ≤ (r (i + max budget transit)).observed
    · exact seen (Nat.le_add_right i (max budget transit)) (by omega) done
    obtain ⟨j, ij, due, act⟩ := (now (i + max budget transit) (by omega)).2.1
      (.inr (.inr (wake.2.resolve_left done)))
    have h : i ≤ j := by omega
    have w := latch (Nat.le_add_right i (max budget transit)) ij wake
    have f := clear (Nat.le_add_right i (max budget transit)) ij free
    have issued' := issued j h
    apply seen (Nat.le.step h) due
    change v ≤ (step (r j) (plan j)).observed
    rw [act]
    exact read _ _ issued' w f
  by_cases done : v ≤ (r (i + max budget transit + budget)).applied
  · exact Nat.le_trans done (monotone init plan ok (by omega)).2
  obtain ⟨j, ij, due, act⟩ := (now (i + max budget transit + budget) (by omega)).2.1
    (.inr (.inl (show (r (i + max budget transit + budget)).applied < (r (i + max budget transit + budget)).observed by omega)))
  have h := seen (show i ≤ i + max budget transit + budget by omega) ij got
  have up := (latch (Nat.le_add_right i (max budget transit)) (by omega : i + max budget transit ≤ j) wake).1
  apply Nat.le_trans _ (monotone init plan ok (by omega : j + 1 ≤ i + max budget transit + 2 * budget)).2
  change v ≤ (step (r j) (plan j)).applied
  rw [act]
  exact apply_read _ _ h up

end Multi.Latency
