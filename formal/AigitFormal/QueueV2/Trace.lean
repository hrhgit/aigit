import AigitFormal.QueueV2.Model

/-!
# Labeled `QueueV2` traces for checking the real kernel against the model

Every entry carries its number (`E.id`), and `LState` also tracks every observable outcome
(landed, rejected by hook, rejected after `MAX` main moves, dropped before any ask, canceled,
final `attempts`, alarms raised, kernel `reask`s and `waiting` events). The outside picks
entries by number, as the core does.

`stepL_world` proves that one step of the labeled queue is one step of `QueueV2.world`, with
no further premise: the queue is the model's queue itself.
-/

namespace QueueV2

/-- State of the labeled queue. -/
structure LState where
  q             : List E := []
  landed        : List Nat := []
  rejectedHook  : List Nat := []
  rejectedMoved : List Nat := []
  /-- Left before any hook was asked (`Ans.drop`). -/
  dropped       : List Nat := []
  canceled      : List Nat := []
  /-- Final `attempts` recorded for every entry that has left the queue. -/
  doneAttempts  : List (Nat × Nat) := []
  /-- Every id that has ever raised a `queue_alarm` (at most once each). -/
  alarmed       : List Nat := []
  /-- Cumulative ids put back in line by the kernel fallback (`reask: true`). -/
  reasked       : List Nat := []
  /-- Cumulative ids answered `pending` (`waiting` events). -/
  waited        : List Nat := []
deriving Repr

/-- External inputs for one step, naming entries by id. -/
structure StepAct where
  cancels  : List Nat := []
  retries  : List Nat := []
  replaces : List Nat := []
  arrivals : Nat := 0
  ans      : Ans := .allow
  moved    : Bool := false
deriving Repr

/-- Cancel entries whose ids are in `ids`. -/
def cancelL (ids : List Nat) (s : LState) : LState :=
  let removed := s.q.filter (fun e => ids.contains e.id)
  let kept    := s.q.filter (fun e => !ids.contains e.id)
  { s with
    q            := kept
    canceled     := s.canceled ++ removed.map (·.id)
    doneAttempts := s.doneAttempts ++ removed.map (fun e => (e.id, e.a)) }

/-- Apply outside retries and in-place replacements to one entry, by its number. -/
def adjEntry (retries replaces : List Nat) (e : E) : E :=
  replaced (replaces.contains e.id) (retried (retries.contains e.id) e)

/-- Apply outside retries and in-place replacements across the queue. -/
def adjL (retries replaces : List Nat) (s : LState) : LState :=
  { s with q := s.q.map (adjEntry retries replaces) }

/-- A freshly enqueued entry, number `id`. -/
def freshEntry (id : Nat) : E := ⟨id, false, 0, 0, 0, 0, 0⟩

/-- `n` newly arrived entries numbered from `fresh`. -/
def freshEntries : Nat → Nat → List E
  | _, 0 => []
  | fresh, n + 1 => freshEntry fresh :: freshEntries (fresh + 1) n

/-- Append `n` newly arrived entries to the back of the queue. -/
def arriveL (fresh n : Nat) (s : LState) : LState × Nat :=
  ({ s with q := s.q ++ freshEntries fresh n }, fresh + n)

/-- One tick passes: every entry ages, alarms fire once at `T`, and waiting entries
count down towards `reask` (`t : 1 → 0` emits a `reask`). -/
def tickL (c : Cfg) (s : LState) : LState :=
  let newAlarms := s.q.filterMap (fun e =>
    if e.al == 0 && decide (0 < (tk c e).al) then some e.id else none)
  let newReasks := s.q.filterMap (fun e =>
    if c.reask && e.t == 1 then some e.id else none)
  { s with
    q       := tick c s.q
    alarmed := s.alarmed ++ newAlarms
    reasked := s.reasked ++ newReasks }

/-- Result of asking about the first queued entry in a labeled queue. -/
structure AskRes where
  q             : List E
  landed        : List Nat := []
  rejectedHook  : List Nat := []
  rejectedMoved : List Nat := []
  dropped       : List Nat := []
  doneAttempts  : List (Nat × Nat) := []
  waited        : List Nat := []

/-- Ask about the first queued (`t = 0`) entry, recording what happened to its id. -/
def askQ (c : Cfg) (ans : Ans) (moved : Bool) : List E → AskRes
  | [] => { q := [] }
  | e :: es =>
    if e.t = 0 then
      match ans with
      | .deny =>
        { q := es, rejectedHook := [e.id], doneAttempts := [(e.id, e.a + 1)] }
      | .drop =>
        { q := es, dropped := [e.id], doneAttempts := [(e.id, e.a)] }
      | .allow =>
        if moved then
          if c.MAX ≤ e.a + 1 then
            { q := es, rejectedMoved := [e.id], doneAttempts := [(e.id, e.a + 1)] }
          else
            { q := { e with a := e.a + 1 } :: es }
        else
          { q := es, landed := [e.id], doneAttempts := [(e.id, e.a + 1)] }
      | .pending =>
        { q := { e with p := e.p + 1, a := e.a + 1, t := c.R + 1 } :: es, waited := [e.id] }
    else
      let r := askQ c ans moved es
      { r with q := e :: r.q }

/-- One ask on `LState`. -/
def askL (c : Cfg) (ans : Ans) (moved : Bool) (s : LState) : LState :=
  let r := askQ c ans moved s.q
  { s with
    q             := r.q
    landed        := s.landed ++ r.landed
    rejectedHook  := s.rejectedHook ++ r.rejectedHook
    rejectedMoved := s.rejectedMoved ++ r.rejectedMoved
    dropped       := s.dropped ++ r.dropped
    doneAttempts  := s.doneAttempts ++ r.doneAttempts
    waited        := s.waited ++ r.waited }

/-- One full step of the labeled queue, mirroring `QueueV2.world`:
cancels, retries and replacements, arrivals, tick (alarm + reask), then one ask. -/
def stepL (c : Cfg) (act : StepAct) (s : LState) (fresh : Nat) : LState × Nat :=
  let s1 := cancelL act.cancels s
  let s2 := adjL act.retries act.replaces s1
  let (s3, fresh') := arriveL fresh act.arrivals s2
  let s4 := tickL c s3
  let s5 := askL c act.ans act.moved s4
  (s5, fresh')

/-! ## A labeled step is a step of the model -/

theorem askQ_q (c : Cfg) (ans : Ans) (moved : Bool) :
    ∀ q : List E, (askQ c ans moved q).q = ask c ans moved q
  | [] => rfl
  | e :: es => by
    simp only [askQ, ask]
    split
    · cases ans with
      | deny => simp [outcome]
      | drop => simp [outcome]
      | allow =>
        cases moved with
        | false => simp [outcome]
        | true =>
          by_cases hM : c.MAX ≤ e.a + 1 <;> simp [outcome, hM]
      | pending => simp [outcome]
    · simp [askQ_q c ans moved es]

/-- The world `act` is at step 0, arrivals numbered from `fresh`: the outside picks entries by
their number. -/
def StepAct.toEnv (act : StepAct) (fresh : Nat) : Env where
  ans      := fun _ => act.ans
  moved    := fun _ => act.moved
  cancel   := fun _ e => act.cancels.contains e.id
  retry    := fun _ e => act.retries.contains e.id
  replace  := fun _ e => act.replaces.contains e.id
  arrivals := fun _ => freshEntries fresh act.arrivals

/-- One labeled step is literally one step of `QueueV2.world`. -/
theorem stepL_world (c : Cfg) (act : StepAct) (s : LState) (fresh : Nat) :
    (stepL c act s fresh).1.q = world c (act.toEnv fresh) 0 s.q := by
  simp only [stepL, askL, askQ_q, tickL, arriveL, adjL, cancelL]
  rfl

/-- New arrivals are what `EnvOk` asks of them: not the target, no age, no alarm. -/
theorem freshEntries_ok : ∀ fresh n, ∀ e ∈ freshEntries fresh n,
    e.target = false ∧ e.age = 0 ∧ e.al = 0
  | _, 0 => by simp [freshEntries]
  | fresh, n + 1 => by
    intro e he
    simp only [freshEntries, List.mem_cons] at he
    rcases he with rfl | he
    · simp [freshEntry]
    · exact freshEntries_ok (fresh + 1) n e he

end QueueV2
