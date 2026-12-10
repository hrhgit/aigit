import AigitFormal.QueueV3.IdemVerdict

/-!
# QueueV3 verdict-withdrawal (`decision = null`) semantics

Proves that withdrawing a verdict (`verdict by_ c none`) restores the exact verdict state as if
`by_` had never spoken on `c`, so running `pass` afterwards makes every entry's fate identical
to never having spoken (`verdict_clear_pass_same_as_never_spoken`,
`verdict_pending_then_clear_eq`, `verdict_speak_then_clear_pass`).
Idempotency (`verdict_clear_idemp`, `verdict_clear_crash_retry`) is in `IdemVerdict.lean`.
-/

namespace QueueV3

/-- Speaking `some d` for `(by_, c)` when previously unset and then withdrawing (`none`) restores
the exact original verdict table. -/
theorem setVerdict_clear_of_none {v : Verdicts} {by_ : CheckName} {c : Commit}
    (hno : v by_ c = none) (d : Decision) :
    setVerdict (setVerdict v by_ c (some d)) by_ c none = v := by
  funext b x
  unfold setVerdict
  by_cases hbx : b = by_ ∧ x = c
  · obtain ⟨rfl, rfl⟩ := hbx
    simp [hno]
  · have hf : (b == by_ && x == c) = false := by
      cases hb : (b == by_) <;> cases hx : (x == c) <;> simp
      exact hbx ⟨beq_iff_eq.1 hb, beq_iff_eq.1 hx⟩
    simp [hf]

/-- Mutating with `some d` when `(by_, c)` was unset and then withdrawing (`none`) restores the
exact state `s`. -/
theorem mutateVerdict_clear_of_none {s : State} {by_ : CheckName} {c : Commit}
    (hno : s.verdicts by_ c = none) (d : Decision) :
    mutateVerdict by_ c none (mutateVerdict by_ c (some d) s) = s := by
  unfold mutateVerdict
  cases ht : isVerdictTarget s c
  · simp [ht]
  · have ht' : isVerdictTarget { s with verdicts := setVerdict s.verdicts by_ c (some d) } c = true := by
      unfold isVerdictTarget isActiveCand at ht ⊢
      cases c <;> exact ht
    simp only [ite_true, ht']
    rw [setVerdict_clear_of_none hno d]

/-- Speaking `some d` and then withdrawing (`none`) leaves `firstFail`, `allPass`, and
`computeActiveState` of every entry identical to never having spoken. -/
theorem verdict_clear_entry_same_as_never_spoken (req : List CheckName) {v : Verdicts}
    {by_ : CheckName} {c : Commit} (hno : v by_ c = none) (d : Decision) (e : Entry) :
    let vCleared := setVerdict (setVerdict v by_ c (some d)) by_ c none
    firstFail req vCleared e = firstFail req v e ∧
    allPass req vCleared e = allPass req v e ∧
    computeActiveState req vCleared e = computeActiveState req v e := by
  dsimp only
  rw [setVerdict_clear_of_none hno d]
  exact ⟨rfl, rfl, rfl⟩

/-- Speaking `some d` on an unset `(by_, c)`, then withdrawing (`none`) and running `pass`,
produces the exact same state as running `pass` without ever having spoken. -/
theorem verdict_speak_then_clear_pass (mf : MergeFn) {s : State}
    {by_ : CheckName} {c : Commit} (hno : s.verdicts by_ c = none) (d : Decision) :
    pass mf (mutateVerdict by_ c none (mutateVerdict by_ c (some d) s)) = pass mf s := by
  rw [mutateVerdict_clear_of_none hno d]

/-- After `by_` spoke `some d` on an unset `(by_, c)` leaving a quiescent state (e.g., `pending`,
or `pass` while waiting on another required check), withdrawing the verdict (`verdict by_ c none`)
and running `pass` produces the exact same state — and hence the exact same fate for every wanted
entry — as running `pass` without `by_` ever having spoken. -/
theorem verdict_clear_pass_same_as_never_spoken (mf : MergeFn) {s : State}
    {by_ : CheckName} {c : Commit} (hno : s.verdicts by_ c = none) (d : Decision)
    (hqWith : Quiescent (mutateVerdict by_ c (some d) s)) :
    step mf (mutateVerdict by_ c (some d) s) (.verdict by_ c none) = pass mf s := by
  dsimp only [step]
  rw [reconcile_eq_of_eq mf hqWith.1, pass_of_quiescent mf hqWith, mutateVerdict_clear_of_none hno d]

private theorem effVerdict_set_pending_ne_fail_pass {v : Verdicts} {by_ b : CheckName}
    {c : Commit} (hno : v by_ c = none) (cand ver : Option Commit) :
    (effVerdict (setVerdict v by_ c (some .pending)) b cand ver = some .fail ↔
      effVerdict v b cand ver = some .fail) ∧
    (effVerdict (setVerdict v by_ c (some .pending)) b cand ver = some .pass ↔
      effVerdict v b cand ver = some .pass) := by
  have hval : ∀ x, setVerdict v by_ c (some .pending) b x = some .fail ↔ v b x = some .fail := by
    intro x
    unfold setVerdict
    by_cases hbx : b = by_ ∧ x = c
    · obtain ⟨rfl, rfl⟩ := hbx; simp [hno]
    · have hf : (b == by_ && x == c) = false := by
        cases hb : (b == by_) <;> cases hx : (x == c) <;> simp
        exact hbx ⟨beq_iff_eq.1 hb, beq_iff_eq.1 hx⟩
      simp [hf]
  have hvalP : ∀ x, setVerdict v by_ c (some .pending) b x = some .pass ↔ v b x = some .pass := by
    intro x
    unfold setVerdict
    by_cases hbx : b = by_ ∧ x = c
    · obtain ⟨rfl, rfl⟩ := hbx; simp [hno]
    · have hf : (b == by_ && x == c) = false := by
        cases hb : (b == by_) <;> cases hx : (x == c) <;> simp
        exact hbx ⟨beq_iff_eq.1 hb, beq_iff_eq.1 hx⟩
      simp [hf]
  have hbindF : ∀ oc : Option Commit,
      (oc.bind (setVerdict v by_ c (some .pending) b) == some .fail) = (oc.bind (v b) == some .fail) := by
    intro oc
    cases oc with
    | none => rfl
    | some x =>
      simp only [Option.bind_some]
      cases h1 : (setVerdict v by_ c (some .pending) b x == some .fail) <;>
      cases h2 : (v b x == some .fail)
      · rfl
      · exfalso; exact absurd ((hval x).2 (beq_iff_eq.1 h2)) (by simp_all)
      · exfalso; exact absurd ((hval x).1 (beq_iff_eq.1 h1)) (by simp_all)
      · rfl
  have hbindP : ∀ oc : Option Commit,
      (oc.bind (setVerdict v by_ c (some .pending) b) == some .pass) = (oc.bind (v b) == some .pass) := by
    intro oc
    cases oc with
    | none => rfl
    | some x =>
      simp only [Option.bind_some]
      cases h1 : (setVerdict v by_ c (some .pending) b x == some .pass) <;>
      cases h2 : (v b x == some .pass)
      · rfl
      · exfalso; exact absurd ((hvalP x).2 (beq_iff_eq.1 h2)) (by simp_all)
      · exfalso; exact absurd ((hvalP x).1 (beq_iff_eq.1 h1)) (by simp_all)
      · rfl
  unfold effVerdict
  simp only [hbindF, hbindP]
  split
  · exact ⟨Iff.rfl, Iff.rfl⟩
  · split
    · exact ⟨Iff.rfl, Iff.rfl⟩
    · constructor
      · split <;> split <;> simp
      · split <;> split <;> simp

/-- Speaking `pending` on a quiescent state when `(by_, c)` was unset preserves quiescence. -/
theorem mutateVerdict_pending_quiescent {s : State} (hq : Quiescent s)
    {by_ : CheckName} {c : Commit} (hno : s.verdicts by_ c = none) :
    Quiescent (mutateVerdict by_ c (some .pending) s) := by
  unfold mutateVerdict
  cases ht : isVerdictTarget s c
  · simp only [Bool.false_eq_true, ite_false]; exact hq
  · simp only [ite_true]
    refine ⟨hq.1, ?_⟩
    intro e he
    obtain ⟨⟨ce, hce⟩, hff, hap⟩ := hq.2 e he
    refine ⟨⟨ce, hce⟩, ?_, ?_⟩
    · unfold firstFail at hff ⊢
      have hpred : ∀ b, (entryEffVerdict (setVerdict s.verdicts by_ c (some .pending)) b e == some .fail) =
          (entryEffVerdict s.verdicts b e == some .fail) := by
        intro b
        have hiff := (effVerdict_set_pending_ne_fail_pass (b := b) hno (e.cand.map (·.commit)) (entryVersion e.kind)).1
        cases h1 : (entryEffVerdict (setVerdict s.verdicts by_ c (some .pending)) b e == some .fail) <;>
        cases h2 : (entryEffVerdict s.verdicts b e == some .fail)
        · rfl
        · exfalso; exact absurd (hiff.2 (beq_iff_eq.1 h2)) (by unfold entryEffVerdict at h1; simp_all)
        · exfalso; exact absurd (hiff.1 (beq_iff_eq.1 h1)) (by unfold entryEffVerdict at h2; simp_all)
        · rfl
      simp only [hpred]; exact hff
    · unfold allPass at hap ⊢
      have hpred : ∀ b, (entryEffVerdict (setVerdict s.verdicts by_ c (some .pending)) b e == some .pass) =
          (entryEffVerdict s.verdicts b e == some .pass) := by
        intro b
        have hiff := (effVerdict_set_pending_ne_fail_pass (b := b) hno (e.cand.map (·.commit)) (entryVersion e.kind)).2
        cases h1 : (entryEffVerdict (setVerdict s.verdicts by_ c (some .pending)) b e == some .pass) <;>
        cases h2 : (entryEffVerdict s.verdicts b e == some .pass)
        · rfl
        · exfalso; exact absurd (hiff.2 (beq_iff_eq.1 h2)) (by unfold entryEffVerdict at h1; simp_all)
        · exfalso; exact absurd (hiff.1 (beq_iff_eq.1 h1)) (by unfold entryEffVerdict at h2; simp_all)
        · rfl
      simp only [hpred]; exact hap

/-- On any quiescent state where `by_` has not yet spoken on `c`, speaking `pending` and then
withdrawing (`decision = null`) returns the exact original state `s` (as if `by_` never spoke). -/
theorem verdict_pending_then_clear_eq (mf : MergeFn) {s : State}
    (hq : Quiescent s) {by_ : CheckName} {c : Commit} (hno : s.verdicts by_ c = none) :
    step mf (step mf s (.verdict by_ c (some .pending))) (.verdict by_ c none) = s := by
  have hqPend := mutateVerdict_pending_quiescent hq hno
  have hstep1 : step mf s (.verdict by_ c (some .pending)) = mutateVerdict by_ c (some .pending) s := by
    dsimp only [step]
    rw [reconcile_eq_of_eq mf hq.1, pass_of_quiescent mf hq, pass_of_quiescent mf hqPend]
  rw [hstep1, verdict_clear_pass_same_as_never_spoken mf hno .pending hqPend, pass_of_quiescent mf hq]

end QueueV3
