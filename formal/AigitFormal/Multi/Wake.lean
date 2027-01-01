import Std

/-!
One durable, monotone sequence per source. A receipt covers a prefix, or a
replaceable snapshot. A serial worker reads only on demand. A delayed signal
can be in flight even while the consumer is locally asleep. A detected break
discards uncommitted work, never the applied cursor. Failed attempts stutter.
-/
namespace Multi.Wake

structure State where
  revision : Nat := 0
  observed : Nat := 0
  applied : Nat := 0
  subscribed : Bool := false
  pending : Bool := false  -- a signal in transit, invisible to the receiver
  dirty : Bool := false    -- a latched request to read
  deriving DecidableEq, Repr

inductive Action where
  | publish | disconnect | deliver | serve | idle
  deriving DecidableEq, Repr

/-- One enabled operation per turn. Finishing a read never clears a wake. -/
def serve (s : State) : State :=
  if !s.subscribed then { s with subscribed := true, dirty := true }
  else if s.applied < s.observed then { s with applied := s.observed }
  else if s.dirty then
    { s with observed := s.revision, dirty := false, pending := false }
  else s

def step (s : State) : Action → State
  | .publish => { s with revision := s.revision + 1, pending := s.subscribed }
  | .disconnect =>
      { s with subscribed := false, pending := false, dirty := false, observed := s.applied }
  | .deliver => if s.pending then { s with pending := false, dirty := true } else s
  | .serve => serve s
  | .idle => s

def run (s : State) (xs : List Action) := xs.foldl step s

def Valid (s : State) : Prop :=
  s.applied ≤ s.observed ∧ s.observed ≤ s.revision ∧
    (s.subscribed = true → s.pending = false → s.dirty = false → s.observed = s.revision)

def Asleep (s : State) : Prop :=
  s.subscribed = true ∧ s.dirty = false ∧ s.applied = s.observed

theorem preserves (s : State) (a : Action) (ok : Valid s) :
    Valid (step s a) ∧ s.revision ≤ (step s a).revision ∧ s.applied ≤ (step s a).applied := by
  rcases ok with ⟨lo, hi, quiet⟩
  cases a <;> simp only [step, serve] <;> repeat' split
  all_goals simp [Valid] at * <;> grind

theorem valid_run (s : State) (xs : List Action) (ok : Valid s) : Valid (run s xs) := by
  induction xs generalizing s with
  | nil => exact ok
  | cons a _ ih => exact ih _ (preserves s a ok).1

/-- Sleeping is a local decision. Any lag then has an outstanding signal. -/
theorem asleep_or_in_transit (s : State) (ok : Valid s) (sleep : Asleep s) :
    s.applied = s.revision ∨ s.pending = true := by
  cases h : s.pending
  · exact .inl (sleep.2.2.trans (ok.2.2 sleep.1 h sleep.2.1))
  · exact .inr rfl

theorem finish_keeps_wake (s : State) (up : s.subscribed = true)
    (busy : s.applied < s.observed) : (serve s).dirty = s.dirty ∧
    (serve s).pending = s.pending ∧ (serve s).applied = s.observed := by
  simp [serve, up, busy]

theorem reconnect (s : State) (ok : Valid s) :
    (run s [.disconnect, .serve, .serve, .serve]).applied = s.revision := by
  simp [run, step, serve]
  unfold Valid at ok
  split <;> simp_all <;> omega

/-- Time-indexed traces. Fairness is about chances to deliver/serve, never
    about what revision is read or whether the receiver has caught up. -/
def trace (init : State) (plan : Nat → Action) : Nat → State
  | 0 => init
  | n+1 => step (trace init plan n) (plan n)

def NeedsService (s : State) : Prop :=
  s.subscribed = false ∨ s.applied < s.observed ∨ s.dirty = true

def FairFrom (init : State) (plan : Nat → Action) (start : Nat) : Prop :=
  ∀ n ≥ start, let s := trace init plan n
    plan n ≠ .disconnect ∧
    (NeedsService s → ∃ k ≥ n, plan k = .serve) ∧
    (s.pending = true → s.dirty = false → ∃ k ≥ n, plan k = .deliver)

theorem trace_valid (init : State) (plan : Nat → Action) (ok : Valid init) (n : Nat) :
    Valid (trace init plan n) := by
  induction n with
  | zero => exact ok
  | succ n ih => exact (preserves _ (plan n) ih).1

theorem monotone (init : State) (plan : Nat → Action) (ok : Valid init)
    {i j : Nat} (le : i ≤ j) :
    (trace init plan i).revision ≤ (trace init plan j).revision ∧
    (trace init plan i).applied ≤ (trace init plan j).applied := by
  induction le with
  | refl => exact ⟨Nat.le_refl _, Nat.le_refl _⟩
  | @step j _ ih =>
    have h := (preserves _ (plan j) (trace_valid init plan ok j)).2
    exact ⟨Nat.le_trans ih.1 h.1, Nat.le_trans ih.2 h.2⟩

/-- For a fixed published revision: register, await notification, finish
    older work, read, apply. Fresh publications cannot force a restart. -/
def rank (v : Nat) (s : State) : Nat :=
  if v ≤ s.applied then 0
  else if !s.subscribed then 5
  else if v ≤ s.observed then 1
  else if !s.dirty then 4
  else if s.applied < s.observed then 3 else 2

theorem nonincreasing (v : Nat) (s : State) (a : Action) (ok : Valid s)
    (live : a ≠ .disconnect) (published : v ≤ s.revision) :
    rank v (step s a) ≤ rank v s := by
  cases a <;> simp only [step, serve] <;> simp_all [Valid, rank] <;> grind

theorem progress (v : Nat) (s : State) (ok : Valid s) (published : v ≤ s.revision)
    (behind : s.applied < v) :
    (rank v s = 4 ∧ s.pending = true ∧ s.dirty = false ∧ rank v (step s .deliver) < 4) ∨
    (rank v s ≠ 4 ∧ NeedsService s ∧ rank v (serve s) < rank v s) := by
  unfold Valid at ok
  simp only [rank, NeedsService, step, serve]
  grind

/-- Even an unbounded stream of later changes cannot starve a fixed prefix.
    The link may have failed any number of times before start. -/
theorem catches_every_revision (init : State) (plan : Nat → Action) (ok : Valid init)
    (start : Nat) (fair : FairFrom init plan start) (publishedAt : Nat) :
    ∃ n ≥ publishedAt, ∀ k ≥ n,
      (trace init plan publishedAt).revision ≤ (trace init plan k).applied := by
  let r := trace init plan
  let v := (r publishedAt).revision
  let first := max start publishedAt
  have issued (i : Nat) (hi : first ≤ i) : v ≤ (r i).revision :=
    (monotone init plan ok (Nat.le_trans (Nat.le_max_right _ _) hi)).1
  have link (i : Nat) (hi : first ≤ i) := fair i (Nat.le_trans (Nat.le_max_left _ _) hi)
  have down {i j : Nat} (hi : first ≤ i) (le : i ≤ j) : rank v (r j) ≤ rank v (r i) := by
    induction le with
    | refl => exact Nat.le_refl _
    | @step j hij ih =>
      have hj := Nat.le_trans hi hij
      exact Nat.le_trans (nonincreasing v _ (plan j) (trace_valid init plan ok j)
        (link j hj).1 (issued j hj)) ih
  have advance (i : Nat) (hi : first ≤ i) (behind : (r i).applied < v) :
      ∃ j ≥ first, rank v (r j) < rank v (r i) := by
    have dichotomy (j : Nat) (h : first ≤ j) (late : (r j).applied < v) :=
      progress v (r j) (trace_valid init plan ok j) (issued j h) late
    obtain ⟨j, ij, act⟩ : ∃ j ≥ i, plan j = (if rank v (r i) = 4 then .deliver else .serve) := by
      rcases dichotomy i hi behind with ⟨eq, pending, clean, _⟩ | ⟨ne, work, _⟩
      · rw [ite_eq_left eq]
        exact (link i hi).2.2 pending clean
      · rw [ite_eq_right ne]
        exact (link i hi).2.1 work
    have hj := Nat.le_trans hi ij
    rcases Nat.lt_or_eq_of_le (down hi ij) with lower | same
    · exact ⟨j, hj, lower⟩
    have late : (r j).applied < v := by
      unfold rank at same
      grind
    refine ⟨j+1, Nat.le.step hj, ?_⟩
    change rank v (step (r j) (plan j)) < _
    rw [act, ← same]
    rcases dichotomy j hj late with ⟨eq, _, _, lt⟩ | ⟨ne, _, lt⟩
    · rw [eq, ite_eq_left rfl]
      exact lt
    · rw [ite_eq_right ne]
      exact lt
  have reach : ∀ bound i, first ≤ i → rank v (r i) ≤ bound →
      ∃ n ≥ first, v ≤ (r n).applied := by
    intro bound
    induction bound using Nat.strongRecOn with
    | ind bound ih =>
      intro i hi rankBound
      by_cases caught : v ≤ (r i).applied
      · exact ⟨i, hi, caught⟩
      obtain ⟨j, hj, lower⟩ := advance i hi (Nat.lt_of_not_ge caught)
      exact ih _ (Nat.lt_of_lt_of_le lower rankBound) j hj (Nat.le_refl _)
  obtain ⟨n, hn, caught⟩ := reach _ first (Nat.le_refl _) (Nat.le_refl _)
  exact ⟨n, Nat.le_trans (Nat.le_max_right _ _) hn,
    fun _ h => Nat.le_trans caught (monotone init plan ok h).2⟩

def queries (s : State) : List Action → Nat
  | [] => 0
  | a :: rest =>
    (if a = .serve ∧ s.subscribed ∧ s.observed ≤ s.applied ∧ s.dirty then 1 else 0) +
      queries (step s a) rest

/-- No timer, configuration change, missing transfer or local task is due.
    Even scheduling the worker repeatedly causes zero discovery reads. -/
theorem quiet_cost (s : State) (sleep : Asleep s) (clear : s.pending = false)
    (xs : List Action) (stable : .publish ∉ xs) (link : .disconnect ∉ xs) :
    queries s xs = 0 ∧ run s xs = s := by
  induction xs with
  | nil => exact ⟨rfl, rfl⟩
  | cons a xs ih =>
    simp only [List.mem_cons, not_or] at stable link
    have fixed : step s a = s := by
      cases a <;> simp_all [step, serve, Asleep]
    have next := ih stable.2 link.2
    change _ ∧ run (step s a) xs = s
    simp [queries, sleep.2.1, fixed, next]

/-- A fully caught-up, subscribed consumer. -/
def idleAt (n : Nat) : State := ⟨n, n, n, true, false, false⟩

theorem idle_fair (n : Nat) : FairFrom (idleAt n) (fun _ => .idle) 0 := by
  intro i hi
  clear hi
  have eq : trace (idleAt n) (fun _ => .idle) i = idleAt n := by
    induction i with
    | zero => rfl
    | succ i ih => exact ih
  simp only [eq]
  simp [NeedsService, idleAt]

/-- An update between read and commit, followed by a burst while waiting. -/
theorem burst (n : Nat) :
    let xs := [.publish, .deliver, .serve, .publish, .deliver, .serve,
      .publish, .publish, .serve, .serve]
    run (idleAt n) xs = idleAt (n + 4) ∧ queries (idleAt n) xs = 2 := by
  simp [queries, run, step, serve, idleAt]
  split <;> omega

def lost (n : Nat) : State := { step (idleAt n) .publish with pending := false }

/-- A read followed by a registration that does not reconcile. A silent
    loss has the same visible outcome. -/
theorem missed_last_change (n : Nat) :
    let snapshot := { idleAt n with subscribed := false }
    let late := { step snapshot .publish with subscribed := true }
    late = lost n ∧ Asleep late ∧ late.applied < late.revision := by
  simp [Asleep, lost, idleAt, step]

theorem silent_loss (n : Nat) (xs : List Action) (noMore : .publish ∉ xs)
    (link : .disconnect ∉ xs) :
    queries (lost n) xs = 0 ∧ (run (lost n) xs).applied < (run (lost n) xs).revision := by
  have h := quiet_cost (lost n) (by simp [Asleep, lost, idleAt, step]) rfl xs noMore link
  rw [h.2]
  exact ⟨h.1, Nat.lt_succ_self _⟩

namespace Startup

inductive Op where
  | read | subscribe | publish
  deriving DecidableEq, Repr

/-- Compare two implementations of the registration operation. Both get an
    initial read. Only the second requests a fresh read on registration. -/
def transition (recheck : Bool) (s : State) : Op → State
  | .read => { s with observed := s.revision, applied := s.revision,
                       pending := false, dirty := false }
  | .subscribe => { s with subscribed := true, dirty := s.dirty || recheck }
  | .publish => step s .publish

def schedules : Nat → List (List Op)
  | 0 => [[]]
  | n+1 => [] :: (schedules n).flatMap fun xs =>
    [Op.read, .subscribe, .publish].map (· :: xs)

def failures (recheck : Bool) := (schedules 3).filter fun xs =>
  let s := xs.foldl (transition recheck) { revision := 10, dirty := true }
  s.subscribed && !s.pending && !s.dirty && s.applied < s.revision

theorem shortest :
    (schedules 3).length = 40 ∧
    failures false = [[.read, .publish, .subscribe]] ∧ failures true = [] := by decide

end Startup

end Multi.Wake
