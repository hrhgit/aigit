import AigitFormal.Park.Safety

namespace Park

theorem step_effect (s : State) (a : Act) :
    (step s a).line = s.line ∨ (step s a).line = none :: s.line ∨
    ∃ c ∈ s.sent, c.parent = s.line.length ∧ (step s a).line = some c :: s.line := by
  cases a with
  | judge ok => left; simp only [step, judge]; split <;> rfl
  | send => left; simp only [step, send]; split <;> first | rfl | split <;> rfl
  | deliver index =>
    simp only [step]
    split
    · rename_i c hc
      by_cases parent : c.parent = s.line.length
      · exact .inr (.inr ⟨c, List.mem_of_getElem? hc, parent, by simp [advance, parent]⟩)
      · exact .inl (by simp [advance, parent])
    · exact .inl rfl
  | other => exact .inr (.inl rfl)
  | _ => exact .inl rfl

theorem line_extends (s : State) (acts : List Act) :
    ∃ more, (run s acts).line = more ++ s.line := by
  induction acts generalizing s with
  | nil => exact ⟨[], rfl⟩
  | cons a _ ih =>
    obtain ⟨more, h⟩ := ih (step s a)
    rcases step_effect s a with same | other | ⟨c, _, _, landed⟩
    · exact ⟨more, h.trans (by rw [same])⟩
    · exact ⟨more ++ [none], h.trans (by simp [other])⟩
    · exact ⟨more ++ [some c], h.trans (by simp [landed])⟩

/-- The check necessarily predates the write, even if the caller dies before
    learning its outcome. -/
theorem prior_judgment {s : State} (h : Inv s) (a : Act) (c : Candidate)
    (wrote : (step s a).line = some c :: s.line) :
    c ∈ s.judged ∧ c.parent = s.line.length := by
  rcases step_effect s a with same | other | ⟨x, sent, parent, land⟩
  · simp [same] at wrote
  · simp [other] at wrote
  · rw [land] at wrote
    have eq := Option.some.inj (List.cons.inj wrote).1
    subst x
    exact ⟨h.sent c sent, parent⟩

/-- Even the very same tree inspected before an intervening landing is
    insufficient. Every later successful write needs a new judgment. -/
theorem race_requires_recheck {s : State} (h : Inv s) (between : List Act) (a : Act)
    (c : Candidate) (wrote : (step (run (step s .other) between) a).line =
      some c :: (run (step s .other) between).line) :
    c ∈ (run (step s .other) between).judged ∧ c ∉ s.judged := by
  have valid := (h.step .other).run between
  obtain ⟨seen, parent⟩ := prior_judgment valid _ _ wrote
  refine ⟨seen, fun old => ?_⟩
  have earlier := (h.judged c old).1
  obtain ⟨more, added⟩ := line_extends (step s .other) between
  rw [added] at parent
  simp [step] at parent
  omega

/-- Replaying the stored commit after an interruption uses the current
    participant snapshot. A child already sent can still finish its request. -/
theorem stale_repair_discarded (s : State) (c : Candidate) (saved : s.journal = some c)
    (repair : c.kind = .restore) (newVersion : c.inputs ≠ s.versions) :
    (send s).sent = s.sent ∧ (send s).journal = none := by
  simp [send, saved, current, repair, newVersion]

theorem preserves_operation (s : State) (acts : List Act) (k : Kind)
    (seen : k ∈ operations s.line) : k ∈ operations (run s acts).line := by
  obtain ⟨more, added⟩ := line_extends s acts
  rw [added, operations, List.filterMap_append]
  exact List.mem_append_right _ seen

theorem restore_round (s : State) (token : Nat) (parked : operations s.line = [.stop])
    (edits : s.versions ≠ []) (published : explicitInputs s.versions = true) :
    operations (run s (attempt token true)).line = [.restore, .stop] := by
  have phase : next s.line = some .restore := by simp [next, parked]
  simp [run, attempt, step, prepare, phase, published, edits, judge, send, current,
    advance, parked]

def stableInputs (acts : List Act) : Prop := ∀ vs, Act.versions vs ∉ acts

theorem versions_unchanged (s : State) (acts : List Act) (stable : stableInputs acts) :
    (run s acts).versions = s.versions := by
  induction acts generalizing s with
  | nil => rfl
  | cons a rest ih =>
    have tail : stableInputs rest := fun vs h => stable vs (List.mem_cons_of_mem _ h)
    refine (ih (step s a) tail).trans ?_
    cases a with
    | versions vs => exact False.elim (stable vs List.mem_cons_self)
    | judge ok => simp only [step, judge]; split <;> rfl
    | send => simp only [step, send]; split <;> first | rfl | split <;> rfl
    | deliver i => simp only [step, advance]; split <;> first | rfl | split <;> rfl
    | _ => rfl

/-- Once all participants have published stable repairs, allow arbitrary
    failed attempts, interruptions and competing commits. Progress needs one
    uninterrupted round in which the merge and checks succeed. No bound is
    placed on how long it takes to get that opportunity. -/
theorem eventually_restored {s : State} (h : Inv s) (waiting : List Act) (token : Nat)
    (parked : operations s.line = [.stop]) (edits : s.versions ≠ [])
    (published : explicitInputs s.versions = true) (stable : stableInputs waiting) :
    ∀ later, .restore ∈ operations (run s (waiting ++ attempt token true ++ later)).line := by
  intro later
  simp only [run, List.foldl_append]
  apply preserves_operation
  have seen := preserves_operation s waiting .stop (by simp [parked])
  have versions := versions_unchanged s waiting stable
  rcases (h.run waiting).order.phases with empty | stopped | done
  · simp [empty] at seen
  · have returned := restore_round (run s waiting) token stopped (versions ▸ edits)
      (versions ▸ published)
    exact returned.symm ▸ (by simp : Kind.restore ∈ [Kind.restore, Kind.stop])
  · exact preserves_operation (run s waiting) _ .restore (by simp [done])

end Park
