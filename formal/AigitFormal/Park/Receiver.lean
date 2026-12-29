/-!
Scan the same incoming Git range twice, in ancestry order including merges.
We assume well-formed trailers from stop.rs and restore.rs. Each Park commit
includes Before-Advance for each owner. Unpark includes Done for that id.
Multi filters requirements by receiver. The callback independently scans
Park/Unpark for *all* owners. Unrelated commits are omitted. A successful hold
represents all directories for that id. Lease expiry after the callback is
outside this protocol.
-/
namespace Park

inductive Notice where
  | stop (owners : List Nat) (key : Nat)
  | restore (key : Nat)
  deriving DecidableEq, Repr

def update (machine : Nat) (pending : List Nat) : Notice → List Nat
  | .stop owners key => if machine ∈ owners then pending.insert key else pending
  | .restore key => pending.filter (· != key)

def requirements (machine : Nat) (batch : List Notice) : List Nat :=
  batch.foldl (update machine) []

def scan (active : List Nat) : Notice → List Nat
  | .stop _ key => active.insert key
  | .restore key => active.filter (· != key)

def introduced (batch : List Notice) : List Nat := batch.foldl scan []

theorem scan_covers (machine : Nat) (batch : List Notice) (required active : List Nat)
    (covers : required ⊆ active) :
    batch.foldl (update machine) required ⊆ batch.foldl scan active := by
  induction batch generalizing required active with
  | nil => exact covers
  | cons entry _ ih =>
    apply ih
    intro k hk
    cases entry with
    | stop owners key =>
      have oldOrNew : k = key ∨ k ∈ required := by
        simp only [update, List.insert] at hk
        split at hk
        · split at hk
          · exact .inr hk
          · exact List.mem_cons.mp hk
        · exact .inr hk
      rcases oldOrNew with rfl | old
      · simp [scan]
      · exact List.mem_insert_of_mem (covers old)
    | restore key =>
      simp only [update, List.mem_filter] at hk
      exact List.mem_filter.mpr ⟨covers hk.1, hk.2⟩

theorem requirements_covered (machine : Nat) (batch : List Notice) :
    requirements machine batch ⊆ introduced batch :=
  scan_covers machine batch [] [] (by simp)

theorem remains_pending (machine key : Nat) (tail : List Notice) (openKeys : List Nat)
    (active : key ∈ openKeys) (stillOpen : .restore key ∉ tail) :
    key ∈ tail.foldl (update machine) openKeys := by
  induction tail generalizing openKeys with
  | nil => exact active
  | cons entry tail ih =>
    have keep : Notice.restore key ≠ entry ∧ Notice.restore key ∉ tail := by simpa using stillOpen
    apply ih _ _ keep.2
    cases entry with
    | stop owners id =>
      simp only [update]
      split
      · exact List.mem_insert_of_mem active
      · exact active
    | restore id =>
      have ne : key ≠ id := fun eq => keep.1 (by rw [eq])
      simp [update, active, ne]

theorem request_pending (machine key : Nat) (before after : List Notice) (owners : List Nat)
    (owner : machine ∈ owners) (stillOpen : .restore key ∉ after) :
    key ∈ requirements machine (before ++ .stop owners key :: after) := by
  simp only [requirements, List.foldl_append, List.foldl_cons]
  exact remains_pending _ _ _ _ (by simp [update, owner]) stillOpen

inductive Hook where
  | missing
  | busy
  | worker (failed : List Nat)
  deriving Repr

/-- If a hold fails halfway, earlier successes alone cannot authorize adoption. -/
def occupy (failed : List Nat) : List Nat → Option (List Nat)
  | [] => some []
  | key :: rest => if key ∈ failed then none else (occupy failed rest).map (key :: ·)

def beforeAdvance (machine : Nat) (batch : List Notice) (hook : Hook) : Option (List Nat) :=
  match hook with
  | .missing => if (requirements machine batch).isEmpty then some [] else none
  | .busy => if (introduced batch).isEmpty then some [] else none
  | .worker failed => occupy failed (introduced batch)

theorem occupy_all (failed keys held : List Nat) (ok : occupy failed keys = some held) :
    held = keys ∧ ∀ k ∈ held, k ∉ failed := by
  induction keys generalizing held with
  | nil => simp [occupy] at ok; simp [ok]
  | cons k keys ih =>
    by_cases bad : k ∈ failed
    · simp [occupy, bad] at ok
    cases rest : occupy failed keys with
    | none => simp [occupy, bad, rest] at ok
    | some hs =>
      obtain ⟨rfl, valid⟩ := ih _ rest
      simp [occupy, bad, rest] at ok
      subst held
      simp [bad]
      exact valid

/-- Quantifies over the complete batch including side commits. Done for a
    different operation, even of the same plugin, cannot unblock this one. -/
theorem outstanding_requires_hold (machine key : Nat) (batch : List Notice)
    (hook : Hook) (held : List Nat) (pending : key ∈ requirements machine batch)
    (adopted : beforeAdvance machine batch hook = some held) :
    key ∈ held ∧ ∃ failed, hook = .worker failed ∧ key ∉ failed := by
  have active := requirements_covered machine batch pending
  cases hook with
  | missing =>
    simp only [beforeAdvance] at adopted
    split at adopted
    · rename_i empty
      simp [List.isEmpty_iff.mp empty] at pending
    · contradiction
  | busy =>
    simp only [beforeAdvance] at adopted
    split at adopted
    · rename_i empty
      simp [List.isEmpty_iff.mp empty] at active
    · contradiction
  | worker failed =>
    obtain ⟨rfl, valid⟩ := occupy_all failed _ held adopted
    exact ⟨active, failed, rfl, valid _ active⟩

theorem settled_can_skip (machine key : Nat) :
    beforeAdvance machine [.stop [machine] key, .restore key] .missing = some [] := by
  simp [beforeAdvance, requirements, update, List.insert]

end Park
