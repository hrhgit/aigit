/-!
One whole, directed todo for root A in a shared directory. Peers can start
while A's adapter still holds its reply. Even the key, text, recipient and
creation time of a replacement may coincide. A put denotes an actual insertion
or replacement. Reasserting the same note without withdrawing it leaves the
old note in place and is a stutter. A fresh number names a pending
hook ticket (or an outstanding wake under the directory wake lock). We assume
outstanding tickets are distinct. A receipt confirms the native write only.
The model projects successful, released and invalidated claims. It makes no
assumption about elapsed time, process scheduling or whether a model read it.
-/
namespace Delivery.Inbox

structure Box where
  alive : Bool := true
  peer : Bool := false
  waiting : Bool := false
  epoch : Nat := 0
  issued : Nat := 0
  pending : Option (Nat × Nat) := none
  deriving DecidableEq, Repr

inductive Action where
  | put | withdraw | peerStart | endSession | reopen | pick
  | confirm (ticket : Nat)
  | release (ticket : Nat)
  deriving Repr

def matchesTicket (s : Box) (ticket : Nat) :=
  s.pending = some (ticket, s.epoch)

instance (s : Box) (t : Nat) : Decidable (matchesTicket s t) :=
  inferInstanceAs (Decidable (s.pending = some (t, s.epoch)))

def step (s : Box) : Action → Box
  | .put => { s with waiting := true, pending := none }
  | .withdraw => { s with waiting := false, pending := none }
  | .peerStart => { s with peer := true }
  | .endSession => { s with alive := false, epoch := s.epoch + 1, pending := none }
  | .reopen => { s with alive := true }
  | .pick =>
      if s.alive && s.waiting && s.pending.isNone then
        { s with issued := s.issued + 1, pending := some (s.issued + 1, s.epoch) }
      else s
  | .confirm t =>
      if matchesTicket s t then { s with pending := none, waiting := false } else s
  | .release t => if matchesTicket s t then { s with pending := none } else s

def run (s : Box) (xs : List Action) := xs.foldl step s

/-- Even a replacement that looks identical cannot acquire the old ticket. -/
theorem retired (s : Box) (xs : List Action) (t : Nat)
    (past : t ≤ s.issued) (gone : ¬ matchesTicket s t) :
    ¬ matchesTicket (run s xs) t := by
  induction xs generalizing s with
  | nil => exact gone
  | cons a xs ih =>
    apply ih (step s a)
    · cases a <;> simp only [step] <;> try split
      all_goals simp_all <;> omega
    · cases a <;> simp only [step] <;> try split
      all_goals simp_all [matchesTicket] <;> omega

theorem stale_receipt (s : Box) (xs : List Action) (t : Nat) (past : t ≤ s.issued) :
    let b := run (step s .put) xs
    step b (.confirm t) = b ∧ step b (.release t) = b := by
  have gone := retired (step s .put) xs t past (by simp [matchesTicket, step])
  exact ⟨ite_eq_right gone, ite_eq_right gone⟩

theorem old_session (s : Box) (xs : List Action) (t : Nat) (past : t ≤ s.issued) :
    let b := run (step s .endSession) xs
    step b (.confirm t) = b := by
  have gone := retired (step s .endSession) xs t past (by simp [matchesTicket, step])
  exact ite_eq_right gone

theorem peer_preserves_receipt (s : Box) (t : Nat) (valid : matchesTicket s t) :
    matchesTicket (step s .peerStart) t ∧
    step (step s .peerStart) (.confirm t) = step (step s (.confirm t)) .peerStart ∧
    (step (step s .peerStart) (.confirm t)).waiting = false := by
  simp [step, matchesTicket] at *
  simp [valid]

theorem lost_retry (s : Box) (t : Nat) (live : s.alive = true) (waiting : s.waiting = true)
    (valid : matchesTicket s t) :
    let b := step (step s (.release t)) .pick
    b.waiting = true ∧ matchesTicket b (s.issued + 1) := by
  simp [step, valid, live, waiting]
  rfl

/-- Crash on either side of the host write, before the local receipt. The
    second component counts host observations, hidden from local recovery. -/
def crash (s : Box) (written : Bool) : Box × Nat :=
  (step s (.release s.issued), if written then 1 else 0)

def sending : Box := run {} [.put, .pick]

theorem indistinguishable :
    (crash sending false).1 = (crash sending true).1 ∧
    (crash sending false).1.waiting = true ∧
    (crash sending false).2 = 0 ∧ (crash sending true).2 = 1 := by decide

/-- Even if every further send succeeds, no strategy choosing its total
    number of further sends solely from the recovered state guarantees both
    at least one delivery and at most one delivery. -/
theorem no_exactly_once (more : Box → Nat) :
    ¬ ∀ written : Bool, let (localState, copies) := crash sending written
                       1 ≤ copies + more localState ∧ copies + more localState ≤ 1 := by
  intro guarantee
  have missed := guarantee false
  have repeated := guarantee true
  simp only [crash, Bool.false_eq_true, ↓reduceIte] at missed repeated
  omega

end Delivery.Inbox
