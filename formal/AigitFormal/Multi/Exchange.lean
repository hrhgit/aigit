/-!
The current exchange protocol, projected to the facts that affect an individual
change, test result and shared history. A batch is a local segment of landings
with the suffix withdrawn by the owner's rollback. The caller supplies the
first conflicting index found by Git. There is no re-enqueue transition.

The progress argument is for a finite set of publishable batches after local
edits stop, with successful communication and checks. Each completed push
extends the shared line or finds its own batch there already. A stale push
leaves the batch pending. Pull-only sources only contribute sheets.
-/

namespace Exchange

structure Sheet where
  seq : Nat
  version : Option Nat
  base : Nat
  paused : Bool
  deriving Repr, DecidableEq, Inhabited

/-- The owner's newest advertisement is kept even when draft exchange is paused. -/
def accept (old : Sheet) (next : Option Sheet) : Sheet :=
  match next with
  | none => old
  | some s => if old.seq < s.seq then s else old

/-- A pending close projects the same three waits as a pending publish to a
    single required position. A manual local close is not a remote reopen. -/
def deliver (known : Nat) (current : Option Nat) (s : Sheet) (closedHere : Bool) : Option Nat :=
  if closedHere then none
  else if !s.paused && decide (s.base ≤ known) then s.version else current

theorem newest (old s : Sheet) (h : old.seq < s.seq) :
    accept old (some s) = s := by simp [accept, h]

theorem late (old s : Sheet) (h : s.seq ≤ old.seq) :
    accept old (some s) = old := by simp [accept, Nat.not_lt.mpr h]

theorem monotone (old : Sheet) (s : Option Sheet) :
    old.seq ≤ (accept old s).seq := by
  cases s <;> simp [accept]
  split <;> omega

theorem paths_agree (old a b : Sheet) (ha : a.seq < b.seq) (hb : old.seq < b.seq) :
    accept (accept old (some a)) (some b) = b ∧
    accept (accept old (some b)) (some a) = b := by
  rw [newest old b hb, late b a (Nat.le_of_lt ha)]
  simp only [and_true]
  apply newest
  simp only [accept]
  split <;> assumption

theorem owner_decides (before : Option Nat) (old s : Sheet) (known : Nat)
    (later : old.seq < s.seq) (ready : s.base ≤ known) (active : s.paused = false) :
    deliver known before (accept old (some s)) false = s.version := by
  rw [newest old s later]
  simp [deliver, ready, active]

theorem paused_keeps (v : Option Nat) (s : Sheet) (n : Nat) (off : s.paused = true) :
    deliver n v s false = v := by simp [deliver, off]

theorem locally_closed (v : Option Nat) (s : Sheet) (n : Nat) :
    deliver n v s true = none := by simp [deliver]

theorem pending_then_ready (v : Option Nat) (s : Sheet) (before after : Nat)
    (wait : before < s.base) (ready : s.base ≤ after) (active : s.paused = false) :
    deliver before v s false = v ∧
    deliver after (deliver before v s false) s false = s.version := by
  simp [deliver, ready, active, Nat.not_le.mpr wait]

structure Scope where
  machine : Nat
  commit : Nat
  suite : Nat
  environment : Nat
  deriving DecidableEq

structure Result where
  scope : Scope
  verified : Bool
  timedOut : Bool
  pass : Bool

def reuse (wanted : Scope) (r : Result) : Option Bool :=
  if r.scope = wanted ∧ r.verified = true ∧ r.timedOut = false then some r.pass else none

theorem exact_result (wanted : Scope) (r : Result) (v : Bool) :
    reuse wanted r = some v ↔
      (r.scope = wanted ∧ r.verified = true ∧ r.timedOut = false) ∧ r.pass = v := by
  unfold reuse
  split <;> simp_all

structure Batch where
  id : Nat
  live : List Nat
  withdrawn : List Nat
  deriving Repr, DecidableEq

def prepare (id : Nat) (segment : List Nat) (firstConflict : Nat) : Batch :=
  ⟨id, segment.take firstConflict, segment.drop firstConflict⟩

theorem accounted (id : Nat) (ls : List Nat) (cut : Nat) :
    let b := prepare id ls cut
    b.live ++ b.withdrawn = ls ∧ b.live.length = min cut ls.length := by
  simp [prepare]

abbrev History := List Batch

/-- The batch ID stands for the Git tip of a fixed segment. A retry checks
    reachability of that tip before constructing another merge. -/
def append (h : History) (b : Batch) : History :=
  if h.any (fun x => x.id == b.id) then h else h ++ [b]

def push (h : History) (expected : Nat) (b : Batch) : History :=
  if h.length = expected then append h b else h

theorem published (h : History) (b : Batch) (fresh : h.any (fun x => x.id == b.id) = false) :
    push h h.length b = h ++ [b] := by simp [push, append, fresh]

/-- A green result names a particular commit, local batch and first-parent
    position. A concurrent winner invalidates the old candidate. -/
structure Candidate where
  parent : Nat
  batch : Nat
  commit : Nat
  deriving DecidableEq

def gated (h : History) (b : Batch) (commit : Nat) (green : Option Candidate) : History :=
  if green = some ⟨h.length, b.id, commit⟩ then push h h.length b else h

theorem exact_check (h : History) (b : Batch) (commit : Nat) (green : Option Candidate)
    (fresh : h.any (fun x => x.id == b.id) = false) :
    gated h b commit green = h ++ [b] ↔ green = some ⟨h.length, b.id, commit⟩ := by
  unfold gated
  split
  · simp [published h b fresh, *]
  · have shorter : h ≠ h ++ [b] := by
      intro same
      have := congrArg List.length same
      simp at this
    simp [*]

theorem check_again (h : History) (a b : Batch) (commit : Nat)
    (fresh : h.any (fun x => x.id == a.id) = false) :
    let winner := push h h.length a
    gated winner b commit (some ⟨h.length, b.id, commit⟩) = winner := by
  rw [published h a fresh]
  simp [gated]

theorem first_parent (h : History) (n : Nat) (b : Batch) :
    (push h n b).take h.length = h := by
  unfold push append
  split
  · split <;> simp
  · simp

theorem stable (h : History) (n : Nat) (b old : Batch) (mem : old ∈ h) :
    old ∈ push h n b := by
  unfold push append
  split
  · split <;> simp [mem]
  · exact mem

theorem retry (h : History) (b : Batch) :
    let after := push h h.length b
    push after after.length b = after := by
  simp only [push, ↓reduceIte]
  unfold append
  split <;> simp_all

theorem race (h : History) (a b : Batch) (fresh : h.any (fun x => x.id == a.id) = false) :
    let winner := push h h.length a
    winner.length = h.length + 1 ∧ push winner h.length b = winner := by
  rw [published h a fresh]
  simp [push]

def flush (h : History) (todo : List Batch) : History :=
  todo.foldl (fun acc b => push acc acc.length b) h

theorem retains (todo : List Batch) (h : History) (x : Batch) (hx : x ∈ h) :
    x ∈ flush h todo := by
  induction todo generalizing h with
  | nil => exact hx
  | cons b rest ih => exact ih _ (stable h h.length b x hx)

theorem drained (todo : List Batch) (h : History) (id : Nat) (pending : id ∈ todo.map Batch.id) :
    id ∈ (flush h todo).map Batch.id := by
  induction todo generalizing h with
  | nil => simp at pending
  | cons b rest ih =>
    simp only [List.map_cons, List.mem_cons] at pending
    cases pending with
    | inr p => exact ih _ p
    | inl eq =>
      subst id
      have head : b.id ∈ (push h h.length b).map Batch.id := by
        unfold push append
        simp only [↓reduceIte]
        split
        · rename_i e
          simpa [List.mem_map] using e
        · simp
      obtain ⟨x, hx, ex⟩ := List.mem_map.mp head
      exact List.mem_map.mpr ⟨x, retains rest _ x hx, ex⟩

def follow (shared localLine : History) : History :=
  if localLine.all (fun b => shared.any (fun s => s.id == b.id)) then shared else localLine

/-- Once every segment has been offered successfully, the next pull on each
    replica with no additional local work fast-forwards to that exact line. -/
theorem caught_up (todo : List Batch) (h localLine : History)
    (origin : ∀ b ∈ localLine, b ∈ h ∨ b ∈ todo) :
    follow (flush h todo) localLine = flush h todo := by
  unfold follow
  apply ite_eq_left
  apply List.all_eq_true.mpr
  intro b mem
  apply List.any_eq_true.mpr
  simp only [beq_iff_eq]
  cases origin b mem with
  | inl old => exact ⟨b, retains todo h b old, rfl⟩
  | inr new => exact List.mem_map.mp (drained todo h b.id (List.mem_map_of_mem new))

end Exchange
