import AigitFormal.Upstream.Model

/-!
# The server's queue table: lookups and the core's `enqueue`

Facts about `findR` (an entry by its request id), `lastOf` (the change's last entry, `show`'s
`queue`), `mark` and `enq` that the request results use.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem findR_mem {tab : List SEnt} {i : Rid} {y : SEnt} (h : findR tab i = some y) :
    y ∈ tab ∧ y.rid = i := by
  unfold findR at h
  exact ⟨List.mem_of_find?_eq_some h, by simpa using List.find?_some h⟩

theorem findR_of_mem {tab : List SEnt} {i : Rid} {y : SEnt} (hy : y ∈ tab) (hr : y.rid = i) :
    ∃ z, findR tab i = some z := by
  unfold findR
  cases h : tab.find? (·.rid == i) with
  | some z => exact ⟨z, rfl⟩
  | none => simp [List.find?_eq_none] at h; exact absurd hr (h y hy)

theorem findR_map {tab : List SEnt} {i : Rid} (f : SEnt → SEnt) (hf : ∀ y, (f y).rid = y.rid) :
    findR (tab.map f) i = (findR tab i).map f := by
  have hp : ((fun x : SEnt => x.rid == i) ∘ f) = (fun x => x.rid == i) := by
    funext y; simp [Function.comp, hf]
  unfold findR; rw [List.find?_map, hp]

theorem findR_append {tab t : List SEnt} {i : Rid} {y : SEnt} (h : findR tab i = some y) :
    findR (tab ++ t) i = some y := by
  unfold findR at h ⊢; rw [List.find?_append, h]; rfl

theorem lastOf_mem {tab : List SEnt} {ch : Nat} {y : SEnt} (h : lastOf tab ch = some y) :
    y ∈ tab := by
  unfold lastOf at h
  have := List.mem_of_getLast? h
  exact (List.mem_filter.1 this).1

theorem lastOf_of_mem {tab : List SEnt} {ch : Nat} {y : SEnt} (hy : y ∈ tab) (hc : y.ch = ch) :
    ∃ z, lastOf tab ch = some z := by
  unfold lastOf
  cases h : (tab.filter (·.ch == ch)).getLast? with
  | some z => exact ⟨z, rfl⟩
  | none =>
    rw [List.getLast?_eq_none_iff, List.filter_eq_nil_iff] at h
    exact absurd (by simpa using hc) (h y hy)

/-- An entry's request id, its change and version stay: only its state and `who` change. -/
def Keeps (f : SEnt → SEnt) : Prop := ∀ y, (f y).rid = y.rid ∧ (f y).ch = y.ch ∧ (f y).v = y.v

theorem mark_keeps (r : Rid) (st : SSt) :
    Keeps fun y => if y.rid = r ∧ y.st.inLine then { y with st := st } else y := by
  intro y; dsimp only; split <;> simp

theorem cancelE_keeps (r : Rid) :
    Keeps fun y => if y.rid = r ∧ y.st = .queued then { y with st := .canceled } else y := by
  intro y; dsimp only; split <;> simp

/-- What `enqueue` does: the same version in line takes the request into its `who`; a newer one
in line refuses it; otherwise the change's queued entries are `gone` and it goes in line. -/
theorem enq_spec (tab : List SEnt) (r : Rid) (ch v : Nat) :
    (∃ y ∈ tab, y.ch = ch ∧ y.st.inLine ∧ y.v = v ∧
      enq tab r ch v = (tab.map fun z => if z.rid = y.rid then { z with who := z.who ++ [r] } else z,
        .entry y.rid)) ∨
    (∃ y ∈ tab, y.ch = ch ∧ y.st.inLine ∧ v < y.v ∧ enq tab r ch v = (tab, .older)) ∨
    enq tab r ch v = (tab.map (fun y => if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y)
      ++ [⟨r, ch, v, .queued, [r]⟩], .entry r) := by
  unfold enq
  split
  · next y hy =>
    have hm := List.mem_of_find?_eq_some hy
    have hp := List.find?_some hy
    simp only [Bool.and_eq_true, beq_iff_eq] at hp
    exact Or.inl ⟨y, hm, hp.1.1, hp.1.2, hp.2, rfl⟩
  · split
    · next hany =>
      simp only [List.any_eq_true, Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at hany
      obtain ⟨y, hy, ⟨h1, h2⟩, h3⟩ := hany
      exact Or.inr (Or.inl ⟨y, hy, h1, h2, h3, rfl⟩)
    · exact Or.inr (Or.inr rfl)

/-- `enqueue` with the answer record: a recorded request is given its entry again and nothing
changes; otherwise it is `enq`, and the record may grow by an entry answer. -/
theorem enqR_spec (rec : List (Rid × Rid)) (tab : List SEnt) (r : Rid) (ch v : Nat) :
    (∃ i, recOf rec r = some i ∧ enqR rec tab r ch v = (tab, .entry i, rec)) ∨
    (recOf rec r = none ∧ (enqR rec tab r ch v).1 = (enq tab r ch v).1 ∧
      (enqR rec tab r ch v).2.1 = (enq tab r ch v).2 ∧
      ((enqR rec tab r ch v).2.2 = rec ∨
        ∃ i, (enq tab r ch v).2 = .entry i ∧ (enqR rec tab r ch v).2.2 = rec ++ [(r, i)])) := by
  unfold enqR
  cases h : recOf rec r with
  | some i => exact Or.inl ⟨i, rfl, rfl⟩
  | none =>
    right; refine ⟨rfl, ?_⟩
    rcases hq : enq tab r ch v with ⟨t, a⟩
    cases a with
    | entry i => exact ⟨rfl, rfl, Or.inr ⟨i, rfl, rfl⟩⟩
    | older => exact ⟨rfl, rfl, Or.inl rfl⟩

theorem recOf_some {rec : List (Rid × Rid)} {r i : Rid} (h : recOf rec r = some i) :
    (r, i) ∈ rec := by
  unfold recOf at h
  cases hf : rec.find? (·.1 == r) with
  | none => simp [hf] at h
  | some p =>
    simp [hf] at h
    have hm := List.mem_of_find?_eq_some hf
    have hp := List.find?_some hf
    simp only [beq_iff_eq] at hp
    obtain ⟨a, b⟩ := p; simp at hp h; subst hp; subst h; exact hm

theorem who_keeps (i r : Rid) :
    Keeps fun z => if z.rid = i then { z with who := z.who ++ [r] } else z := by
  intro y; dsimp only; split <;> simp

theorem gone_keeps (ch : Nat) :
    Keeps fun y => if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y := by
  intro y; dsimp only; split <;> simp

theorem mem_map_keeps {tab : List SEnt} {f : SEnt → SEnt} (hf : Keeps f) {y : SEnt}
    (hy : y ∈ tab.map f) : ∃ z ∈ tab, y = f z ∧ y.rid = z.rid ∧ y.ch = z.ch ∧ y.v = z.v := by
  obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hy
  exact ⟨z, hz, rfl, hf z⟩

theorem rids_map_keeps (tab : List SEnt) {f : SEnt → SEnt} (hf : Keeps f) :
    (tab.map f).map (·.rid) = tab.map (·.rid) := by
  simp only [List.map_map]; congr 1; funext y; exact (hf y).1

/-- Two entries of a table whose request ids are all different, with one id, are one entry. -/
theorem nodup_rid {tab : List SEnt} (h : (tab.map (·.rid)).Nodup) {y z : SEnt} (hy : y ∈ tab)
    (hz : z ∈ tab) (he : y.rid = z.rid) : y = z := by
  induction tab with
  | nil => simp at hy
  | cons a t ih =>
    simp only [List.map_cons, List.nodup_cons, List.mem_map] at h
    simp only [List.mem_cons] at hy hz
    rcases hy with rfl | hy <;> rcases hz with rfl | hz
    · rfl
    · exact absurd ⟨z, hz, he.symm⟩ h.1
    · exact absurd ⟨y, hy, he⟩ h.1
    · exact ih h.2 hy hz

end Upstream
