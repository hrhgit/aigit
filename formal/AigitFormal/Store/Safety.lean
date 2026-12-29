import AigitFormal.Store.Model

namespace Store

/-- A watermark is at a transaction boundary, even for multi-event frames. -/
def Boundary (frames : History) (n : Nat) : Prop :=
  ∃ pre : History, pre <+: frames ∧ (events pre).length = n

private theorem events_prefix {a b : History} (h : a <+: b) : events a <+: events b := by
  obtain ⟨tail, rfl⟩ := h
  exact ⟨events tail, by simp [events]⟩

private theorem Boundary.extend {a b : History} {n : Nat} (h : Boundary a n)
    (ext : a <+: b) : Boundary b n := by
  obtain ⟨pre, hp, hn⟩ := h
  exact ⟨pre, hp.trans ext, hn⟩

private theorem Boundary.le {a : History} {n : Nat} (h : Boundary a n) :
    n ≤ (events a).length := by
  obtain ⟨pre, hp, rfl⟩ := h
  exact (events_prefix hp).length_le

private theorem zero_boundary (a : History) : Boundary a 0 :=
  ⟨[], List.nil_prefix, rfl⟩

structure Inv (s : State) : Prop where
  stable : s.stable <+: s.live
  water : Boundary s.stable s.water
  saved : Boundary s.stable s.saved
  pending : ∀ n ∈ s.pending, Boundary s.stable n
  sample : Boundary s.stable s.sample
  pinned : s.pinned.frames <+: s.live
  pinWater : Boundary s.stable s.pinned.water
  pinBound : s.pinned.water ≤ (events s.pinned.frames).length

theorem initial_inv : Inv {} :=
  ⟨List.prefix_refl _, zero_boundary _, zero_boundary _, by simp,
   zero_boundary _, List.prefix_refl _, zero_boundary _, Nat.le_refl _⟩

variable {s : State}

private theorem Inv.view_prefix (h : Inv s) (usePin : Bool) :
    (s.view usePin).frames <+: s.live := by
  cases usePin
  · exact List.prefix_refl _
  · exact h.pinned

private theorem Inv.view_water (h : Inv s) (usePin : Bool) :
    Boundary s.stable (s.view usePin).water := by
  cases usePin
  · exact h.water
  · exact h.pinWater

private theorem flush_extends (h : Inv s) (usePin : Bool) :
    s.stable <+: s.live.take (max s.stable.length (s.view usePin).frames.length) :=
  List.prefix_take_iff.mpr ⟨h.stable, Nat.le_max_left _ _⟩

private theorem flush_covers (h : Inv s) (usePin : Bool) :
    (s.view usePin).frames <+: s.live.take (max s.stable.length (s.view usePin).frames.length) :=
  List.prefix_take_iff.mpr ⟨h.view_prefix usePin, Nat.le_max_right _ _⟩

theorem step_inv (h : Inv s) (a : Action) : Inv (step s a) := by
  cases a with
  | stage _ | discard => exact { h with }
  | publish =>
    have ext := List.prefix_append s.live s.draft.toList
    exact { h with stable := h.stable.trans ext, pinned := h.pinned.trans ext }
  | sampleWater => exact { h with sample := h.water }
  | pinRoot =>
    exact { h with pinned := List.prefix_refl _, pinWater := h.sample,
                   pinBound := (h.sample.extend h.stable).le }
  | unpin =>
    exact { h with pinned := List.nil_prefix, pinWater := zero_boundary _,
                   pinBound := Nat.le_refl _ }
  | flush usePin =>
    simp only [step]
    split
    · have ext := flush_extends h usePin
      refine ⟨List.take_prefix _ _, h.water.extend ext, h.saved.extend ext, ?_,
        h.sample.extend ext, h.pinned, h.pinWater.extend ext, h.pinBound⟩
      intro n hn
      rcases List.mem_cons.mp hn with rfl | old
      · exact ⟨_, flush_covers h usePin, rfl⟩
      · exact (h.pending n old).extend ext
    · exact h
  | complete n =>
    simp only [step]
    split
    · rename_i mem
      have mark : Boundary s.stable (max s.water n) := by
        rcases Nat.le_total n s.water with le | le
        · rw [Nat.max_eq_left le]; exact h.water
        · rw [Nat.max_eq_right le]; exact h.pending n mem
      exact { h with water := mark, pending := fun k hk => h.pending k (List.mem_of_mem_erase hk) }
    · exact h
  | saveWater => exact { h with saved := h.water }
  | reboot k =>
    have ext : s.stable <+: s.live.take (s.stable.length + k) :=
      List.prefix_take_iff.mpr ⟨h.stable, Nat.le_add_right _ _⟩
    have saved := h.saved.extend ext
    exact ⟨List.prefix_refl _, saved, saved, by simp [step], zero_boundary _,
      List.nil_prefix, zero_boundary _, Nat.le_refl _⟩

theorem run_inv (h : Inv s) (actions : List Action) : Inv (run s actions) := by
  induction actions generalizing s with
  | nil => exact h
  | cons a rest ih => exact ih (step_inv h a)

private theorem step_stable (h : Inv s) (a : Action) : s.stable <+: (step s a).stable := by
  cases a with
  | flush usePin =>
    simp only [step]
    split
    · exact flush_extends h usePin
    · exact List.prefix_refl _
  | complete _ => simp only [step]; split <;> exact List.prefix_refl _
  | reboot _ => exact List.prefix_take_iff.mpr ⟨h.stable, Nat.le_add_right _ _⟩
  | _ => exact List.prefix_refl _

theorem stable_prefix (h : Inv s) (actions : List Action) :
    s.stable <+: (run s actions).stable := by
  induction actions generalizing s with
  | nil => exact List.prefix_refl _
  | cons a rest ih => exact (step_stable h a).trans (ih (step_inv h a))

/-- On-disk reads never expose half of a transaction, even when the reader
    acquired its watermark before a writer published a newer root. -/
theorem output_whole_transactions (h : Inv s) (usePin : Bool) :
    ∃ frames, frames <+: s.stable ∧ frames <+: (s.view usePin).frames ∧
      (s.view usePin).output = events frames := by
  obtain ⟨pre, hp, hn⟩ := h.view_water usePin
  let v := s.view usePin
  let frames := v.frames.take pre.length
  have pf := h.view_prefix usePin
  have ps := hp.trans h.stable
  have short : frames <+: pre := by
    rw [List.prefix_iff_eq_take.mp ps]
    exact List.prefix_take_iff.mpr ⟨(List.take_prefix _ _).trans pf, by simp [frames]; omega⟩
  refine ⟨frames, short.trans hp, List.take_prefix _ _, ?_⟩
  have hbound : v.water ≤ (events v.frames).length := by
    cases usePin
    · exact (h.water.extend h.stable).le
    · exact h.pinBound
  have len : (events frames).length = v.water := by
    by_cases le : pre.length ≤ v.frames.length
    · have eq := short.eq_of_length (by simp [frames, Nat.min_eq_left le])
      exact eq ▸ hn
    · have eq : frames = v.frames := List.take_of_length_le (by omega)
      apply Nat.le_antisymm
      · exact Nat.le_trans (events_prefix short).length_le (Nat.le_of_eq hn)
      · rw [eq]; exact hbound
  have hprefix := events_prefix (List.take_prefix pre.length v.frames)
  exact (List.prefix_iff_eq_take.mp hprefix |>.trans (by rw [len]; rfl)).symm

/-- A normal (non-on_disk) reply can include the whole snapshot after a
    successful sync. An old snapshot whose events were already covered can skip it. -/
theorem flush_protects_read (h : Inv s) (usePin : Bool) (future : List Action) :
    events (s.view usePin).frames <+: events (run (step s (.flush usePin)) future).stable := by
  apply List.IsPrefix.trans _ (events_prefix (stable_prefix (step_inv h _) future))
  simp only [step]
  split
  · exact events_prefix (flush_covers h usePin)
  · rename_i skipped
    obtain ⟨pre, hp, _, out⟩ := output_whole_transactions h usePin
    unfold Snapshot.output at out
    rw [List.take_of_length_le (Nat.le_of_not_gt skipped)] at out
    rw [out]
    exact events_prefix hp

/-- Every previously observable event remains at its old position in the
    durable prefix, even if the last persisted copy of DURABLE is stale. -/
theorem output_survives (h : Inv s) (usePin : Bool) (future : List Action) :
    (s.view usePin).output <+: events (run s future).stable := by
  obtain ⟨pre, hp, _, out⟩ := output_whole_transactions h usePin
  rw [out]
  exact events_prefix (hp.trans (stable_prefix h future))

/-- Sequence number i+1 still names that payload and the next allocation
    is strictly larger. Reusing a number from an aborted draft is legal. -/
theorem issued_not_reused (h : Inv s) (usePin : Bool) (future : List Action)
    {i payload : Nat} (seen : (s.view usePin).output[i]? = some payload) :
    (events (run s future).live)[i]? = some payload ∧
      i + 1 < (events (run s future).live).length + 1 := by
  have pre := (output_survives h usePin future).trans (events_prefix (run_inv h future).stable)
  obtain ⟨hi, eq⟩ := List.getElem?_eq_some_iff.mp seen
  have idx := Nat.lt_of_lt_of_le hi pre.length_le
  exact ⟨List.getElem?_eq_some_iff.mpr ⟨idx, (pre.getElem hi).symm.trans eq⟩,
    Nat.succ_lt_succ idx⟩

/-- The younger callback may finish first. The older one still runs, and
    must not replace the watermark of the newer transaction. -/
theorem reversed_completions {old new : Nat} (lt : old < new)
    (first : old ∈ s.pending) (second : new ∈ s.pending) :
    (run s [.complete new, .complete old]).water = max s.water new ∧
      (run s [.complete new, .complete old]).pending = (s.pending.erase new).erase old := by
  have kept := (List.mem_erase_of_ne (Nat.ne_of_lt lt)).mpr first
  simp only [run, List.foldl, step, second, kept, ite_true, and_true]
  exact Nat.max_eq_left (Nat.le_trans (Nat.le_of_lt lt) (Nat.le_max_right _ _))

private theorem discard_before (s : State) (a : Action) (noPublish : a ≠ .publish) :
    step (step s a) .discard = step (step (step s .discard) a) .discard := by
  cases a with
  | publish => contradiction
  | flush usePin =>
    cases usePin <;> simp only [step, State.view, Bool.false_eq_true, ite_false, ite_true]
      <;> split <;> rfl
  | complete seq => by_cases h : seq ∈ s.pending <;> simp [step, h]
  | _ => rfl

/-- Before END moves, replacing the entire draft cannot affect any state
    visible to peer readers or syncs, even across an interruption. -/
theorem draft_isolated (s t : State) (actions : List Action)
    (same : step s .discard = step t .discard) (noPublish : .publish ∉ actions) :
    step (run s actions) .discard = step (run t actions) .discard := by
  induction actions generalizing s t with
  | nil => exact same
  | cons a rest ih =>
    simp only [List.mem_cons, not_or] at noPublish
    obtain ⟨ha, hr⟩ := noPublish
    apply ih (s := step s a) (t := step t a) _ hr
    rw [discard_before s a (Ne.symm ha), discard_before t a (Ne.symm ha), same]

theorem atomic_publish (s : State) (tx : Frame) :
    (run s [.stage tx, .publish]).live = s.live ++ [tx] ∧
    events (run s [.stage tx, .publish]).live = events s.live ++ tx.payloads ∧
    (run s [.stage tx, .discard]).live = s.live := by
  simp [run, step, events]

/-- A different handle can commit, sync, and save watermarks while the
    reader is pinned. Rebinding or losing the reader ends its lifetime. -/
def preservesReader : Action → Bool
  | .pinRoot | .unpin | .reboot _ => false
  | _ => true

theorem pinned_snapshot (s : State) (actions : List Action)
    (held : ∀ a ∈ actions, preservesReader a) : (run s actions).pinned = s.pinned := by
  induction actions generalizing s with
  | nil => rfl
  | cons a rest ih =>
    have ok := held a (by simp)
    have unchanged : (step s a).pinned = s.pinned := by
      cases a <;> simp [preservesReader, step] at ok ⊢ <;> split <;> rfl
    exact (ih _ (fun b hb => held b (List.mem_cons_of_mem _ hb))).trans unchanged

theorem truncated_rejected {available : History} {published saved : Nat}
    (short : available.length < published) : reopen available published saved = none := by
  simp [reopen, short]

/-- Even if extra frame bytes exist past END after recovery, they have no
    observable effect. The valid retained frames can include unflushed work. -/
theorem reopen_ignores_tail (h : Inv s) (extra : Nat) (tail : History) :
    let after := step s (.reboot extra)
    reopen (after.live ++ tail) after.live.length s.saved = some (after.view false) := by
  let after := step s (.reboot extra)
  have recovered := step_inv h (.reboot extra)
  have bound : s.saved ≤ (events after.live).length := (recovered.water.extend recovered.stable).le
  change reopen (after.live ++ tail) after.live.length s.saved = some ⟨after.live, s.saved⟩
  simp [reopen, Nat.not_lt_of_le bound]

/-- A reboot may lose a watermark update even though its event is safe. -/
theorem stale_header_witness :
    let s := run {} [.stage ⟨7, [31]⟩, .publish, .flush false, .complete 1]
    (s.view false).output = [31] ∧ (step s (.reboot 0)).water = 0 ∧
      events (step s (.reboot 0)).live = [31] := by decide

/-- A shape check alone cannot detect a changed event payload if the
    file system violates immutability while keeping the same valid shape. -/
theorem changed_payload_witness :
    let good : History := [⟨7, [31]⟩]
    let altered : History := [⟨7, [41]⟩]
    reopen good 1 1 = some ⟨good, 1⟩ ∧ reopen altered 1 1 = some ⟨altered, 1⟩ ∧
      events good ≠ events altered := by decide

end Store
