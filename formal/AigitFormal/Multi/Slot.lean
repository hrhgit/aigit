import AigitFormal.Multi.Pipe

/-! One ordered connection, one reader, one slot and one staged delivery.
The receipt can race with taking from the slot. Release counts rounds, not effects. -/
namespace Multi.Slot

structure State where
  sent : Nat := 0
  verified : Nat := 0
  queued : Nat := 0
  ack : Nat := 0
  taken : Nat := 0
  released : Nat := 0
  deriving DecidableEq

inductive Action where
  | send | verify | enqueue | receipt | take | release

def step (s : State) : Action → State
  | .send => if s.sent = s.ack then {s with sent := s.sent + 1} else s
  | .verify => if s.verified < s.sent then {s with verified := s.verified + 1} else s
  | .enqueue => if s.queued < s.verified ∧ s.taken = s.queued then
      {s with queued := s.queued + 1} else s
  | .receipt => if s.ack < s.queued then {s with ack := s.ack + 1} else s
  | .take => if s.released = s.taken ∧ s.taken < s.queued then
      {s with taken := s.taken + 1} else s
  | .release => if s.released < s.taken then {s with released := s.released + 1} else s

def Valid (s : State) : Prop :=
  s.ack ≤ s.queued ∧ s.queued ≤ s.verified ∧ s.verified ≤ s.sent ∧ s.sent ≤ s.ack + 1 ∧
  s.released ≤ s.taken ∧ s.taken ≤ s.released + 1 ∧
  s.taken ≤ s.queued ∧ s.queued ≤ s.taken + 1

theorem preserves (s : State) (a : Action) (h : Valid s) : Valid (step s a) := by
  cases a <;> simp only [step] <;> split <;> simp [Valid] at * <;> omega

theorem bounds (xs : List Action) :
    let s := xs.foldl step {}
    s.ack - s.taken ≤ 1 ∧ s.verified - s.taken ≤ 2 ∧ s.sent - s.released ≤ 3 := by
  have inv (s : State) (h : Valid s) : Valid (xs.foldl step s) := by
    induction xs generalizing s with
    | nil => exact h
    | cons a _ ih => exact ih _ (preserves s a h)
  have ok := inv {} (by simp [Valid])
  unfold Valid at ok
  dsimp only
  omega

/-- All three bounds are attained on the same schedule. -/
theorem tight :
    let batch : List Action := [.send, .verify, .enqueue, .receipt]
    let s := (batch ++ [Action.take] ++ batch ++ batch).foldl step {}
    s = ⟨3,3,2,2,1,0⟩ ∧ step s .take = s ∧ step s .send = s := by decide

/-- A scheduled exact read and a mandatory earlier send. Another item
    available just after baseline must be discovered and sent by poll. -/
def Covers (poll due : Nat) (reads sends : List Nat) : Prop :=
  poll ∈ reads ∧ due ∈ sends ∧ ∃ r ∈ reads, ∃ t ∈ sends, 0 < r ∧ r ≤ t ∧ t ≤ poll

theorem coupled {poll due : Nat} (early : 0 < due) (gap : due < poll) :
    (∀ rs ts, Covers poll due rs ts → 3 ≤ rs.length + ts.length) ∧
    Covers poll due [due, poll] [due] ∧ Covers poll due [poll] [due, poll] := by
  refine ⟨?_, ⟨by simp, by simp, due, by simp, due, by simp, early, Nat.le_refl _, Nat.le_of_lt gap⟩,
    ⟨by simp, by simp, poll, by simp, poll, by simp, by omega, Nat.le_refl _, Nat.le_refl _⟩⟩
  rintro rs ts ⟨hp, hd, r, hr, t, ht, _, hrt, _⟩
  have size (xs : List Nat) (x y : Nat) (hx : x ∈ xs) (hy : y ∈ xs) :
      1 ≤ xs.length ∧ (xs.length = 1 → x = y) := by
    cases xs with
    | nil => simp at hx
    | cons a xs =>
      cases xs with
      | nil => simp at hx hy; simp [hx, hy]
      | cons => simp
  have rsize := size rs poll r hp hr
  have tsize := size ts due t hd ht
  omega

end Multi.Slot
