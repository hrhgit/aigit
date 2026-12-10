import AigitFormal.Multi.Dag

/-!
# Multi-machine protocol: DAG ancestry, O(N) reachability, merge-base, and first-parent chain

Defines linear-time `reachSet` and `isAncestor` (bridged to fuel-bounded `isAncestorFuel`),
deterministic `mergeBase`, and `firstParentChain`, together with reflexivity, transitivity,
antisymmetry, and append-only `DagPrefix` invariance theorems.
-/

namespace Multi

/-- Fuel-bounded ancestry check (specification): `true` iff `target` is reachable from `cur`
in `≤ fuel` parent hops. -/
def isAncestorFuel (d : Dag) (target : CommitId) : Nat → CommitId → Bool
  | 0, cur => cur == target
  | fuel + 1, cur =>
    if cur == target then true
    else (parentsOf d cur).any (fun p => isAncestorFuel d target fuel p)

theorem isAncestorFuel_refl (d : Dag) (a fuel : Nat) :
    isAncestorFuel d a fuel a = true := by
  cases fuel <;> simp [isAncestorFuel]

theorem isAncestorFuel_le {d : Dag} (hwf : DagWf d) (target : CommitId) :
    ∀ fuel cur, isAncestorFuel d target fuel cur = true → target ≤ cur
  | 0, cur, h => by
    simp only [isAncestorFuel, beq_iff_eq] at h
    exact Nat.le_of_eq h.symm
  | fuel + 1, cur, h => by
    unfold isAncestorFuel at h
    split at h
    · rename_i heq
      rw [beq_iff_eq] at heq
      exact Nat.le_of_eq heq.symm
    · rw [List.any_eq_true] at h
      rcases h with ⟨p, hp, hrec⟩
      have hplt : p < cur := parentsOf_lt hwf hp
      have hle : target ≤ p := isAncestorFuel_le hwf target fuel p hrec
      exact Nat.le_trans hle (Nat.le_of_lt hplt)

private theorem list_any_congr {α : Type} {l : List α} {f g : α → Bool}
    (h : ∀ x ∈ l, f x = g x) : l.any f = l.any g := by
  induction l with
  | nil => rfl
  | cons a xs ih =>
    simp only [List.any_cons, h a (List.Mem.head _), ih (fun x hx => h x (List.Mem.tail _ hx))]

/-- With `DagWf d`, any fuel `≥ cur` yields the exact same ancestry result. -/
theorem isAncestorFuel_eq_of_ge {d : Dag} (hwf : DagWf d) (target : CommitId) :
    ∀ cur f1 f2, cur ≤ f1 → cur ≤ f2 →
      isAncestorFuel d target f1 cur = isAncestorFuel d target f2 cur := by
  intro cur
  induction cur using Nat.strongRecOn with
  | ind cur ih =>
    intro f1 f2 hf1 hf2
    cases cur with
    | zero =>
      have h0 : parentsOf d 0 = [] := by
        unfold parentsOf; rw [hwf.root]; rfl
      cases f1 <;> cases f2 <;> simp [isAncestorFuel, h0] <;> cases target <;> rfl
    | succ m =>
      cases f1 with
      | zero => exact absurd hf1 (Nat.not_succ_le_zero m)
      | succ k1 =>
        cases f2 with
        | zero => exact absurd hf2 (Nat.not_succ_le_zero m)
        | succ k2 =>
          unfold isAncestorFuel
          split
          · rfl
          · apply list_any_congr
            intro p hp
            have hplt : p < m + 1 := parentsOf_lt hwf hp
            have hpm : p ≤ m := Nat.le_of_lt_succ hplt
            exact ih p hplt k1 k2 (Nat.le_trans hpm (Nat.le_of_succ_le_succ hf1))
              (Nat.le_trans hpm (Nat.le_of_succ_le_succ hf2))

theorem isAncestorFuel_step {d : Dag} (hwf : DagWf d) {a b p : CommitId}
    (hp : p ∈ parentsOf d b) (h : isAncestorFuel d a p p = true) :
    isAncestorFuel d a b b = true := by
  have hplt : p < b := parentsOf_lt hwf hp
  cases b with
  | zero => exact absurd hplt (Nat.not_lt_zero p)
  | succ k =>
    unfold isAncestorFuel
    split
    · rfl
    · rw [List.any_eq_true]
      refine ⟨p, hp, ?_⟩
      rw [isAncestorFuel_eq_of_ge hwf a p k p (Nat.le_of_lt_succ hplt) (Nat.le_refl _)]
      exact h

theorem isAncestorFuel_trans {d : Dag} (hwf : DagWf d) {a b c : CommitId}
    (hab : isAncestorFuel d a b b = true) (hbc : isAncestorFuel d b c c = true) :
    isAncestorFuel d a c c = true := by
  induction c using Nat.strongRecOn with
  | ind c ih =>
    by_cases hcb : c = b
    · subst hcb; exact hab
    · cases c with
      | zero =>
        have hle : b ≤ 0 := isAncestorFuel_le hwf b 0 0 hbc
        have hb0 : b = 0 := Nat.eq_zero_of_le_zero hle
        exact absurd hb0.symm hcb
      | succ k =>
        unfold isAncestorFuel at hbc
        have hne : (k + 1 == b) = false := beq_false_of_ne hcb
        rw [hne] at hbc; simp only [Bool.false_eq_true, ↓reduceIte] at hbc
        rw [List.any_eq_true] at hbc
        rcases hbc with ⟨p, hp, hbp⟩
        have hplt : p < k + 1 := parentsOf_lt hwf hp
        have hbp' : isAncestorFuel d b p p = true := by
          rw [isAncestorFuel_eq_of_ge hwf b p p k (Nat.le_refl _) (Nat.le_of_lt_succ hplt)]
          exact hbp
        exact isAncestorFuel_step hwf hp (ih p hplt hbp')

/-- O(root) reverse scan computing the exact sorted ascending ancestor set of `root`.
Because `DagWf` guarantees every parent has a strictly smaller `CommitId`, every commit is
visited at most once (zero exponential blowup on merge DAGs). -/
def addUniqueList (acc : List CommitId) (ps : List CommitId) : List CommitId :=
  ps.foldl (fun a p => if a.contains p then a else p :: a) acc

private theorem mem_addUniqueList (acc ps : List CommitId) (y : CommitId) :
    y ∈ addUniqueList acc ps ↔ y ∈ acc ∨ y ∈ ps := by
  unfold addUniqueList
  induction ps generalizing acc with
  | nil => simp
  | cons p rest ih =>
    simp only [List.foldl_cons, ih, List.mem_cons]
    by_cases hc : acc.contains p = true
    · simp only [hc, ↓reduceIte]
      have hpin : p ∈ acc := List.contains_iff_mem.1 hc
      constructor
      · intro h; rcases h with h1 | h2
        · exact Or.inl h1
        · exact Or.inr (Or.inr h2)
      · intro h; rcases h with h1 | (rfl | h2)
        · exact Or.inl h1
        · exact Or.inl hpin
        · exact Or.inr h2
    · have hcf : acc.contains p = false := by cases h0 : acc.contains p <;> simp_all
      simp only [hcf, Bool.false_eq_true, ↓reduceIte, List.mem_cons]
      constructor
      · intro h; rcases h with (rfl | h1) | h2
        · exact Or.inr (Or.inl rfl)
        · exact Or.inl h1
        · exact Or.inr (Or.inr h2)
      · intro h; rcases h with h1 | (rfl | h2)
        · exact Or.inl (Or.inr h1)
        · exact Or.inl (Or.inl rfl)
        · exact Or.inr h2

def reachSetGo (d : Dag) : Nat → List CommitId → List CommitId → List CommitId
  | 0, _, out => out
  | k + 1, pending, out =>
    if pending.contains k then
      reachSetGo d k (addUniqueList pending (parentsOf d k)) (k :: out)
    else
      reachSetGo d k pending out

/-- All commits reachable from `b` (sorted strictly ascending by `CommitId`), in O(b) time. -/
def reachSet (d : Dag) (b : CommitId) : List CommitId :=
  reachSetGo d (b + 1) [b] []

/-- `true` iff `a` is an ancestor of `b` (including `a = b`) in `d`. -/
def isAncestor (d : Dag) (a b : CommitId) : Bool :=
  if a == b then true
  else if b < a then false
  else (reachSet d b).contains a

private theorem reachSetGo_mem_iff {d : Dag} (hwf : DagWf d) :
    ∀ k pending out,
      (∀ x ∈ pending, k ≤ x → x ∈ out ∧ ∀ p ∈ parentsOf d x, p ∈ pending) →
      ∀ y, y ∈ reachSetGo d k pending out ↔
           y ∈ out ∨ ∃ x ∈ pending, isAncestorFuel d y x x = true := by
  intro k
  induction k with
  | zero =>
    intro pending out hinv y
    simp only [reachSetGo]
    constructor
    · exact Or.inl
    · intro h
      rcases h with hout | ⟨x, hx, hanc⟩
      · exact hout
      · induction x using Nat.strongRecOn with
        | ind x ih =>
          have hpair := hinv x hx (Nat.zero_le x)
          by_cases hyx : y = x
          · subst hyx; exact hpair.1
          · cases x with
            | zero =>
              have hle := isAncestorFuel_le hwf y 0 0 hanc
              exact absurd (Nat.eq_zero_of_le_zero hle) hyx
            | succ m =>
              unfold isAncestorFuel at hanc
              have hne : (m + 1 == y) = false := beq_false_of_ne (Ne.symm hyx)
              rw [hne] at hanc; simp only [Bool.false_eq_true, ↓reduceIte] at hanc
              rw [List.any_eq_true] at hanc
              rcases hanc with ⟨p, hp, hrec⟩
              have hplt : p < m + 1 := parentsOf_lt hwf hp
              have hrec' : isAncestorFuel d y p p = true := by
                rw [isAncestorFuel_eq_of_ge hwf y p p m (Nat.le_refl _) (Nat.le_of_lt_succ hplt)]
                exact hrec
              exact ih p hplt (hpair.2 p hp) hrec'
  | succ k ih =>
    intro pending out hinv y
    unfold reachSetGo
    by_cases hc : pending.contains k = true
    · simp only [hc, ↓reduceIte]
      have hkin : k ∈ pending := List.contains_iff_mem.1 hc
      have hinv' : ∀ x ∈ addUniqueList pending (parentsOf d k), k ≤ x →
          x ∈ k :: out ∧ ∀ p ∈ parentsOf d x, p ∈ addUniqueList pending (parentsOf d k) := by
        intro x hx hkx
        rw [mem_addUniqueList] at hx
        rcases hx with hxp | hxpar
        · by_cases hxk : x = k
          · rw [hxk]
            exact ⟨List.Mem.head _, fun p hp => (mem_addUniqueList _ _ _).2 (Or.inr hp)⟩
          · have hge : k + 1 ≤ x := Nat.succ_le_of_lt (Nat.lt_of_le_of_ne hkx (Ne.symm hxk))
            have hp0 := hinv x hxp hge
            exact ⟨List.Mem.tail _ hp0.1,
                   fun p hp => (mem_addUniqueList _ _ _).2 (Or.inl (hp0.2 p hp))⟩
        · have hlt : x < k := parentsOf_lt hwf hxpar
          exact absurd hlt (Nat.not_lt_of_le hkx)
      rw [ih (addUniqueList pending (parentsOf d k)) (k :: out) hinv' y]
      simp only [List.mem_cons]
      constructor
      · intro h
        rcases h with (hyk | hout) | ⟨x, hx, hanc⟩
        · rw [hyk]; exact Or.inr ⟨k, hkin, isAncestorFuel_refl d k k⟩
        · exact Or.inl hout
        · rw [mem_addUniqueList] at hx
          rcases hx with hxp | hxpar
          · exact Or.inr ⟨x, hxp, hanc⟩
          · exact Or.inr ⟨k, hkin, isAncestorFuel_step hwf hxpar hanc⟩
      · intro h
        rcases h with hout | ⟨x, hxp, hanc⟩
        · exact Or.inl (Or.inr hout)
        · exact Or.inr ⟨x, (mem_addUniqueList _ _ _).2 (Or.inl hxp), hanc⟩
    · have hcf : pending.contains k = false := by cases h0 : pending.contains k <;> simp_all
      simp only [hcf, Bool.false_eq_true, ↓reduceIte]
      have hkout : k ∉ pending := fun h => hc (List.contains_iff_mem.2 h)
      have hinv' : ∀ x ∈ pending, k ≤ x → x ∈ out ∧ ∀ p ∈ parentsOf d x, p ∈ pending := by
        intro x hx hkx
        have hne : x ≠ k := fun h => hkout (h ▸ hx)
        exact hinv x hx (Nat.succ_le_of_lt (Nat.lt_of_le_of_ne hkx (Ne.symm hne)))
      exact ih pending out hinv' y

/-- Bridge theorem: O(b) `reachSet d b` contains `a` iff `isAncestorFuel d a b b = true`. -/
theorem mem_reachSet_iff_fuel {d : Dag} (hwf : DagWf d) {a b : CommitId} :
    a ∈ reachSet d b ↔ isAncestorFuel d a b b = true := by
  unfold reachSet
  have hinv : ∀ x ∈ ([b] : List CommitId), b + 1 ≤ x →
      x ∈ ([] : List CommitId) ∧ ∀ p ∈ parentsOf d x, p ∈ ([b] : List CommitId) := by
    intro x hx hge
    simp only [List.mem_singleton] at hx
    rw [hx] at hge
    exact absurd hge (Nat.not_succ_le_self b)
  rw [reachSetGo_mem_iff hwf (b + 1) [b] [] hinv a]
  simp

theorem isAncestor_eq_fuel {d : Dag} (hwf : DagWf d) (a b : CommitId) :
    isAncestor d a b = isAncestorFuel d a b b := by
  unfold isAncestor
  by_cases heq : a == b
  · have h : a = b := eq_of_beq heq
    subst h
    simp [isAncestorFuel_refl]
  · simp only [heq, Bool.false_eq_true, ↓reduceIte]
    by_cases hlt : b < a
    · simp only [hlt, ↓reduceIte]
      cases h0 : isAncestorFuel d a b b
      · rfl
      · have hle : a ≤ b := isAncestorFuel_le hwf a b b h0
        exact absurd hlt (Nat.not_lt_of_le hle)
    · simp only [hlt, ↓reduceIte]
      cases h0 : isAncestorFuel d a b b with
      | true =>
        exact List.contains_iff_mem.2 ((mem_reachSet_iff_fuel hwf).2 h0)
      | false =>
        cases h1 : (reachSet d b).contains a with
        | false => rfl
        | true =>
          have := (mem_reachSet_iff_fuel hwf).1 (List.contains_iff_mem.1 h1)
          rw [h0] at this; cases this

theorem isAncestor_refl (d : Dag) (a : CommitId) : isAncestor d a a = true := by
  simp [isAncestor]

theorem isAncestor_le {d : Dag} (hwf : DagWf d) {a b : CommitId} (h : isAncestor d a b = true) :
    a ≤ b := by
  rw [isAncestor_eq_fuel hwf] at h
  exact isAncestorFuel_le hwf a b b h

theorem isAncestor_step {d : Dag} (hwf : DagWf d) {a b p : CommitId}
    (hp : p ∈ parentsOf d b) (h : isAncestor d a p = true) :
    isAncestor d a b = true := by
  rw [isAncestor_eq_fuel hwf] at h ⊢
  exact isAncestorFuel_step hwf hp h

theorem isAncestor_parent {d : Dag} (hwf : DagWf d) {b p : CommitId}
    (hp : p ∈ parentsOf d b) : isAncestor d p b = true :=
  isAncestor_step hwf hp (isAncestor_refl d p)

theorem isAncestor_trans {d : Dag} (hwf : DagWf d) {a b c : CommitId}
    (hab : isAncestor d a b = true) (hbc : isAncestor d b c = true) :
    isAncestor d a c = true := by
  rw [isAncestor_eq_fuel hwf] at hab hbc ⊢
  exact isAncestorFuel_trans hwf hab hbc

theorem isAncestor_antisymm {d : Dag} (hwf : DagWf d) {a b : CommitId}
    (hab : isAncestor d a b = true) (hba : isAncestor d b a = true) : a = b :=
  Nat.le_antisymm (isAncestor_le hwf hab) (isAncestor_le hwf hba)

theorem mem_reachSet {d : Dag} (hwf : DagWf d) {a b : CommitId} :
    a ∈ reachSet d b ↔ isAncestor d a b = true := by
  rw [mem_reachSet_iff_fuel hwf, isAncestor_eq_fuel hwf]

private theorem reachSetGo_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) :
    ∀ k pending out, k ≤ d1.length →
      reachSetGo d2 k pending out = reachSetGo d1 k pending out := by
  intro k
  induction k with
  | zero => intro _ _ _; rfl
  | succ k ih =>
    intro pending out hk
    unfold reachSetGo
    have hklt : k < d1.length := Nat.lt_of_succ_le hk
    rw [parentsOf_prefix hp hklt]
    split
    · exact ih _ _ (Nat.le_of_lt hklt)
    · exact ih _ _ (Nat.le_of_lt hklt)

theorem reachSet_prefix {d1 d2 : Dag} (_hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {b : CommitId} (hb : b < d1.length) :
    reachSet d2 b = reachSet d1 b :=
  reachSetGo_prefix hp (b + 1) [b] [] (Nat.succ_le_of_lt hb)

theorem isAncestor_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {a b : CommitId} (hb : b < d1.length) :
    isAncestor d2 a b = isAncestor d1 a b := by
  unfold isAncestor
  rw [reachSet_prefix hwf1 hp hb]

private theorem getLastD_append_singleton {α : Type} (xs : List α) (a d0 : α) :
    (xs ++ [a]).getLastD d0 = a := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    cases xs with
    | nil => rfl
    | cons y ys => exact ih

/-- Deterministic merge base: the highest-id common ancestor of `a` and `b` (`0` if none). -/
def mergeBase (d : Dag) (a b : CommitId) : CommitId :=
  let ra := reachSet d a
  let rb := reachSet d b
  ((List.range (min a b + 1)).filter (fun c => ra.contains c && rb.contains c)).getLastD 0

theorem mergeBase_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {a b : CommitId} (ha : a < d1.length) (hb : b < d1.length) :
    mergeBase d2 a b = mergeBase d1 a b := by
  unfold mergeBase
  rw [reachSet_prefix hwf1 hp ha, reachSet_prefix hwf1 hp hb]

theorem mergeBase_eq_left_of_anc {d : Dag} (hwf : DagWf d) {a b : CommitId}
    (h : isAncestor d a b = true) : mergeBase d a b = a := by
  have hle : a ≤ b := isAncestor_le hwf h
  have hmin : min a b = a := Nat.min_eq_left hle
  have ha1 : (reachSet d a).contains a = true :=
    List.contains_iff_mem.2 ((mem_reachSet hwf).2 (isAncestor_refl d a))
  have ha2 : (reachSet d b).contains a = true :=
    List.contains_iff_mem.2 ((mem_reachSet hwf).2 h)
  unfold mergeBase
  dsimp only
  rw [hmin, List.range_succ, List.filter_append]
  have hsing : List.filter (fun c => (reachSet d a).contains c && (reachSet d b).contains c) [a] = [a] := by
    simp only [List.filter_cons, List.filter_nil, ha1, ha2]; rfl
  rw [hsing, getLastD_append_singleton]

theorem mergeBase_eq_right_of_anc {d : Dag} (hwf : DagWf d) {a b : CommitId}
    (h : isAncestor d b a = true) : mergeBase d a b = b := by
  have hle : b ≤ a := isAncestor_le hwf h
  have hmin : min a b = b := Nat.min_eq_right hle
  have hb1 : (reachSet d a).contains b = true :=
    List.contains_iff_mem.2 ((mem_reachSet hwf).2 h)
  have hb2 : (reachSet d b).contains b = true :=
    List.contains_iff_mem.2 ((mem_reachSet hwf).2 (isAncestor_refl d b))
  unfold mergeBase
  dsimp only
  rw [hmin, List.range_succ, List.filter_append]
  have hsing : List.filter (fun c => (reachSet d a).contains c && (reachSet d b).contains c) [b] = [b] := by
    simp only [List.filter_cons, List.filter_nil, hb1, hb2]; rfl
  rw [hsing, getLastD_append_singleton]

/-- First-parent chain from root to `cur`, oldest first. -/
def firstParentChainFuel (d : Dag) : Nat → CommitId → List CommitId
  | 0, cur => [cur]
  | fuel + 1, cur =>
    match firstParent d cur with
    | none   => [cur]
    | some p => firstParentChainFuel d fuel p ++ [cur]

def firstParentChain (d : Dag) (c : CommitId) : List CommitId :=
  firstParentChainFuel d c c

theorem firstParent_lt {d : Dag} (hwf : DagWf d) {c p : CommitId} (h : firstParent d c = some p) :
    p < c := by
  unfold firstParent at h
  exact parentsOf_lt hwf (List.mem_of_head? h)

theorem firstParentChainFuel_eq_of_ge {d : Dag} (hwf : DagWf d) :
    ∀ cur f1 f2, cur ≤ f1 → cur ≤ f2 →
      firstParentChainFuel d f1 cur = firstParentChainFuel d f2 cur := by
  intro cur
  induction cur using Nat.strongRecOn with
  | ind cur ih =>
    intro f1 f2 hf1 hf2
    cases cur with
    | zero =>
      have h0 : firstParent d 0 = none := by
        unfold firstParent parentsOf; rw [hwf.root]; rfl
      cases f1 <;> cases f2 <;> simp [firstParentChainFuel, h0]
    | succ m =>
      cases f1 with
      | zero => exact absurd hf1 (Nat.not_succ_le_zero m)
      | succ k1 =>
        cases f2 with
        | zero => exact absurd hf2 (Nat.not_succ_le_zero m)
        | succ k2 =>
          unfold firstParentChainFuel
          cases hp : firstParent d (m + 1) with
          | none => rfl
          | some p =>
            dsimp only
            have hplt : p < m + 1 := firstParent_lt hwf hp
            have hpm : p ≤ m := Nat.le_of_lt_succ hplt
            congr 1
            exact ih p hplt k1 k2 (Nat.le_trans hpm (Nat.le_of_succ_le_succ hf1))
              (Nat.le_trans hpm (Nat.le_of_succ_le_succ hf2))

theorem firstParentChain_step {d : Dag} (hwf : DagWf d) {c p : CommitId}
    (hp : firstParent d c = some p) :
    firstParentChain d c = firstParentChain d p ++ [c] := by
  have hplt : p < c := firstParent_lt hwf hp
  cases c with
  | zero => exact absurd hplt (Nat.not_lt_zero p)
  | succ k =>
    unfold firstParentChain
    conv => lhs; unfold firstParentChainFuel
    rw [hp]
    dsimp only
    congr 1
    exact firstParentChainFuel_eq_of_ge hwf p k p (Nat.le_of_lt_succ hplt) (Nat.le_refl _)

theorem firstParentChain_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {c : CommitId} (hc : c < d1.length) :
    firstParentChain d2 c = firstParentChain d1 c := by
  have hgen : ∀ cur fuel, cur < d1.length →
      firstParentChainFuel d2 fuel cur = firstParentChainFuel d1 fuel cur := by
    intro cur
    induction cur using Nat.strongRecOn with
    | ind cur ih =>
      intro fuel hcur
      cases fuel with
      | zero => rfl
      | succ k =>
        unfold firstParentChainFuel firstParent
        rw [parentsOf_prefix hp hcur]
        cases hfp : (parentsOf d1 cur).head? with
        | none => rfl
        | some p =>
          dsimp only
          have hplt : p < cur := parentsOf_lt hwf1 (List.mem_of_head? hfp)
          congr 1
          exact ih p hplt k (Nat.lt_trans hplt hcur)
  exact hgen c c hc

end Multi
