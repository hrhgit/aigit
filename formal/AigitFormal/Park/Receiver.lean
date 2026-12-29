/-!
Project the incoming Git range, in ancestry order, onto the park plugin's
Before-Advance and Done trailers. One invocation covers the entire range.
An acknowledgment means the required directories have been occupied for that
id. Expiration of a hold after the callback is outside this protocol.
-/
namespace Park

inductive Notice where
  | need (machine key : Nat)
  | done (key : Nat)
  deriving DecidableEq, Repr

def update (machine : Nat) (pending : List Nat) : Notice → List Nat
  | .need owner key => if owner = machine then pending.insert key else pending
  | .done key => pending.filter (· != key)

def requirements (machine : Nat) (batch : List Notice) : List Nat :=
  batch.foldl (update machine) []

theorem remains_pending (machine key : Nat) (tail : List Notice) (openKeys : List Nat)
    (active : key ∈ openKeys) (stillOpen : .done key ∉ tail) :
    key ∈ tail.foldl (update machine) openKeys := by
  induction tail generalizing openKeys with
  | nil => exact active
  | cons entry tail ih =>
    have keep : Notice.done key ≠ entry ∧ Notice.done key ∉ tail := by simpa using stillOpen
    apply ih _ _ keep.2
    cases entry with
    | need owner id =>
      simp only [update]
      split
      · exact List.mem_insert_of_mem active
      · exact active
    | done id =>
      have ne : key ≠ id := fun eq => keep.1 (by rw [eq])
      simp [update, active, ne]

theorem request_pending (machine key : Nat) (before after : List Notice)
    (stillOpen : .done key ∉ after) :
    key ∈ requirements machine (before ++ .need machine key :: after) := by
  simp only [requirements, List.foldl_append, List.foldl_cons]
  exact remains_pending _ _ _ _ (by simp [update]) stillOpen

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
  let pending := requirements machine batch
  match hook with
  | .missing => if pending.isEmpty then some [] else none
  | .busy => none
  | .worker failed => occupy failed pending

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
theorem outstanding_requires_hold (machine key : Nat) (before after : List Notice)
    (hook : Hook) (held : List Nat) (stillOpen : .done key ∉ after)
    (adopted : beforeAdvance machine (before ++ .need machine key :: after) hook = some held) :
    key ∈ held ∧ ∃ failed, hook = .worker failed ∧ key ∉ failed := by
  have pending := request_pending machine key before after stillOpen
  cases hook with
  | missing =>
    simp only [beforeAdvance] at adopted
    split at adopted
    · rename_i empty
      simp [List.isEmpty_iff.mp empty] at pending
    · contradiction
  | busy => contradiction
  | worker failed =>
    obtain ⟨rfl, valid⟩ := occupy_all failed _ held adopted
    exact ⟨pending, failed, rfl, valid _ pending⟩

theorem settled_can_skip (machine key : Nat) :
    beforeAdvance machine [.need machine key, .done key] .missing = some [] := by
  simp [beforeAdvance, requirements, update, List.insert]

end Park
