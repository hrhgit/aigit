import Std

/-!
An ID names one immutable object. Both sides know the ordered manifest. The
required list has already been expanded to everything needed to reconstruct
a usable result (including bases, live pins, obligations and receipts). An
object in known is actually recoverable, not merely advertised by name.
-/
namespace Multi.Transfer

abbrev Objects := List Nat

def Covers (known need wire : Objects) : Prop :=
  ∀ x ∈ need, x ∈ known ∨ x ∈ wire

def missing (known : Objects) : Objects → Objects
  | [] => []
  | x :: xs =>
    let rest := missing known xs
    if x ∈ known ∨ x ∈ rest then rest else x :: rest

theorem required (known need : Objects) (x : Nat) :
    x ∈ missing known need ↔ x ∈ need ∧ x ∉ known := by
  induction need with
  | nil => simp [missing]
  | cons y ys ih =>
    simp only [missing, List.mem_cons]
    split <;> grind

theorem once (known need : Objects) : (missing known need).Nodup := by
  induction need with
  | nil => simp [missing]
  | cons x xs ih =>
    simp only [missing]
    split
    · exact ih
    · rename_i h
      exact List.nodup_cons.mpr ⟨fun mem => h (.inr mem), ih⟩

theorem covers_iff (known need wire : Objects) :
    Covers known need wire ↔ missing known need ⊆ wire := by
  constructor
  · intro ok x hx
    obtain ⟨used, absent⟩ := (required known need x).mp hx
    exact (ok x used).resolve_left absent
  · intro sub x hx
    by_cases found : x ∈ known
    · exact .inl found
    · exact .inr (sub ((required known need x).mpr ⟨hx, found⟩))

theorem sufficient (known need : Objects) : Covers known need (missing known need) :=
  (covers_iff known need _).mpr (fun _ mem => mem)

/-- Recovery includes order and multiplicity. This uses the required
    manifest, not the order in which objects happened to arrive. -/
def restore {α : Type} (content : Nat → α) (known wire need : Objects) :=
  need.map fun x => if x ∈ known ∨ x ∈ wire then some (content x) else none

theorem exact_restore {α : Type} (content : Nat → α) (known need wire : Objects) :
    restore content known wire need = need.map (some ∘ content) ↔ Covers known need wire := by
  unfold restore
  rw [List.map_inj_left]
  simp [Covers]
  grind

def cost (weight : Nat → Nat) (xs : Objects) := (xs.map weight).sum

/-- Alternatives can send duplicates, superfluous objects, or any ordering.
    There is no assumption that distinct objects have distinct costs. -/
theorem lower (weight : Nat → Nat) (xs ys : Objects) (unique : xs.Nodup)
    (sub : xs ⊆ ys) : cost weight xs ≤ cost weight ys := by
  induction xs generalizing ys with
  | nil => simp [cost]
  | cons x xs ih =>
    obtain ⟨fresh, rest⟩ := List.nodup_cons.mp unique
    obtain ⟨left, right, rfl⟩ := List.append_of_mem (sub (by simp : x ∈ x :: xs))
    have le := ih (left ++ right) rest (by
      intro y hy
      have mem := sub (List.mem_cons_of_mem x hy)
      have ne : y ≠ x := by rintro rfl; contradiction
      simpa [ne] using mem)
    simp [cost] at le ⊢
    omega

theorem unit_cost (xs : Objects) : cost (fun _ => 1) xs = xs.length := by
  induction xs <;> simp_all [cost, Nat.add_comm]

theorem minimum (known need wire : Objects) (ok : Covers known need wire) :
    (missing known need).length ≤ wire.length ∧
    ∀ weight, cost weight (missing known need) ≤ cost weight wire := by
  have all := fun weight => lower weight _ _ (once known need) ((covers_iff _ _ _).mp ok)
  exact ⟨by simpa only [unit_cost] using all (fun _ => 1), all⟩

/-- Demand paging may defer a detail, provided it remains fetchable.
    Keeping the previously fetched objects never requires a second copy. -/
theorem delayed (known urgent details : Objects) :
    let now := missing known urgent
    let later := missing (known ++ now) details
    (∀ x, x ∈ now ++ later ↔ x ∈ missing known (urgent ++ details)) ∧
      (now ++ later).Nodup := by
  intro now later
  constructor
  · intro x
    simp only [later, now, List.mem_append, required]
    grind
  · rw [List.nodup_append]
    refine ⟨once _ _, once _ _, ?_⟩
    intro x hx y hy same
    subst y
    exact ((required _ _ _).mp hy).2 (List.mem_append_right known hx)

theorem already_have (known need wire : Objects) (ok : Covers known need wire) :
    missing (known ++ wire) need = [] := by
  apply List.eq_nil_iff_forall_not_mem.mpr
  intro x hx
  obtain ⟨used, absent⟩ := (required _ _ _).mp hx
  exact absent (List.mem_append.mpr (ok x used))

/-- Separate from additive object costs: fix the entire receiver state.
    Distinguishable required results need distinguishable wire transcripts.
    The capacity must include any side channel, such as length or timing. -/
theorem information (results : Objects) (unique : results.Nodup)
    (encode decode : Nat → Nat) (capacity : Nat)
    (lossless : ∀ x ∈ results, decode (encode x) = x)
    (fits : ∀ x ∈ results, encode x < capacity) :
    results.length ≤ capacity := by
  have sub : results ⊆ (List.range capacity).map decode := by
    intro x hx
    exact List.mem_map.mpr ⟨encode x, List.mem_range.mpr (fits x hx), lossless x hx⟩
  simpa only [unit_cost, List.length_map, List.length_range] using
    lower (fun _ => 1) _ _ unique sub

/-- Exactly b fixed bits, interpreted as a number in [0, 2^b).
    No bound on the possible results means no universal wire budget. -/
theorem bits_iff (count bits : Nat) :
    (∃ encode decode : Nat → Nat, ∀ x < count,
      decode (encode x) = x ∧ encode x < 2 ^ bits) ↔ count ≤ 2 ^ bits := by
  constructor
  · rintro ⟨encode, decode, ok⟩
    simpa using information (List.range count) List.nodup_range encode decode (2 ^ bits)
      (fun x hx => (ok x (List.mem_range.mp hx)).1)
      (fun x hx => (ok x (List.mem_range.mp hx)).2)
  · exact fun le => ⟨id, id, fun _ hx => ⟨rfl, Nat.lt_of_lt_of_le hx le⟩⟩

end Multi.Transfer
