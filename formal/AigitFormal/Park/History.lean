import AigitFormal.Park.Posterior

/-! Compare direct validation and screening followed by the same validation.
The predictor sees past observations and the current candidate, never its
answer. The cost comparison is on the same candidates at the same input
and cache state. An action that changes later prices needs a new comparison.
-/
namespace Park.History
open Posterior (Verdict Best firstPass first_best)

section Search
variable {σ : Type} (choose : σ → Nat → Bool) (update : σ → Nat → Bool → σ)
    (screen validate : Verdict)

/-- A forecast may choose to screen, but only the check can reject a candidate. -/
def search (state : σ) : List Nat → Option Nat
  | [] => none
  | i :: rest =>
    let checkFirst := choose state i
    if (!checkFirst || screen i) && validate i then some i
    else search (update state i checkFirst) rest

/-- Failure may change all subsequent choices, including the decision to
    screen. An unsound screen cannot be substituted for this hypothesis. -/
theorem same_result (state : σ) (menu : List Nat)
    (necessary : ∀ i ∈ menu, validate i = true → screen i = true) :
    search choose update screen validate state menu = ((firstPass menu).run validate).1 := by
  induction menu generalizing state with
  | nil => rfl
  | cons i tail ih =>
    have rest := ih (update state i (choose state i)) (fun j hj => necessary j (by simp [hj]))
    cases hi : validate i with
    | false => simp [search, firstPass, Cleanup.Accounting.Query.run, hi, rest]
    | true =>
      have good := necessary i (by simp) hi
      simp [search, firstPass, Cleanup.Accounting.Query.run, hi, good]

theorem optimal (state : σ) {menu : List Nat} {loss : Nat → Nat}
    (necessary : ∀ i ∈ menu, validate i = true → screen i = true)
    (ordered : menu.Pairwise (fun i j => loss i ≤ loss j)) :
    Best menu loss validate (search choose update screen validate state menu) := by
  rw [same_result choose update screen validate state menu necessary]
  exact first_best ordered validate
end Search

/-- A lower bound even if the search can reorder ties. A successful search
    must pay for every strictly better candidate and for one best witness.
    The cheapest witness need not be the one it actually returns. -/
theorem witness_bound {menu better : List Nat} {loss price : Nat → Nat}
    {q : Posterior.Search} {w : Verdict} {k : Nat}
    (correct : Posterior.Exact menu loss q) (best : Best menu loss w (some k))
    (cheapest : ∀ j ∈ menu, w j = true → loss j = loss k → price k ≤ price j)
    (once : better.Nodup) (strict : ∀ i ∈ better, i ∈ menu ∧ loss i < loss k) :
    price k + Posterior.bill price better ≤ Posterior.bill price (q.run w).2 := by
  have found := correct w
  cases out : (q.run w).1 with
  | none =>
    rw [out] at found
    exact False.elim (Bool.false_ne_true ((found k best.1).symm.trans best.2.1))
  | some j =>
    rw [out] at found
    have eq := Nat.le_antisymm (found.2.2 k best.1 best.2.1) (best.2.2 j found.1 found.2.1)
    have fresh : j ∉ better := fun h => Nat.ne_of_lt (strict j h).2 eq
    have sub : j :: better ⊆ (q.run w).2 := by
      intro i hi
      rcases List.mem_cons.mp hi with rfl | h
      · apply Posterior.necessary correct _ found.1
        rw [out]
        exact Or.inl rfl
      · apply Posterior.necessary correct _ (strict i h).1
        rw [out]
        exact Or.inr (eq.symm ▸ (strict i h).2)
    exact Nat.le_trans (Nat.add_le_add_right (cheapest j found.1 found.2.1 eq) _)
      (Posterior.bill_le price (List.nodup_cons.mpr ⟨fresh, once⟩) sub)

structure Step where
  direct : Nat
  screened : Nat
  guessDirect : Nat
  guessScreened : Nat

def pay (s : Step) := if s.guessScreened < s.guessDirect then s.screened else s.direct
def ideal (s : Step) := min s.direct s.screened
def miss (s : Step) := pay s - ideal s

def gapError (s : Step) :=
  let a := s.direct + s.guessScreened
  let b := s.screened + s.guessDirect
  (a - b) + (b - a)

def total (f : Step → Nat) (rows : List Step) := (rows.map f).sum

def room (rows : List Step) := min
  (total (fun s => s.direct - s.screened) rows)
  (total (fun s => s.screened - s.direct) rows)

def fixed (rows : List Step) := min (total Step.direct rows) (total Step.screened rows)

/-- A large common error in both prices cancels. Only an error in their
    difference can make us choose the more expensive action. -/
theorem wrong_choice (s : Step) : miss s ≤ gapError s := by
  simp only [miss, pay, ideal, gapError]
  split <;> omega

theorem prediction_loss (rows : List Step) : total miss rows ≤ total gapError rows := by
  induction rows with
  | nil => exact Nat.le_refl _
  | cons s tail ih =>
    exact Nat.add_le_add (wrong_choice s) ih

theorem bill (rows : List Step) : total pay rows = total ideal rows + total miss rows := by
  induction rows with
  | nil => rfl
  | cons s tail ih =>
    simp only [total, List.map_cons, List.sum_cons] at ih ⊢
    have localBill : pay s = ideal s + miss s := by
      unfold miss pay ideal
      split <;> omega
    omega

theorem opportunity (rows : List Step) : fixed rows = total ideal rows + room rows := by
  have splitCost (f g : Step → Nat) (eq : ∀ s, ideal s = min (f s) (g s)) :
      total f rows = total ideal rows + total (fun s => f s - g s) rows := by
    induction rows with
    | nil => rfl
    | cons s tail ih =>
      simp only [total, List.map_cons, List.sum_cons] at ih ⊢
      have := eq s
      omega
  unfold fixed room
  rw [splitCost Step.direct Step.screened (fun _ => rfl),
      splitCost Step.screened Step.direct (fun _ => Nat.min_comm _ _)]
  omega

theorem cheaper_iff (rows : List Step) (overhead : Nat) :
    total pay rows + overhead < fixed rows ↔ total miss rows + overhead < room rows := by
  rw [bill, opportunity]
  omega

theorem sufficient (rows : List Step) (overhead : Nat)
    (small : total gapError rows + overhead < room rows) :
    total pay rows + overhead < fixed rows := by
  rw [cheaper_iff]
  have := prediction_loss rows
  omega

/-- Seeing only the selected action can leave the best decision ambiguous. -/
theorem unobserved (select : Nat → Bool) :
    ∃ a b : Step, a.direct = b.direct ∧ a.screened < a.direct ∧ b.direct < b.screened ∧
      ((if select a.direct then a.screened else a.direct) > ideal a ∨
       (if select b.direct then b.screened else b.direct) > ideal b) := by
  refine ⟨⟨2, 1, 0, 0⟩, ⟨2, 3, 0, 0⟩, rfl, by decide, by decide, ?_⟩
  cases select 2 <;> simp [ideal]

/-! Two equally valuable candidates. Try the second only if the first
    fails. Each scenario fixes both costs independently of the order.
    Neither the outcomes nor the costs have to be statistically independent. -/
structure OptionCost where
  passes : Bool
  price : Nat

def pairBill (a b : OptionCost) := a.price + if a.passes then 0 else b.price
def avoided (a b : OptionCost) := if a.passes then b.price else 0

theorem order_iff (cases : List (OptionCost × OptionCost)) :
    (cases.map fun x => pairBill x.1 x.2).sum ≤ (cases.map fun x => pairBill x.2 x.1).sum ↔
    (cases.map fun x => avoided x.2 x.1).sum ≤ (cases.map fun x => avoided x.1 x.2).sum := by
  have eq : (cases.map fun x => pairBill x.1 x.2).sum + (cases.map fun x => avoided x.1 x.2).sum =
      (cases.map fun x => pairBill x.2 x.1).sum + (cases.map fun x => avoided x.2 x.1).sum := by
    induction cases with
    | nil => rfl
    | cons x rest ih =>
      simp only [List.map_cons, List.sum_cons, pairBill, avoided] at ih ⊢
      split <;> split <;> omega
  omega

end Park.History
