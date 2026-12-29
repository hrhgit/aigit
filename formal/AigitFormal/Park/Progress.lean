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

/-- A successful check can finish after a participant has published again. -/
theorem stale_judgment_discarded (s : State) (c : Candidate) (checking : s.testing = some c)
    (repair : c.kind = .restore) (newVersion : c.inputs ≠ s.versions) :
    (judge s true).journal = none := by
  simp [judge, checking, current, repair, newVersion]

/-- Replaying the stored commit after an interruption uses the current
    participant snapshot. A child already sent can still finish its request. -/
theorem stale_repair_discarded (s : State) (c : Candidate) (saved : s.journal = some c)
    (repair : c.kind = .restore) (newVersion : c.inputs ≠ s.versions) :
    (send s).sent = s.sent ∧ (send s).journal = none := by
  simp [send, saved, current, repair, newVersion]

/-- Sending abstracts the final observation of participants. The kernel then
    sees a Git commit and checks its parent, without consulting the drafts. -/
theorem submitted_inputs (s : State) (c : Candidate) (repair : c.kind = .restore)
    (submitted : (send s).sent = c :: s.sent) :
    c.parent = s.line.length ∧ c.inputs = s.versions := by
  unfold send at submitted
  split at submitted
  · simp at submitted
  · split at submitted
    · rename_i ok
      have eq := (List.cons.inj submitted).1
      simpa [eq, current, repair] using ok
    · simp at submitted

/-- A later author publication alone does not invalidate an advance that is
    already in flight. The next draft stays separate from the judged inputs. -/
theorem publication_after_send :
    let first : Version := ⟨1, 10, false⟩
    let later : Version := ⟨1, 11, false⟩
    let state := run {} (attempt 0 true ++ [.versions [first], .prepare 1,
      .judge true, .send, .crash, .versions [later], .deliver 0])
    state.versions = [later] ∧ state.line.head? = some (some ⟨.restore, 1, 1, [first]⟩) := by
  decide

theorem preserves_operation (s : State) (acts : List Act) (k : Kind)
    (seen : k ∈ operations s.line) : k ∈ operations (run s acts).line := by
  obtain ⟨more, added⟩ := line_extends s acts
  rw [added, operations, List.filterMap_append]
  exact List.mem_append_right _ seen

/-- Replaying a failed repair after a worker crash cannot trigger another test,
    even with a different token or an optimistic reply. Existing children are
    separate, so this does not assume that every outstanding write was canceled. -/
theorem failed_restore_waits (s : State) (token retry : Nat) (reply : Bool)
    (parked : next s.line = some .restore) (edits : s.versions ≠ [])
    (published : explicitInputs s.versions = true) (fresh : s.failed ≠ some s.key) :
    let t := run s [.prepare token, .judge false, .crash]
    t.failed = some s.key ∧ prepare t retry = none ∧
    run t [.prepare retry, .judge reply, .send] = t := by
  unfold State.key at fresh
  simp [run, step, prepare, parked, edits, published, fresh, judge, send, State.key]

/-- Assuming an explicit, nonempty repair, a different check token is
    irrelevant. Changing either main or the participant map enables a retry. -/
theorem retry_iff_changed (s : State) (token : Nat) (last : AttemptKey)
    (parked : next s.line = some .restore) (edits : s.versions ≠ [])
    (published : explicitInputs s.versions = true) (failure : s.failed = some last) :
    (prepare s token).isSome = true ↔ s.key ≠ last := by
  simp [prepare, parked, edits, published, failure, ne_comm]

theorem restore_round (s : State) (token : Nat) (parked : operations s.line = [.stop])
    (edits : s.versions ≠ []) (published : explicitInputs s.versions = true)
    (fresh : s.failed ≠ some s.key) :
    operations (run s (attempt token true)).line = [.restore, .stop] := by
  have phase : next s.line = some .restore := by simp [next, parked]
  simp [run, attempt, step, prepare, phase, published, edits, fresh, judge, send, current,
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

/-- A failed (main, participant versions) pair stays blocked, including across
    worker restarts. Progress needs a fresh pair and an uninterrupted round in
    which merging, checking and advancing succeed. The wait can include any
    number of crashes or failures on earlier tips. -/
theorem eventually_restored {s : State} (h : Inv s) (waiting : List Act) (token : Nat)
    (parked : operations s.line = [.stop]) (edits : s.versions ≠ [])
    (published : explicitInputs s.versions = true) (stable : stableInputs waiting)
    (fresh : (run s waiting).failed ≠ some (run s waiting).key) :
    ∀ later, .restore ∈ operations (run s (waiting ++ attempt token true ++ later)).line := by
  intro later
  simp only [run, List.foldl_append]
  apply preserves_operation
  have seen := preserves_operation s waiting .stop (by simp [parked])
  have versions := versions_unchanged s waiting stable
  rcases (h.run waiting).order.phases with empty | stopped | done
  · simp [empty] at seen
  · have returned := restore_round (run s waiting) token stopped (versions ▸ edits)
      (versions ▸ published) fresh
    exact returned.symm ▸ (by simp : Kind.restore ∈ [Kind.restore, Kind.stop])
  · exact preserves_operation (run s waiting) _ .restore (by simp [done])

end Park
