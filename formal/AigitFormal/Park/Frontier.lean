import AigitFormal.Park.RouteCost

/-! Scan the next layer or test. Both reveal the same next layer. An empty
    scan still needs the final passing test. After a nonempty result the
    cost of continuing is independent of which action revealed it. -/
namespace Park.Frontier

inductive Action where
  | scan
  | test
  deriving DecidableEq

structure Layer where
  scan : Nat
  fail : Nat
  stopWeight : Nat
  continueWeight : Nat

/-- Extra cost above the final successful check, among cases that reach here. -/
def pay (row : Layer) : Action → Nat
  | .scan => (row.stopWeight + row.continueWeight) * row.scan
  | .test => row.continueWeight * row.fail

def pick (row : Layer) :=
  if pay row .scan ≤ pay row .test then Action.scan else Action.test

theorem scan_iff (row : Layer) : pick row = .scan ↔
    (row.stopWeight + row.continueWeight) * row.scan ≤ row.continueWeight * row.fail := by
  change pick row = .scan ↔ pay row .scan ≤ pay row .test
  by_cases cheap : pay row .scan ≤ pay row .test <;> simp [pick, cheap]

def cost : List Layer → List Action → Nat
  | row :: rest, a :: tail => pay row a + cost rest tail
  | _, _ => 0

/-- Only a nonempty layer calls for another decision. -/
theorem optimal (rows : List Layer) (actions : List Action) (all : actions.length = rows.length) :
    cost rows (rows.map pick) ≤ cost rows actions := by
  induction rows generalizing actions with
  | nil => simp [cost]
  | cons row rest ih =>
    cases actions with
    | nil => simp at all
    | cons a tail =>
      simp only [List.map_cons, cost]
      apply Nat.add_le_add _ (ih tail (by simpa using all))
      unfold pick
      cases a <;> split <;> omega

def fixed : Nat → Nat → List Action
  | 0, _ => []
  | n + 1, 0 => .test :: fixed n 0
  | n + 1, d + 1 => .scan :: fixed n d

theorem beats_fixed (rows : List Layer) (d : Nat) :
    cost rows (rows.map pick) ≤ cost rows (fixed rows.length d) := by
  apply optimal
  generalize rows.length = n
  induction n generalizing d with
  | zero => rfl
  | succ n ih => cases d <;> simp [fixed, ih]

/-- Two cases, heights 0 and 2. Only the second case pays for layer two. -/
theorem strict_gain :
    let rows := [Layer.mk 3 4 1 1, Layer.mk 1 5 0 1]
    rows.map pick = [.test, .scan] ∧ cost rows (rows.map pick) = 5 ∧
    [0, 1, 2].map (fun d => cost rows (fixed rows.length d)) = [9, 11, 7] := by decide

/-! Unknown frequencies, uniform scan cost s. A failed check costs s + extra.
    The reference knows the true height and scans each nonempty layer. -/
def regret (s extra : Nat) : List Action → Nat → Nat
  | [], _ => 0
  | .scan :: _, 0 => s
  | .test :: _, 0 => 0
  | .scan :: tail, h + 1 => regret s extra tail h
  | .test :: tail, h + 1 => extra + regret s extra tail h

def actual (s extra : Nat) : List Action → Nat → Nat
  | [], _ => 0
  | .scan :: _, 0 => s
  | .test :: _, 0 => 0
  | .scan :: tail, h + 1 => s + actual s extra tail h
  | .test :: tail, h + 1 => s + extra + actual s extra tail h

theorem accounting (s extra : Nat) (actions : List Action) (h : Nat) (fits : h ≤ actions.length) :
    actual s extra actions h = h * s + regret s extra actions h := by
  induction actions generalizing h with
  | nil => simp [show h = 0 by simpa using fits, actual, regret]
  | cons a rest ih =>
    cases h with
    | zero => cases a <;> simp [actual, regret]
    | succ h =>
      have tail := ih h (by simpa using fits)
      cases a <;> simp only [actual, regret, Nat.succ_mul, tail] <;> omega

private theorem all_scan (s extra n h : Nat) :
    regret s extra (List.replicate n .scan) h ≤ s := by
  induction n generalizing h with
  | zero => simp [regret]
  | succ n ih => cases h <;> simp [List.replicate_succ, regret, ih]

private theorem all_test (s extra n h : Nat) :
    regret s extra (List.replicate n .test) h ≤ n * extra := by
  induction n generalizing h with
  | zero => simp [regret]
  | succ n ih =>
    cases h with
    | zero => simp [List.replicate_succ, regret]
    | succ h =>
      rw [List.replicate_succ, regret, Nat.succ_mul]
      have := ih h
      omega

/-- Stop at the first planned scan, or use the full horizon if none. -/
theorem lower (s extra : Nat) (actions : List Action) :
    ∃ h, h ≤ actions.length ∧ min s (actions.length * extra) ≤ regret s extra actions h := by
  induction actions with
  | nil => exact ⟨0, by simp, by simp⟩
  | cons a rest ih =>
    cases a with
    | scan => exact ⟨0, Nat.zero_le _, Nat.min_le_left _ _⟩
    | test =>
      obtain ⟨h, le, cost⟩ := ih
      refine ⟨h+1, by simpa using le, ?_⟩
      rw [List.length_cons, Nat.succ_mul, regret]
      omega

theorem minimax (s extra limit allowance : Nat) :
    (∃ actions : List Action, actions.length = limit ∧
      ∀ h, h ≤ limit → regret s extra actions h ≤ allowance) ↔ min s (limit * extra) ≤ allowance := by
  constructor
  · rintro ⟨actions, rfl, bound⟩
    obtain ⟨h, le, cost⟩ := lower s extra actions
    exact Nat.le_trans cost (bound h le)
  · intro fits
    refine ⟨List.replicate limit (if s ≤ limit * extra then .scan else .test), by simp, fun h _ => ?_⟩
    split
    · exact Nat.le_trans (all_scan s extra limit h) (by omega)
    · exact Nat.le_trans (all_test s extra limit h) (by omega)
end Park.Frontier
