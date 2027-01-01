import AigitFormal.Park.Routes

/-! Integer costs in one unit. Scenario weights are counts. Compare totals
    over the same population, without rounding probabilities. -/
namespace Park.RouteCost

/-- B tries once and uses full analysis after a failure. The first test
    costs v in either case. The successful retest may cost less. -/
theorem first_try (good bad scan v retest diagnosis : Nat) :
    (good + bad) * v + bad * (scan + retest + diagnosis) <
      (good + bad) * (scan + v) ↔ bad * (retest + diagnosis) < good * scan := by
  simp only [Nat.mul_add, Nat.add_mul]
  omega

/-- Full analysis may be shared across requests with different tests.
    Cancel the common first checks. The failed requests use a subset
    of the distinct, initially uncached analyses needed by A. -/
def sharedBills (allKeys failedKeys bad scan retest diagnosis overheadA overheadB : Nat) :=
  (allKeys * scan + overheadA,
   failedKeys * scan + bad * (retest + diagnosis) + overheadB)

theorem shared_first_try {allKeys failedKeys : Nat} (subset : failedKeys ≤ allKeys)
    (bad scan retest diagnosis overheadA overheadB : Nat) :
    let bill := sharedBills allKeys failedKeys bad scan retest diagnosis overheadA overheadB
    bill.2 < bill.1 ↔
      bad * (retest + diagnosis) + overheadB < (allKeys - failedKeys) * scan + overheadA := by
  have split : allKeys * scan = failedKeys * scan + (allKeys - failedKeys) * scan := by
    rw [← Nat.add_mul, Nat.add_sub_of_le subset]
  simp only [sharedBills]
  omega

/-- Three different checks, one failure. Only the analysis is shared. -/
theorem sharing_reverses_choice :
    sharedBills 3 1 1 4 3 1 0 0 = (12, 8) ∧
    sharedBills 1 1 1 4 3 1 0 0 = (4, 8) := by decide

/-- At each layer either scan in advance or pay for one failed check
    including diagnosis if that layer is actually needed. -/
structure Prices where
  scan : Nat → Nat
  fail : Nat → Nat
  final : Nat

def charge (p : Prices) (height depth : Nat) :=
  (List.range depth |>.map p.scan).sum +
  ((List.range (height - depth)).map fun j => p.fail (depth + j)).sum + p.final

structure Case where
  weight : Nat
  height : Nat
  prices : Prices

def total (cases : List Case) (depth : Nat) :=
  (cases.map fun c => c.weight * charge c.prices c.height depth).sum

private theorem slide (f : Nat → Nat) (start n : Nat) :
    ((List.range (n + 1)).map fun j => f (start + j)).sum =
    f start + ((List.range n).map fun j => f (start + 1 + j)).sum := by
  rw [List.range_succ_eq_map]
  simp [Nat.add_assoc, Nat.add_comm 1]
  rfl

theorem one_more (p : Prices) (height d : Nat) :
    charge p height (d + 1) + (if d < height then p.fail d else 0) =
    charge p height d + p.scan d := by
  unfold charge
  rw [List.range_succ, List.map_append, List.sum_append, List.map_singleton, List.sum_singleton]
  by_cases h : d < height
  · rw [ite_eq_left h, show height - d = height - (d + 1) + 1 by omega, slide]
    omega
  · rw [ite_eq_right h, show height - d = 0 by omega, show height - (d + 1) = 0 by omega]
    simp [Nat.add_right_comm]

def paid (cases : List Case) (d : Nat) :=
  (cases.map fun c => c.weight * c.prices.scan d).sum

def saved (cases : List Case) (d : Nat) :=
  (cases.map fun c => c.weight * (if d < c.height then c.prices.fail d else 0)).sum

private theorem balance (cases : List Case) (d : Nat) :
    total cases (d + 1) + saved cases d = total cases d + paid cases d := by
  induction cases with
  | nil => rfl
  | cons c tail ih =>
    have step := congrArg (c.weight * ·) (one_more c.prices c.height d)
    simp only [Nat.mul_add] at step
    simp only [total, saved, paid, List.map_cons, List.sum_cons] at ih ⊢
    omega

theorem next_iff (cases : List Case) (d : Nat) :
    total cases (d + 1) < total cases d ↔ paid cases d < saved cases d := by
  have := balance cases d
  omega

/-- When marginal savings cross scan costs once, the crossing is optimal. -/
theorem threshold {cases : List Case} {d limit : Nat}
    (early : ∀ i, i < d → paid cases i ≤ saved cases i)
    (late : ∀ i, d ≤ i → i < limit → saved cases i ≤ paid cases i)
    (i : Nat) (eligible : i ≤ limit) : total cases d ≤ total cases i := by
  by_cases h : i ≤ d
  · clear late eligible
    induction d with
    | zero => simp [show i = 0 by omega]
    | succ n ih =>
      by_cases same : i = n + 1
      · simp [same]
      have prior := ih (fun j hj => early j (by omega)) (by omega)
      have bal := balance cases n
      have := early n (by omega)
      omega
  · have le : d ≤ i := by omega
    clear h
    induction le with
    | refl => exact Nat.le_refl _
    | @step n hn ih =>
      have prev := ih (by omega)
      change total cases d ≤ total cases (n + 1)
      have bal := balance cases n
      have := late n hn (by omega)
      omega

/-- Score every allowed depth. The score may include nonadditive costs. -/
def choose (limit : Nat) (score : Nat → Nat) :=
  (List.range (limit + 1)).minOn score (by simp)

theorem optimal (limit : Nat) (score : Nat → Nat) :
    choose limit score ≤ limit ∧ ∀ i, i ≤ limit → score (choose limit score) ≤ score i := by
  have member : choose limit score ∈ List.range (limit + 1) := List.minOn_mem
  refine ⟨Nat.le_of_lt_succ (List.mem_range.mp member), ?_⟩
  intro i hi
  exact List.apply_minOn_le_of_mem (f := score) (List.mem_range.mpr (Nat.lt_succ_of_le hi))

theorem forecast {limit error : Nat} {actual guess : Nat → Nat}
    (bound : ∀ d, d ≤ limit → actual d ≤ guess d + error ∧ guess d ≤ actual d + error) :
    actual (choose limit guess) ≤ actual (choose limit actual) + 2 * error := by
  have selected := optimal limit guess
  have other := (optimal limit actual).1
  have := selected.2 _ other
  have a := (bound _ selected.1).1
  have b := (bound _ other).2
  omega

/-- No fixed choice before the first observation ties both endpoints. -/
theorem no_fixed_winner :
    let p : Prices := ⟨fun _ => 1, fun _ => 2, 1⟩
    ¬ ∃ d, d ≤ 1 ∧ charge p 0 d ≤ charge p 0 0 ∧ charge p 1 d ≤ charge p 1 1 := by
  rintro p ⟨d, le, easy, hard⟩
  rcases (show d = 0 ∨ d = 1 by omega) with rfl | rfl <;> contradiction

/-- One layer always needed, two more only one time in five. -/
theorem interior :
    let p : Prices := ⟨fun _ => 2, fun _ => 5, 1⟩
    let rows := [Case.mk 4 1 p, Case.mk 1 3 p]
    [0, 1, 2, 3].map (total rows) = [40, 25, 30, 35] ∧ choose 3 (total rows) = 1 := by decide

theorem greedy_trap :
    let p : Prices := ⟨fun _ => 2, fun i => if i = 0 then 1 else 8, 1⟩
    let rows := [Case.mk 1 2 p]
    [0, 1, 2].map (total rows) = [10, 11, 5] ∧ choose 2 (total rows) = 2 := by decide
/-! With unknown frequencies and uniform prices, compare a fixed depth
    with the best depth for each realized height h. -/
def flat (s extra final : Nat) : Prices := ⟨fun _ => s, fun _ => s + extra, final⟩

private theorem copies (n x : Nat) : (List.replicate n x).sum = n * x := by
  induction n with
  | zero => simp
  | succ n ih => simp [List.replicate_succ, ih, Nat.succ_mul, Nat.add_comm]

theorem flat_cost (s extra final h d : Nat) :
    charge (flat s extra final) h d =
      h * s + final + ((d - h) * s + (h - d) * extra) := by
  simp only [charge, flat, List.map_const', copies, List.length_range]
  have equal : (d + (h - d)) * s = (h + (d - h)) * s := by
    rw [show d + (h - d) = h + (d - h) by omega]
  simp only [Nat.add_mul] at equal
  rw [Nat.mul_add]
  omega

def excess (limit s extra d : Nat) := max (d * s) ((limit - d) * extra)

/-- Heights zero and limit witness the two extreme losses. -/
theorem worst_iff (limit s extra final d allowance : Nat) :
    (∀ h, h ≤ limit → charge (flat s extra final) h d ≤ h * s + final + allowance) ↔
    excess limit s extra d ≤ allowance := by
  simp only [flat_cost, Nat.add_le_add_iff_left, excess, Nat.max_le]
  constructor
  · intro all
    have low := all 0 (Nat.zero_le _)
    have high := all limit (Nat.le_refl _)
    simp at low
    exact ⟨low, by omega⟩
  · rintro ⟨low, high⟩ h le
    by_cases earlier : h ≤ d
    · rw [Nat.sub_eq_zero_of_le earlier, Nat.zero_mul, Nat.add_zero]
      exact Nat.le_trans (Nat.mul_le_mul_right _ (Nat.sub_le _ _)) low
    · rw [Nat.sub_eq_zero_of_le (by omega : d ≤ h), Nat.zero_mul, Nat.zero_add]
      exact Nat.le_trans (Nat.mul_le_mul_right _ (Nat.sub_le_sub_right le d)) high

theorem minimax (limit s extra final : Nat) :
    let pick := choose limit (excess limit s extra)
    pick ≤ limit ∧ ∀ allowance,
      (∃ d, d ≤ limit ∧ ∀ h, h ≤ limit →
        charge (flat s extra final) h d ≤ h * s + final + allowance) ↔
      excess limit s extra pick ≤ allowance := by
  intro pick
  have best := optimal limit (excess limit s extra)
  refine ⟨best.1, fun allowance => ⟨?_, ?_⟩⟩
  · rintro ⟨d, le, ok⟩
    exact Nat.le_trans (best.2 d le) ((worst_iff limit s extra final d allowance).mp ok)
  · exact fun ok => ⟨pick, best.1, (worst_iff limit s extra final pick allowance).mpr ok⟩

theorem robust_example :
    choose 5 (excess 5 2 3) = 3 ∧ [0,1,2,3,4,5].map (excess 5 2 3) = [15,12,9,6,8,10] := by
  decide

end Park.RouteCost
