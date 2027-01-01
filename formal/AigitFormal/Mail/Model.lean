/-!
A message selected for a hook is still waiting until Send commits an attempt.
An attempt number is unique for the lifetime of outstanding replies. A negative
observation belongs to the attempt observed, even if checking it took a while.
A positive acknowledgement describes what actually reached the host.
-/
namespace Mail

inductive State where
  | waiting
  | sending (ticket : Nat) (uncertain withdrawn : Bool)
  | dropped
  | delivered
  deriving DecidableEq, Repr

inductive Event where
  | send (ticket : Nat)
  | doubt (ticket : Nat)
  | ack (ticket : Nat) (ok : Bool)
  | recall
  deriving DecidableEq, Repr

def retire : State → State
  | .waiting => .dropped
  | .sending t u _ => .sending t u true
  | s => s

def retired : State → Bool
  | .waiting => false
  | .sending _ _ gone => gone
  | _ => true

/-- A hook refusal or a negative search through history can put a message
    back in the queue. A missing answer alone cannot. -/
def advance (s : State) (e : Event) : State :=
  match e, s with
  | .recall, _ => retire s
  | .send t, .waiting => .sending t false false
  | .doubt t, .sending current _ gone => if t = current then .sending t true gone else s
  | .ack t ok, .sending current _ gone =>
    if t ≠ current then s else if ok then .delivered else if gone then .dropped else .waiting
  | _, _ => s

theorem retired_step (s : State) (e : Event) (h : retired s = true) :
    retired (advance s e) = true := by
  cases s <;> cases e <;> simp only [retired] at h <;> try contradiction
  all_goals simp only [advance, retire, apply_ite retired] <;> simp_all [retired]

theorem late_observation (t now : Nat) (u gone ok : Bool) (late : t ≠ now) :
    let s := State.sending now u gone
    advance s (.ack t ok) = s ∧ advance s (.doubt t) = s := by
  simp [advance, late]

theorem unsure_waits (t new : Nat) (gone : Bool) :
    advance (.sending t true gone) (.send new) = .sending t true gone := by rfl

/-- A retry of the very same hook reads back its previous output. It does
    not open a new send. Consider one hook route, with room for the batch. -/
def replayed (includeUnsure : Bool) (t : Nat) : State → Bool
  | .sending ticket unsure _ => t == ticket && (!unsure || includeUnsure)
  | _ => false

theorem unsure_omitted (t : Nat) :
    let s := State.sending t true false
    replayed false t s = false ∧ advance s (.ack t true) = .delivered := by
  simp [replayed, advance]

theorem receipt_matches_replay (s : State) (t : Nat) :
    advance s (.ack t true) ≠ s ↔ replayed true t s = true := by
  cases s with
  | sending ticket u gone => by_cases h : t = ticket <;> simp [advance, replayed, h]
  | _ => simp [advance, replayed]

theorem withdrawal_result (t : Nat) (u ok : Bool) :
    advance (retire (.sending t u false)) (.ack t ok) =
      if ok then .delivered else .dropped := by simp [advance, retire]

/-- The old and new messages have the same sender, key, session and actor.
    The save and return points expose the order inside Accept. No other
    command can run while Accept holds the book lock. A crash drops the lock.
    A durable record survives in full or is absent (see TestBatchCut). -/
structure Book where
  old : State := .waiting
  fresh : Option State := none
  locked : Bool := false
  replied : Bool := false
  deriving DecidableEq, Repr

inductive Op where
  | save | finish | crash | retry | event (e : Event)
  deriving DecidableEq, Repr

def save (together : Bool) (s : Book) : Book :=
  { s with old := if together then retire s.old else s.old, fresh := some .waiting,
           locked := true }

def finish (together : Bool) (s : Book) : Book :=
  { s with old := if together then s.old else retire s.old, locked := false, replied := true }

/-- Retry reuses the stored result if the request ID already exists. -/
def step (together : Bool) (s : Book) (op : Op) : Book :=
  match op with
  | .crash => { s with locked := false }
  | .finish => if s.locked then finish together s else s
  | .save => if s.locked || s.fresh.isSome then s else save together s
  | .retry => if s.locked then s else if s.fresh.isSome then { s with replied := true }
              else finish together (save together s)
  | .event e =>
    let fresh := if e = .recall then s.fresh else s.fresh.map (advance · e)
    if s.locked then s else { s with old := advance s.old e, fresh }

def run (together : Bool) (ops : List Op) := ops.foldl (step together) {}

/-- Safety is required even before a caller gets a reply or retries. -/
theorem replaced_forever (ops : List Op) :
    (run true ops).fresh.isSome = true → retired (run true ops).old = true := by
  suffices keep : ∀ (s : Book), (s.fresh.isSome = true → retired s.old = true) →
      let final := ops.foldl (step true) s
      final.fresh.isSome = true → retired final.old = true from keep {} (by simp)
  induction ops with
  | nil => exact fun _ h => h
  | cons op ops ih =>
    intro s h
    apply ih (step true s op)
    have r : ∀ x, retired (retire x) = true := by intro x; cases x <;> rfl
    cases op <;> simp only [step] <;> repeat' first | split | simp_all [save, finish]
    all_goals exact fun a => retired_step _ _ (h a)

end Mail
