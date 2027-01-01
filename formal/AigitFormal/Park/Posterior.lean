import AigitFormal.Cleanup.Accounting

/-!
Candidates have known losses. In the black-box model, asking about one
candidate only tells us whether it works. No monotonicity is assumed.
A candidate id is an index, not a path or a dependency declaration.
-/
namespace Park.Posterior
open Cleanup.Accounting (Query indistinguishable)

abbrev Verdict := Nat → Bool
abbrev Search := Query (Option Nat) Bool

def Best (menu : List Nat) (loss : Nat → Nat) (works : Verdict) : Option Nat → Prop
  | none => ∀ i ∈ menu, works i = false
  | some k => k ∈ menu ∧ works k = true ∧ ∀ i ∈ menu, works i = true → loss k ≤ loss i

def Exact (menu : List Nat) (loss : Nat → Nat) (q : Search) :=
  ∀ works, Best menu loss works (q.run works).1

/-- Even if some candidates tie, one witness and all strictly better
    candidates are mandatory. With no witness the whole menu is mandatory. -/
def Need (loss : Nat → Nat) (i : Nat) : Option Nat → Prop
  | none => True
  | some k => i = k ∨ loss i < loss k

variable {menu : List Nat} {loss : Nat → Nat} {q : Search} {works : Verdict}

theorem necessary (correct : Exact menu loss q) (i : Nat) (member : i ∈ menu)
    (needed : Need loss i (q.run works).1) : i ∈ (q.run works).2 := by
  by_cases seen : i ∈ (q.run works).2
  · exact seen
  let other : Verdict := fun j => if j = i then !works i else works j
  have same : q.run works = q.run other := by
    apply indistinguishable
    intro j hj
    have ne : j ≠ i := fun eq => seen (eq ▸ hj)
    simp [other, ne]
  have here := correct works
  have there := correct other
  rw [← same] at there
  cases e : (q.run works).1 with
  | none =>
    rw [e] at here there
    have clash := there i member
    simp [other, here i member] at clash
  | some k =>
    rw [e] at here there needed
    rcases needed with eq | better
    · subst i
      have clash := there.2.1
      simp [other, here.2.1] at clash
    · cases h : works i with
      | true => exact False.elim (Nat.not_le.mpr better (here.2.2 i member h))
      | false =>
        have ok : other i = true := by simp [other, h]
        exact False.elim (Nat.not_le.mpr better (there.2.2 i member ok))

/-- The order is fixed before looking at any test answer. -/
def firstPass : List Nat → Search
  | [] => .done none
  | i :: rest => .read i fun good => if good then .done (some i) else firstPass rest

theorem first_best (sorted : menu.Pairwise (fun i j => loss i ≤ loss j)) :
    Exact menu loss (firstPass menu) := by
  intro w
  induction menu with
  | nil => simp [firstPass, Query.run, Best]
  | cons i rest ih =>
    obtain ⟨head, tail⟩ := List.pairwise_cons.mp sorted
    have prior := ih tail
    cases wi : w i with
    | true =>
      simp only [firstPass, Query.run, wi, ↓reduceIte, Best]
      refine ⟨by simp, trivial, ?_⟩
      intro j hj _
      rcases List.mem_cons.mp hj with rfl | h
      · exact Nat.le_refl _
      · exact head j h
    | false =>
      simp only [firstPass, Query.run, wi, Bool.false_eq_true, ↓reduceIte]
      cases out : ((firstPass rest).run w).1 with
      | none =>
        rw [out] at prior
        intro j hj
        rcases List.mem_cons.mp hj with rfl | h
        · exact wi
        · exact prior j h
      | some k =>
        rw [out] at prior
        refine ⟨List.mem_cons_of_mem _ prior.1, prior.2.1, ?_⟩
        intro j hj good
        rcases List.mem_cons.mp hj with rfl | h
        · simp [wi] at good
        · exact prior.2.2 j h good

private theorem reads (sorted : menu.Pairwise (fun i j => loss i < loss j))
    {out : Option Nat} (best : Best menu loss works out) :
    (((firstPass menu).run works).2).Nodup ∧
      ∀ i ∈ ((firstPass menu).run works).2, i ∈ menu ∧ Need loss i out := by
  induction menu with
  | nil => simp [firstPass, Query.run]
  | cons i rest ih =>
    obtain ⟨head, tail⟩ := List.pairwise_cons.mp sorted
    have need : Need loss i out := by
      cases out with
      | none => trivial
      | some k =>
        rcases List.mem_cons.mp best.1 with rfl | h
        · exact Or.inl rfl
        · exact Or.inr (head k h)
    cases wi : works i with
    | true => simp [firstPass, Query.run, wi, need]
    | false =>
      have smaller : Best rest loss works out := by
        cases out with
        | none => exact fun j hj => best j (List.mem_cons_of_mem _ hj)
        | some k =>
          refine ⟨?_, best.2.1, fun j hj => best.2.2 j (List.mem_cons_of_mem _ hj)⟩
          rcases List.mem_cons.mp best.1 with rfl | h
          · have ok := best.2.1
            simp [wi] at ok
          · exact h
      obtain ⟨once, used⟩ := ih tail smaller
      simp only [firstPass, Query.run, wi, Bool.false_eq_true, ↓reduceIte]
      refine ⟨List.nodup_cons.mpr ⟨?_, once⟩, ?_⟩
      · intro h
        exact Nat.lt_irrefl _ (head i (used i h).1)
      · intro j hj
        rcases List.mem_cons.mp hj with rfl | h
        · exact ⟨by simp, need⟩
        · exact ⟨List.mem_cons_of_mem _ (used j h).1, (used j h).2⟩

/-- A fixed nonnegative price per test. Shared setup or warm caches must
    be accounted for separately. -/
def bill (price : Nat → Nat) (ids : List Nat) := (ids.map price).sum

private theorem bill_le (price : Nat → Nat) {xs ys : List Nat}
    (once : xs.Nodup) (sub : xs ⊆ ys) : bill price xs ≤ bill price ys := by
  induction xs generalizing ys with
  | nil => simp [bill]
  | cons i rest ih =>
    obtain ⟨left, right, rfl⟩ := List.append_of_mem (sub (by simp : i ∈ i :: rest))
    obtain ⟨fresh, unique⟩ := List.nodup_cons.mp once
    have smaller : rest ⊆ left ++ right := by
      intro j hj
      have ne : j ≠ i := fun eq => fresh (eq ▸ hj)
      have mem := sub (List.mem_cons_of_mem _ hj)
      simpa [List.mem_append, ne] using mem
    have le := ih unique smaller
    simp [bill, List.sum_append] at le ⊢
    omega

/-- With distinct losses, cheapest-loss-first is optimal on each input,
    even against adaptive algorithms and unequal per-test prices. -/
theorem minimum_bill (price : Nat → Nat) (sorted : menu.Pairwise (fun i j => loss i < loss j))
    (correct : Exact menu loss q) (w : Verdict) :
    bill price ((firstPass menu).run w).2 ≤ bill price (q.run w).2 := by
  obtain ⟨once, used⟩ := reads sorted (correct w)
  exact bill_le price once fun i hi => necessary correct i (used i hi).1 (used i hi).2

/-- One candidate for every subset of n changes. Even reporting that none
    of them pass requires all 2^n tests on the all-fail input. -/
theorem worst_case (n : Nat) (correct : Exact (List.range (2 ^ n)) loss q) :
    2 ^ n ≤ (q.run (fun _ => false)).2.length := by
  let w : Verdict := fun _ => false
  have fail : (q.run w).1 = none := by
    have ok := correct w
    cases out : (q.run w).1 with
    | none => rfl
    | some k =>
      rw [out] at ok
      exact False.elim (Bool.false_ne_true ok.2.1)
  have cover : List.range (2 ^ n) ⊆ (q.run w).2 := by
    intro i hi
    exact necessary correct i hi (by rw [fail]; trivial)
  simpa [w] using List.nodup_range.length_le_of_subset cover

/-! A check may certify many candidates at once. Its input key is useful
    only when matching keys imply identical results for this check. -/
section Reuse
variable {α : Type} (key : Nat → α) (test : Verdict)

def Stable := ∀ i j, key i = key j → test i = test j

/-- A failed check may rule out a whole class. To prune, it suffices that
    the check is necessary. No converse or independence assumption. -/
theorem prune (same : Stable key test) (required : ∀ i ∈ menu, works i = true → test i = true)
    {representative : Nat} (failed : test representative = false) :
    ∀ i ∈ menu, key i = key representative → works i = false := by
  intro i hi eq
  cases ok : works i with
  | false => rfl
  | true =>
    have passed := required i hi ok
    rw [same i representative eq, failed] at passed
    contradiction

/-- No need to identify all dependencies: cover just the strictly better
    alternatives by sound rejections and check the proposed result. -/
theorem certificate (rejected : Nat → Prop) (sound : ∀ i ∈ menu, rejected i → works i = false)
    {k : Nat} (present : k ∈ menu) (ok : works k = true)
    (cover : ∀ i ∈ menu, loss i < loss k → rejected i) : Best menu loss works (some k) := by
  refine ⟨present, ok, ?_⟩
  intro i hi good
  apply Nat.le_of_not_gt
  intro better
  have bad := sound i hi (cover i hi better)
  rw [good] at bad
  contradiction

/-- Two requirements can produce identical observations but require
    incompatible choices. Even an adaptive search then needs new evidence. -/
theorem missing_information {β : Type} (observe : Verdict → Nat → β)
    (a b : Verdict) (same : observe a = observe b)
    (apart : ∀ pick, Best menu loss a pick → ¬ Best menu loss b pick) :
    ¬ ∃ solver : Query (Option Nat) β,
      ∀ w, Best menu loss w (solver.run (observe w)).1 := by
  rintro ⟨solver, correct⟩
  have ha := correct a
  rw [same] at ha
  exact apart _ ha (correct b)
end Reuse

/-! A known working baseline costs base in lost work. Here none means
    returning that baseline. The menu contains only untested alternatives. -/
section Budget

def Within (menu : List Nat) (loss : Nat → Nat) (base gap : Nat)
    (w : Verdict) (out : Option Nat) : Prop :=
  let cost := (out.map loss).getD base
  (∀ k, out = some k → k ∈ menu ∧ w k = true) ∧ cost ≤ base ∧
    ∀ i ∈ menu, w i = true → cost ≤ loss i + gap

def contenders (menu : List Nat) (loss : Nat → Nat) (base gap : Nat) :=
  menu.filter fun i => loss i + gap < base

private theorem first_bound (price : Nat → Nat) (w : Verdict) (xs : List Nat) :
    bill price ((firstPass xs).run w).2 ≤ bill price xs := by
  induction xs with
  | nil => simp [firstPass, Query.run]
  | cons i rest ih =>
    cases h : w i <;> simp [firstPass, Query.run, h, bill] at ih ⊢ <;> omega

/-- Sharp worst-case budget for a guaranteed additive gap. Prices can
    differ by candidate but cannot depend on which tests ran earlier. -/
theorem budget_iff (price : Nat → Nat) (base gap budget : Nat)
    (once : menu.Nodup) (sorted : menu.Pairwise (fun i j => loss i ≤ loss j)) :
    (∃ solver : Search, ∀ w, Within menu loss base gap w (solver.run w).1 ∧
      bill price (solver.run w).2 ≤ budget) ↔
    bill price (contenders menu loss base gap) ≤ budget := by
  let xs := contenders menu loss base gap
  have mem (i : Nat) : i ∈ xs ↔ i ∈ menu ∧ loss i + gap < base := by
    simp [xs, contenders]
  constructor
  · rintro ⟨solver, correct⟩
    let bad : Verdict := fun _ => false
    have fallback : (solver.run bad).1 = none := by
      cases h : (solver.run bad).1 with
      | none => rfl
      | some k => exact False.elim (Bool.false_ne_true (((correct bad).1.1 k h).2))
    have required : xs ⊆ (solver.run bad).2 := by
      intro i hi
      apply Classical.byContradiction
      intro unseen
      let alt : Verdict := fun j => j == i
      have eq : solver.run bad = solver.run alt := by
        apply indistinguishable
        intro j hj
        have ne : j ≠ i := fun e => unseen (e ▸ hj)
        simp [bad, alt, ne]
      have bound := (correct alt).1
      rw [← eq, fallback] at bound
      exact Nat.not_le.mpr ((mem i).mp hi).2
        (bound.2.2 i ((mem i).mp hi).1 (by simp [alt]))
    exact Nat.le_trans (bill_le price (once.filter _) required) (correct bad).2
  · intro fits
    refine ⟨firstPass xs, fun w => ⟨?_, Nat.le_trans (first_bound price w xs) fits⟩⟩
    have best : Best xs loss w ((firstPass xs).run w).1 := first_best (sorted.filter _) w
    cases result : ((firstPass xs).run w).1 with
    | none =>
      rw [result] at best
      refine ⟨by simp, Nat.le_refl _, ?_⟩
      intro i hi ok
      apply Nat.le_of_not_gt
      intro better
      have fail := best i ((mem i).mpr ⟨hi, better⟩)
      simp [ok] at fail
    | some k =>
      rw [result] at best
      obtain ⟨hk, better⟩ := (mem k).mp best.1
      simp only [Within, Option.map_some, Option.getD_some, Option.some.injEq]
      refine ⟨?_, by omega, ?_⟩
      · rintro j rfl
        exact ⟨hk, best.2.1⟩
      · intro i hi ok
        by_cases h : loss i + gap < base
        · exact Nat.le_trans (best.2.2 i ((mem i).mpr ⟨hi, h⟩) ok) (Nat.le_add_right _ _)
        · omega
end Budget

end Park.Posterior
