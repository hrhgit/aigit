import AigitFormal.Cleanup.Accounting

/-!
One whole-repository name lookup. Git supplies a fixed order of distinct
commit ids and stable trailers. A probe reveals whether the count changes
in one commit for this name. Its cost excludes enumeration of ids and Git's
internal work. Certified results are free and other bits are independent.
-/
namespace Attribution
open Cleanup.Accounting (Query indistinguishable)

inductive Kind where
  | other | mine | merge
  deriving DecidableEq

/-- The existing rule: take the first other author. In its absence any
    self hit suppresses even an earlier anonymous merge. -/
inductive Answer where
  | absent | selfOnly | found (id : Nat)
  deriving DecidableEq

def answer (kind : Nat → Kind) (rows : List Nat) : Answer :=
  match rows.find? (fun k => kind k == .other) with
  | some k => .found k
  | none => if rows.any (fun k => kind k == .mine) then .selfOnly
    else rows.head?.elim .absent Answer.found

def priority (kind : Nat → Kind) (rows : List Nat) :=
  rows.filter (fun k => kind k == .other) ++ rows.filter (fun k => kind k == .mine) ++
    rows.filter (fun k => kind k == .merge)

def decode (kind : Nat → Kind) : Option Nat → Answer
  | none => .absent
  | some k => if kind k == .mine then .selfOnly else .found k

theorem preserve (kind : Nat → Kind) (rows : List Nat) :
    decode kind (priority kind rows).head? = answer kind rows := by
  unfold answer priority
  rw [List.append_assoc, List.head?_append, List.head?_filter]
  cases h : rows.find? (fun k => kind k == .other) with
  | some k =>
    have hk := List.find?_some h
    simp [decode, eq_of_beq hk]
  | none =>
    rw [List.head?_append, List.head?_filter]
    cases m : rows.find? (fun k => kind k == .mine) with
    | some k =>
      have hk := List.find?_some m
      have any : rows.any (fun k => kind k == .mine) = true :=
        List.any_eq_true.mpr ⟨k, List.mem_of_find?_eq_some m, hk⟩
      simp [any, decode, eq_of_beq hk]
    | none =>
      cases rows with
      | nil => rfl
      | cons k rest =>
        cases e : kind k <;> simp_all [decode, List.any_cons]

theorem ordered_hits (kind : Nat → Kind) (rows : List Nat) (w : Nat → Bool) :
    decode kind ((priority kind rows).find? w) = answer kind (rows.filter w) := by
  rw [← preserve, ← List.head?_filter]
  simp [priority, List.filter_append, List.filter_filter, Bool.and_comm]

/-- Discard known negatives and keep the first known positive as the
    answer if all remaining unknowns miss. -/
abbrev Facts := Nat → Option Bool

def plan (known : Facts) : List Nat → Query (Option Nat) Bool
  | [] => .done none
  | k :: ks => match known k with
    | some true => .done (some k)
    | some false => plan known ks
    | none => .read k fun b => if b then .done (some k) else plan known ks

def agrees (known : Facts) (w : Nat → Bool) := ∀ k b, known k = some b → w k = b

/-- A certified self hit lets the lookup omit the entire suffix after
    other authors. No earlier self hit could change the public result. -/
theorem known_self (known : Facts) (kind : Nat → Kind) (rows : List Nat)
    (w : Nat → Bool) (ok : agrees known w) (k : Nat) (member : k ∈ rows)
    (mine : kind k = .mine) (hit : known k = some true) :
    decode kind (((rows.filter (fun i => kind i == .other)) ++ [k]).find? w) =
      answer kind (rows.filter w) := by
  have any : (rows.filter w).any (fun i => kind i == .mine) = true :=
    List.any_eq_true.mpr ⟨k, List.mem_filter.mpr ⟨member, ok _ _ hit⟩, by simp [mine]⟩
  have commute : (rows.filter (fun i => kind i == .other)).find? w =
      (rows.filter w).find? (fun i => kind i == .other) := by
    simp [← List.head?_filter, List.filter_filter, Bool.and_comm]
  rw [List.find?_append, commute]
  unfold answer
  cases h : (rows.filter w).find? (fun i => kind i == .other) with
  | none => simp [any, decode, mine, ok _ _ hit]
  | some i =>
    have hi := List.find?_some h
    simp [decode, eq_of_beq hi]

theorem correct (known : Facts) (keys : List Nat) (w : Nat → Bool) (ok : agrees known w) :
    ((plan known keys).run w).1 = keys.find? w := by
  induction keys with
  | nil => rfl
  | cons k ks ih =>
    cases h : known k with
    | none => cases b : w k <;> simp [plan, h, Query.run, b, ih]
    | some b => cases b <;> simp [plan, h, Query.run, ok _ _ h, ih]

theorem reused (known : Facts) (keys : List Nat) (w : Nat → Bool)
    (ready : ∀ k ∈ keys, known k ≠ none) : ((plan known keys).run w).2 = [] := by
  induction keys with
  | nil => rfl
  | cons k ks ih =>
    cases h : known k with
    | none => exact False.elim (ready k (by simp) h)
    | some b => cases b <;> simp [plan, h, Query.run, ih (fun i hi => ready i (by simp [hi]))]

private theorem probes (known : Facts) (keys : List Nat) (w : Nat → Bool) :
    ((plan known keys).run w).2.Sublist keys := by
  induction keys with
  | nil => exact .slnil
  | cons k ks ih =>
    cases h : known k with
    | none =>
      cases b : w k <;> simp [plan, h, Query.run, b]
      exact ih
    | some b =>
      cases b <;> simp [plan, h, Query.run]
      exact ih.cons k

private theorem sensitive (known : Facts) (keys : List Nat) (once : keys.Nodup)
    (w : Nat → Bool) (ok : agrees known w) (i : Nat) (read : i ∈ ((plan known keys).run w).2) :
    known i = none ∧ keys.find? w ≠ keys.find? (fun j => if j = i then !(w i) else w j) := by
  induction keys with
  | nil => simp [plan, Query.run] at read
  | cons k ks ih =>
    obtain ⟨absent, unique⟩ := List.nodup_cons.mp once
    by_cases eq : k = i
    · subst k
      have never (v : Nat → Bool) : ks.find? v ≠ some i :=
        fun h => absent (List.mem_of_find?_eq_some h)
      have miss : i ∉ ((plan known ks).run w).2 := fun m => absent ((probes _ _ _).subset m)
      constructor
      · cases h : known i with
        | none => rfl
        | some b => cases b <;> simp [plan, h, Query.run, miss] at read
      · cases b : w i <;> simp [b, never, Ne.symm (never _)]
    · have tail : w k = false ∧ i ∈ ((plan known ks).run w).2 := by
        cases h : known k with
        | none => cases b : w k <;> simp_all [plan, Query.run, Ne.symm eq]
        | some b => cases b <;> simp_all [plan, Query.run, ok _ _ h]
      simpa [List.find?_cons, tail.1, eq] using ih unique tail.2

private theorem necessary {α : Type} (report : Option Nat → α)
    (known : Facts) (keys : List Nat) (once : keys.Nodup)
    (w : Nat → Bool) (ok : agrees known w) (q : Query α Bool)
    (exactly : ∀ v, agrees known v → (q.run v).1 = report (keys.find? v))
    (distinct : ∀ v, report (keys.find? w) = report (keys.find? v) →
       keys.find? w = keys.find? v) :
    ((plan known keys).run w).2.length ≤ (q.run w).2.length := by
  apply (once.sublist (probes _ _ _)).length_le_of_subset
  intro i read
  by_cases h : i ∈ (q.run w).2
  · exact h
  obtain ⟨unknown, different⟩ := sensitive known keys once w ok i read
  let v := fun j => if j = i then !(w i) else w j
  have valid : agrees known v := by
    intro j b given
    have ne : j ≠ i := by rintro rfl; simp [unknown] at given
    simp [v, ne, ok _ _ given]
  have same : q.run w = q.run v := by
    apply indistinguishable
    intro j hj
    have ne : j ≠ i := by rintro rfl; contradiction
    simp [v, ne]
  exact False.elim (different (distinct v (by rw [← exactly w ok, ← exactly v valid, same])))

/-- Any adaptive exact first-match strategy must read this whole prefix. -/
theorem least (known : Facts) (keys : List Nat) (once : keys.Nodup)
    (w : Nat → Bool) (ok : agrees known w) (q : Query (Option Nat) Bool)
    (exactly : ∀ v, agrees known v → (q.run v).1 = keys.find? v) :
    ((plan known keys).run w).2.length ≤ (q.run w).2.length :=
  necessary id known keys once w ok q exactly (fun _ h => h)

/-- For the public three-way answer, consider the world in which every
    unknown misses. A certified self hit, if present, is the sole self
    candidate by known_self. Otherwise a self winner is impossible here.
    Thus one omitted probe can still change the public answer. -/
theorem public_least (kind : Nat → Kind) (known : Facts) (keys : List Nat)
    (once : keys.Nodup) (w : Nat → Bool) (ok : agrees known w)
    (miss : ∀ i, known i = none → w i = false)
    (reduced : ∀ i ∈ keys, kind i = .mine → known i = some true →
      ∀ j ∈ keys, kind j = .mine → j = i)
    (q : Query Answer Bool)
    (exactly : ∀ v, agrees known v → (q.run v).1 = decode kind (keys.find? v)) :
    ((plan known keys).run w).2.length ≤ (q.run w).2.length := by
  apply necessary (decode kind) known keys once w ok q exactly
  intro v eq
  cases a : keys.find? w with
  | none =>
    cases b : keys.find? v with
    | none => rfl
    | some j => cases hj : kind j <;> simp [a, b, decode, hj] at eq
  | some k =>
    cases b : keys.find? v with
    | none => cases hk : kind k <;> simp [a, b, decode, hk] at eq
    | some j =>
      by_cases hk : kind k = .mine
      · by_cases hj : kind j = .mine
        · congr 1
          apply Eq.symm
          apply reduced k (List.mem_of_find?_eq_some a) hk _ j (List.mem_of_find?_eq_some b) hj
          have found := List.find?_some a
          cases e : known k with
          | none => simp [miss k e] at found
          | some val => simp [ok k val e] at found; simp [found]
        · simp [a, b, decode, hk, hj] at eq
      · by_cases hj : kind j = .mine
        · simp [a, b, decode, hk, hj] at eq
        · simpa [a, b, decode, hk, hj] using eq

end Attribution
