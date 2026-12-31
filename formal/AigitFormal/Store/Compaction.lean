import AigitFormal.Store.Recovery

namespace Store

/-- The root names the entire key/value map. Events include every payload,
    even those after the (possibly lagging) last delivered event. -/
def Snapshot.observation (v : Snapshot) :=
  (v.frames.getLast?.map Frame.root, events v.frames, v.water, v.output)

def pack (frames : History) : History :=
  match frames.getLast? with
  | none => []
  | some last => [⟨last.root, events frames⟩]

theorem pack_events (frames : History) : events (pack frames) = events frames := by
  cases frames with
  | nil => rfl
  | cons f fs => simp [pack, events, List.getLast?_cons]

theorem pack_observation (v : Snapshot) :
    (Snapshot.mk (pack v.frames) v.water).observation = v.observation := by
  simp only [Snapshot.observation, Snapshot.output, pack_events]
  cases h : v.frames.getLast? <;> simp [pack, h]

/-- A successful data sync has protected the old image before the name
    can change. The new image includes the checkpoint in its header. -/
def protectedDisk (frames : History) (checkpoint water : Nat) : Disk :=
  ⟨frames.map intact, frames.length, checkpoint, water⟩

theorem reopen_protected {frames : History} {checkpoint water : Nat}
    (covered : checkpoint ≤ frames.length)
    (bound : water ≤ (events (frames.take checkpoint)).length) :
    reopen (protectedDisk frames checkpoint water) = some ⟨frames, water⟩ := by
  have kept : (protectedDisk frames checkpoint water).kept = frames := by
    simpa [protectedDisk, Disk.kept] using reopen_ignores_tail frames [] checkpoint covered
  simp only [reopen, kept]
  simp [protectedDisk, covered, bound]

/-- A partial scratch can persist in any form. Only a completed sync and
    verification permit rename. Until the directory barrier either binding
    may survive. After it only the new binding may receive more writes. -/
inductive Cut where
  | staging (scratch : Disk)
  | verified
  | renamed (newNameSurvives : Bool)
  | installed

def activeDisk (v : Snapshot) (checkpoint : Nat) : Cut → Disk
  | .staging _ | .verified | .renamed false => protectedDisk v.frames checkpoint v.water
  | .renamed true | .installed => protectedDisk (pack v.frames) (pack v.frames).length v.water

theorem cut_preserves_observation (v : Snapshot) (checkpoint : Nat) (c : Cut)
    (covered : checkpoint ≤ v.frames.length)
    (bound : v.water ≤ (events (v.frames.take checkpoint)).length) :
    (reopen (activeDisk v checkpoint c)).map Snapshot.observation = some v.observation := by
  have old := reopen_protected covered bound
  have packed : v.water ≤ (events ((pack v.frames).take (pack v.frames).length)).length := by
    rw [List.take_length, pack_events]
    exact Nat.le_trans bound (events_prefix (List.take_prefix _ _)).length_le
  have fresh := reopen_protected (Nat.le_refl _) packed
  cases c with
  | renamed survives => cases survives <;> simp [activeDisk, old, fresh, pack_observation]
  | _ => simp [activeDisk, old, fresh, pack_observation]

/-- A pinned older reader needs only to announce its event count. The
    checkpoint already protects everything visible at the switch, so its
    old byte offset must not be applied to the packed journal. -/
theorem late_sync_after_compact {s : State} (h : Inv s) :
    (step (step s .compact) (.flush true false)).stable = s.live ∧
    (step s .compact).pinned = s.pinned ∧ (step s .compact).water = s.water := by
  simp only [step, State.view, ite_true, and_self, and_true]
  split
  · rw [Nat.max_eq_left h.pinned.length_le, List.take_length]
  · rfl

end Store
