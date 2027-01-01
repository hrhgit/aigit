/-!
One dispatched card. Execution numbers name fresh successful starts. The
numeric order is ghost information: Go compares random execution IDs for
equality. Assume fresh IDs, nonwrapping counters and per-card atomic writes.
Directory and session match throughout, exercising the weakest executor check.
Move and stop requests carry generation and order, *not* execution. Order counts
relative advances of this card, abstracting the wall clock.

Stop is checked at the worker, including while it waits for the old process
to exit. A stop forwarded after publication is checked with its rewritten
stamp at the target. A cancellation before the target claims returns a
paused card to the source, while a failed transfer can be restarted there.

Each step projects a committed change of authority. Snapshots can be replayed.
Publishing requires observing process exit. An incoming claim requires a
verified checkout. Rejection and acceptance are mutually exclusive durable
outcomes at the destination. Waiting, restarting from persistent state and
observing acceptance at the source have no authority effects. The grants list
is an independent audit of rights to report results, not OS processes.
Relay.lean checks how the command reaches this model across machines.
-/
namespace Delivery.Dispatch

inductive Phase where
  | waiting | active | paused | stopping | offered | incoming | declined | cancelled
  deriving DecidableEq, Repr

structure Card where
  site : Nat := 1
  generation : Nat := 0
  order : Nat := 0
  issued : Nat := 0
  phase : Phase := .waiting
  peer : Nat := 0
  result : Option Nat := none
  grants : List (Nat × Nat) := []
  deriving DecidableEq, Repr

inductive Action where
  | claim (site : Nat)
  | restart (site token : Nat)
  | result (site token : Nat)
  | stop (site generation order : Nat)
  | resume (site : Nat)
  | move (site target generation order : Nat)
  | exited (site : Nat)
  | receive (target generation : Nat)
  | decline (target generation : Nat)
  | restore (target generation : Nat)
  deriving Repr

def revoke (s : Card) : Card :=
  { s with grants := s.grants.erase (s.site, s.issued) }

def grant (s : Card) : Card :=
  { s with phase := .active, issued := s.issued + 1, result := none,
           grants := (s.site, s.issued + 1) :: s.grants }

def step (s : Card) : Action → Card
  | .claim site =>
      if site = s.site ∧ (s.phase = .waiting ∨ s.phase = .incoming) then grant s else s
  | .restart site token =>
      if site = s.site ∧ s.phase = .active ∧ token = s.issued then grant (revoke s) else s
  | .result site token =>
      if site = s.site ∧ s.phase = .active ∧ token = s.issued then
        { s with result := some token }
      else s
  | .stop site generation order =>
      if site = s.site ∧ generation = s.generation ∧ order = s.order ∧
          (s.phase = .active ∨ s.phase = .stopping ∨ s.phase = .incoming ∨ s.phase = .waiting) then
        { revoke s with phase := if s.phase = .incoming then .cancelled else .paused,
                        order := s.order + 1 }
      else s
  | .resume site =>
      if site = s.site ∧ s.phase = .paused then
        { s with phase := .waiting, order := s.order + 1, result := none }
      else s
  | .move site target generation order =>
      if site = s.site ∧ target ≠ site ∧ s.phase = .active ∧
          generation = s.generation ∧ order = s.order then
        { revoke s with phase := .stopping, peer := target, order := s.order + 1 }
      else s
  | .exited site =>
      if site = s.site ∧ s.phase = .stopping then
        { s with phase := .offered, site := s.peer, peer := site, generation := s.generation + 1,
                 order := s.order + 1, result := none }
      else s
  | .receive target generation =>
      if target = s.site ∧ generation = s.generation ∧ s.phase = .offered then
        { s with phase := .incoming }
      else s
  | .decline target generation =>
      if target = s.site ∧ generation = s.generation ∧ s.phase = .incoming then
        { s with phase := .declined }
      else s
  | .restore target generation =>
      if target = s.site ∧ generation = s.generation ∧
          (s.phase = .declined ∨ s.phase = .cancelled) then
        -- The source can be started again only with a new execution ID.
        { s with phase := if s.phase = .cancelled then .paused else .waiting,
                 site := s.peer, peer := target, generation := s.generation + 1, order := s.order + 1 }
      else s

def run (s : Card) (xs : List Action) := xs.foldl step s

theorem monotone (s : Card) (xs : List Action) :
    s.issued ≤ (run s xs).issued ∧ s.generation ≤ (run s xs).generation ∧
    s.order ≤ (run s xs).order := by
  induction xs generalizing s with
  | nil => simp [run]
  | cons a xs ih =>
    have h : s.issued ≤ (step s a).issued ∧ s.generation ≤ (step s a).generation ∧
        s.order ≤ (step s a).order := by
      cases a <;> simp only [step] <;> split <;> simp [grant, revoke]
    obtain ⟨hi, hg, ho⟩ := ih (step s a)
    exact ⟨Nat.le_trans h.1 hi, Nat.le_trans h.2.1 hg, Nat.le_trans h.2.2 ho⟩

theorem stale_result (s : Card) (xs : List Action) (site token : Nat) (past : token < s.issued) :
    step (run s xs) (.result site token) = run s xs := by
  have h := Nat.ne_of_lt (Nat.lt_of_lt_of_le past (monotone s xs).1)
  simp [step, h]

theorem stale_move (s : Card) (xs : List Action) (site target generation order : Nat)
    (old : generation < s.generation ∨ order < s.order) :
    step (run s xs) (.move site target generation order) = run s xs := by
  obtain ⟨_, hg, ho⟩ := monotone s xs
  rcases old with h | h
  · simp [step, Nat.ne_of_lt (Nat.lt_of_lt_of_le h hg)]
  · simp [step, Nat.ne_of_lt (Nat.lt_of_lt_of_le h ho)]

theorem stale_stop (s : Card) (xs : List Action) (site generation order : Nat)
    (old : generation < s.generation ∨ order < s.order) :
    step (run s xs) (.stop site generation order) = run s xs := by
  obtain ⟨_, hg, ho⟩ := monotone s xs
  rcases old with h | h
  · simp [step, Nat.ne_of_lt (Nat.lt_of_lt_of_le h hg)]
  · simp [step, Nat.ne_of_lt (Nat.lt_of_lt_of_le h ho)]

/-- The stop supersedes the saved move. A late exit and the corresponding
    transfer do not start the target or change the cancelled state. -/
theorem stop_during_move (s : Card) (target : Nat) (busy : s.phase = .stopping) :
    let cancelled := step s (.stop s.site s.generation s.order)
    cancelled.phase = .paused ∧
    run cancelled [.exited s.site, .receive target (s.generation + 1), .claim target] = cancelled := by
  simp [step, busy, run, revoke]

def Accounted (s : Card) : Prop :=
  s.grants = if s.phase = .active then [(s.site, s.issued)] else []

theorem accounted_step (s : Card) (a : Action) (h : Accounted s) : Accounted (step s a) := by
  unfold Accounted at *
  cases a <;> simp only [step] <;> split <;> simp_all [grant, revoke]
  · rename_i hclaim
    rcases hclaim.2 with waiting | incoming <;> simp [*]
  · rename_i hstop
    rcases hstop.2.2.2 with active | stopping | incoming | waiting <;> simp [*]
  · rename_i hrestore
    rcases hrestore.2.2 with declined | cancelled <;> simp [*]

theorem accounted (xs : List Action) : Accounted (run {} xs) := by
  have aux (ys : List Action) (s : Card) (h : Accounted s) : Accounted (run s ys) := by
    induction ys generalizing s with
    | nil => exact h
    | cons a ys ih => exact ih _ (accounted_step s a h)
  exact aux xs {} rfl

theorem one_executor (xs : List Action) : (run {} xs).grants.length ≤ 1 := by
  rw [accounted xs]
  split <;> simp

/-- Only a new generation can become offered again. -/
def Consumed (generation : Nat) (s : Card) : Prop :=
  generation ≤ s.generation ∧ (generation = s.generation → s.phase ≠ .offered)

theorem replay_ignored (s : Card) (xs : List Action) (target generation : Nat)
    (seen : Consumed generation s) :
    step (run s xs) (.receive target generation) = run s xs := by
  induction xs generalizing s with
  | nil =>
    simp only [run, List.foldl_nil, step]
    exact ite_eq_right fun h => seen.2 h.2.1 h.2.2
  | cons a xs ih =>
    apply ih (step s a)
    unfold Consumed at *
    cases a <;> simp only [step] <;> split <;> simp_all [grant, revoke]
    · split <;> simp
    · omega
    · constructor
      · omega
      · intro impossible
        omega

theorem stop_before_claim :
    let s := run {} [.claim 1, .move 1 2 0 0, .exited 1, .receive 2 1, .stop 2 1 2,
                     .claim 2, .restore 2 1, .claim 1]
    s.site = 1 ∧ s.phase = .paused ∧ s.grants = [] ∧ s.issued = 1 := by decide

/-- A refusal can return authority to the original machine only after it has
    issued a fresh execution. Replaying the refused offer cannot revive it. -/
theorem refused_offer :
    let s := run {} [.claim 1, .move 1 2 0 0, .exited 1, .receive 2 1, .decline 2 1,
                     .restore 2 1, .claim 1]
    s.generation = 2 ∧ s.grants = [(1, 2)] ∧ step s (.receive 2 1) = s ∧
    step s (.result 1 1) = s := by decide

def roundTrip : List Action :=
  [.claim 1, .move 1 2 0 0, .exited 1, .receive 2 1, .claim 2,
   .move 2 1 1 2, .exited 2, .receive 1 2, .claim 1]

theorem round_trip_isolated :
    let s := run {} roundTrip
    s.site = 1 ∧ s.grants = [(1, 3)] ∧ step s (.result 1 1) = s ∧
    step s (.move 1 2 0 0) = s ∧ step s (.receive 1 2) = s := by decide

/-- A restart replaces the execution without a new instruction. A queued
    command addresses that instruction and can still move the card. -/
theorem same_order_restart :
    let s := run {} [.claim 1, .restart 1 1]
    s.issued = 2 ∧ step s (.result 1 1) = s ∧ (step s (.move 1 2 0 0)).phase = .stopping := by
  decide

end Delivery.Dispatch
