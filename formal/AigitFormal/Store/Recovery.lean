import AigitFormal.Store.Safety

namespace Store

/-- A scan returns the contents actually read from disk. Verification ensures
    that each of these is the intended transaction, in the original order. -/
theorem verified_contents (slots : List Slot) :
    verified slots = (slots.takeWhile Slot.valid).map Slot.original := by
  induction slots with
  | nil => rfl
  | cons x xs ih =>
    by_cases good : x.valid
    · have read : x.readBack = some x.original := of_decide_eq_true good
      simp [verified, good, read, List.takeWhile_cons_of_pos] at ih ⊢
      exact ih
    · simp [verified, good]

/-- Even a completely intact later transaction cannot bridge a gap. -/
theorem first_gap (before : History) (bad : Slot) (later : List Slot)
    (invalid : ¬bad.valid) : verified (before.map intact ++ bad :: later) = before := by
  induction before with
  | nil => simp [verified_contents, invalid]
  | cons x xs ih =>
    simp only [List.map_cons, List.cons_append, verified_contents, List.takeWhile_cons_of_pos
      (show (intact x).valid by simp [Slot.valid, intact])] at ih ⊢
    exact congrArg (List.cons x) ih

theorem truncated_rejected (d : Disk) (short : (verified d.slots).length < d.checkpoint) :
    reopen d = none := by
  have lost : d.kept.length < d.checkpoint := by
    simp only [Disk.kept, List.length_take]
    omega
  simp [reopen, lost]

theorem reopen_ignores_tail (before : History) (tail : List Slot) (checkpoint : Nat)
    (covered : checkpoint ≤ before.length) :
    (Disk.mk (before.map intact ++ tail) before.length checkpoint 0).kept = before := by
  have all : ∀ a ∈ before.map intact, a.valid := by
    intro a ha
    obtain ⟨x, _, rfl⟩ := List.mem_map.mp ha
    simp [Slot.valid, intact]
  simp [Disk.kept, verified_contents, Nat.max_eq_left covered, List.takeWhile_append_of_pos all,
        List.map_map, Function.comp_def, intact]

/-- A successful byte-level scan returns exactly a prefix of the intended
    transactions and cannot cross back over the protected boundary. -/
theorem reopen_prefix {d : Disk} {v : Snapshot} (ok : reopen d = some v) :
    v.frames <+: d.slots.map Slot.original ∧ d.checkpoint ≤ v.frames.length ∧
      v.water = d.saved ∧ d.saved ≤ (events (v.frames.take d.checkpoint)).length := by
  unfold reopen at ok
  split at ok
  · contradiction
  · rename_i bounds
    cases ok
    have pre : verified d.slots <+: d.slots.map Slot.original := by
      rw [verified_contents]
      exact (List.takeWhile_prefix Slot.valid).map Slot.original
    exact ⟨(List.take_prefix _ _).trans pre, Nat.le_of_not_gt (not_or.mp bounds).1,
      rfl, Nat.le_of_not_gt (not_or.mp bounds).2⟩

/-- Connect the page model to the transition used by the event proofs.
    The old pinned/draft state disappears. The recovered live history includes
    all of SYNCED, even if the published length or event progress is stale. -/
theorem recovery_refines_reboot {s : State} {d : Disk} {v : Snapshot}
    (source : d.slots.map Slot.original = s.live)
    (boundary : d.checkpoint = s.stable.length) (water : d.saved = s.saved)
    (ok : reopen d = some v) : ∃ extra, v = (step s (.reboot extra)).view false := by
  obtain ⟨pre, size, eq, _⟩ := reopen_prefix ok
  rw [source] at pre
  rw [boundary] at size
  refine ⟨v.frames.length - s.stable.length, ?_⟩
  have len := Nat.add_sub_of_le size
  have frames := List.prefix_iff_eq_take.mp pre
  cases v
  simp only [step, State.view, Bool.false_eq_true, ite_false, len]
  rw [Snapshot.mk.injEq]
  exact ⟨frames, eq.trans water⟩

/-- The old equal-length substitution now either discards an unconfirmed
    tail or rejects damage. A stale event watermark cannot undo SYNCED. -/
theorem changed_payload_witness :
    let x : Slot := ⟨⟨7, [31]⟩, some ⟨7, [41]⟩⟩
    reopen ⟨[x], 1, 0, 0⟩ = some ⟨[], 0⟩ ∧
      reopen ⟨[x], 1, 1, 0⟩ = none ∧ reopen ⟨[x], 1, 1, 1⟩ = none := by decide

end Store
