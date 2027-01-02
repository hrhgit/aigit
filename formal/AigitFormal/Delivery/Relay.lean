import AigitFormal.Delivery.Dispatch

/-!
An explicit card done on the former worker, after a successful handoff.
The destination is active and has recorded its own result. The sender's view
may still be the unclaimed offer. A sync copies the latest worker snapshot.
The active execution, generation, order and content revision identify the
observed target (mail.go: operation.seen). They do not identify the caller.

Track one outstanding request. Its original caller is ghost information:
the receiver gets the text and the target stamp, not AIGIT_CARD_EXECUTION.
A user without an execution number may still write a result from another
machine. A dispatched worker can report only from its own execution site.
-/
namespace Delivery.Relay

inductive Policy where
  | before | checked
  deriving DecidableEq

inductive Text where
  | current | stale | manual
  deriving DecidableEq, Repr

structure Stamp where
  generation : Nat
  order : Nat
  execution : Option Nat
  revision : Nat
  deriving DecidableEq, Repr

structure Request where
  seen : Stamp
  caller : Option Nat
  deriving DecidableEq, Repr

structure State where
  worker : Stamp
  seen : Stamp
  result : Option Text
  pending : Option Request := none
  deriving DecidableEq, Repr

def initial : State :=
  let offer := Dispatch.run {} [.claim 1, .move 1 2 0 0, .exited 1, .receive 2 1]
  let active := Dispatch.step offer (.claim 2)
  { worker := ⟨active.generation, active.order, some active.issued, 1⟩
    seen := ⟨offer.generation, offer.order, none, 0⟩
    result := some .current }

inductive Action where
  | sync | send (execution : Option Nat) | deliver | restart
  deriving DecidableEq, Repr

def receive (s : State) (q : Request) : State :=
  if q.seen = s.worker then
    let text := if q.caller.isSome then Text.stale else Text.manual
    if s.result = some text then s
    else { s with result := some text, worker.revision := s.worker.revision + 1 }
  else s

def step (policy : Policy) (s : State) : Action → State
  | .sync => { s with seen := s.worker }
  | .send caller =>
      if (policy = .checked ∧ caller.isSome) ∨ s.pending.isSome then s
      else { s with pending := some ⟨s.seen, caller⟩ }
  | .deliver =>
      match s.pending with
      | none => s
      | some q => { receive s q with pending := none }
  -- Restarting the same plan changes the execution stamp and keeps its result.
  | .restart => { s with worker.execution := s.worker.execution.map (· + 1) }

def run (policy : Policy) (xs : List Action) := xs.foldl (step policy) initial

private def schedules : Nat → List (List Action)
  | 0 => [[]]
  | n + 1 =>
    let choices : List Action := [.sync, .send (some 1), .send none, .deliver, .restart]
    [] :: choices.flatMap fun a => (schedules n).map (a :: ·)

def witness : List Action := [.sync, .send (some 1), .deliver]

/-- Among all 156 schedules of length 0 to 3, the old rule has exactly this
    shortest failure: fetching a *fresh* target stamp enables a stale writer. -/
theorem shortest_overwrite :
    (schedules 3).filter (fun xs => decide ((run .before xs).result = some .stale)) =
      [witness] := by decide

def Safe (s : State) : Prop :=
  s.result ≠ some .stale ∧ ∀ q, s.pending = some q → q.caller = none

theorem safe_step (s : State) (a : Action) (h : Safe s) : Safe (step .checked s a) := by
  obtain ⟨hr, hp⟩ := h
  cases a with
  | sync => exact ⟨hr, hp⟩
  | restart => exact ⟨hr, hp⟩
  | send caller =>
    cases caller <;> simp [Safe, step, hr]
    · split <;> simp [hr]
      exact hp
    · exact hp
  | deliver =>
    cases eq : s.pending with
    | none => simpa [step, eq, Safe] using hr
    | some q =>
      simp [Safe, step, eq, receive, hp q eq]
      split
      · split <;> simp [hr]
      · exact hr

/-- No number of syncs, restarts, retries or deliveries can turn the former
    executor's report into the current executor's result. -/
theorem no_overwrite (xs : List Action) : Safe (run .checked xs) := by
  suffices ∀ s, Safe s → Safe (xs.foldl (step .checked) s) from
    this initial (by simp [Safe, initial])
  induction xs with
  | nil => exact fun _ h => h
  | cons a _ ih => exact fun s h => ih _ (safe_step s a h)

theorem changed_target (s : State) (q : Request) (changed : q.seen ≠ s.worker) :
    receive s q = s := by simp [receive, changed]

def scenario : List Action := witness ++
  [.send none, .restart, .deliver, .sync, .send none, .deliver]

/-- An operator's first request is stale after a restart. The next one,
    based on the new state, must still reach the destination. -/
theorem manual_control :
    (run .checked (scenario.take 6)).result = some .current ∧
    (run .checked scenario).result = some .manual := by decide

end Delivery.Relay
