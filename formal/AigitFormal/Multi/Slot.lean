import AigitFormal.Multi.Pipe

/-! One ordered connection, one reader, one slot and one staged delivery.
Count non-replaceable deliveries. Several verified frames may share a delivery.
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

/-- For one owner and a fixed non-fact part, the payload is a complete
snapshot. The receiver may already have a newer sheet from another source. -/
def update {α : Type} (s x : Int × α) := if s.1 < x.1 then x else s

theorem replace {α : Type} (s a b : Int × α) (newer : a.1 < b.1) :
    update (update s a) b = update s b := by
  by_cases h : s.1 < a.1
  · simp [update, h, newer, Int.lt_trans h newer]
  · simp [update, h]

/-- Any number of replacements before taking the slot, followed by
arbitrary later receipts. This compares payloads as well as sequence numbers. -/
theorem compact_facts {α : Type} (s last : Int × α) (earlier later : List (Int × α))
    (h : ∀ x ∈ earlier, x.1 < last.1) :
    (earlier ++ last :: later).foldl update s = (last :: later).foldl update s := by
  induction earlier generalizing s with
  | nil => rfl
  | cons x xs ih =>
    rw [List.cons_append, List.foldl_cons, ih _ (fun y hy => h y (List.mem_cons_of_mem _ hy))]
    simp only [List.foldl_cons, replace s x last (h x (by simp))]

end Multi.Slot
