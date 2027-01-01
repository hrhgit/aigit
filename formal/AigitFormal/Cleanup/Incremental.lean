import AigitFormal.Cleanup.SinglePass

/-!
One key per directory path, including absent paths. A change in any part of a
row (identity, children, charges, references) counts as a change. The journal
is a hypothesis, checked by an independent walk in the macOS comparison.
-/
namespace Cleanup.Incremental
open SinglePass

variable {α : Type}
abbrev Rows (α : Type) := Nat → α
abbrev Mark := Nat → Bool

def Covers (a b : Rows α) (dirty : Mark) : Prop :=
  ∀ k, a k ≠ b k → dirty k = true

def redo (a b : Rows α) (dirty : Mark) : Rows α :=
  fun k => if dirty k then b k else a k

theorem exact_iff (a b : Rows α) (d : Mark) : redo a b d = b ↔ Covers a b d := by
  constructor
  · intro eq k ne
    have h := congrFun eq k
    cases hd : d k <;> simp_all [redo]
  · intro covers
    funext k
    by_cases h : a k = b k
    · simp [redo, h]
    · simp [redo, covers k h]

/-- Reports may miss arbitrary changes. Check the remaining candidates
    against this round's own measurement. A failed check must use the
    fresh value, which also covers absent or newly shared rows. -/
theorem verified {old live : Rows α} {reported rejected : Mark}
    (checked : ∀ k, reported k = false → rejected k = false → old k = live k) :
    redo old live (fun k => reported k || rejected k) = live := by
  apply (exact_iff ..).mpr
  intro k diff
  cases h : reported k with
  | true => simp [h]
  | false =>
    cases r : rejected k with
    | true => simp [r]
    | false => exact (diff (checked k h r)).elim

/-- For any accounting function, the same concurrent debits leave the
    same balance as measuring from scratch. No journal coverage premise. -/
theorem verified_balance {old live : Rows α} {reported rejected : Mark}
    (checked : ∀ k, reported k = false → rejected k = false → old k = live k)
    (used : Rows α → Nat) (limit debits : Nat) :
    limit - used (redo old live (fun k => reported k || rejected k)) - debits =
    limit - used live - debits := by rw [verified checked]

/-- If an alias event gives the old file ID, any row whose ID interval
    overlaps the event is re-read. Holes in the interval cost extra reads
    but cannot hide an affected row. Missing IDs require broader coverage. -/
theorem alias_range {a b : Rows α} {direct : Mark} {owned : Nat → Nat → Prop}
    {changed : Nat → Prop} {lo hi : Nat → Nat}
    (bounds : ∀ k i, owned k i → lo k ≤ i ∧ i ≤ hi k)
    (seen : ∀ k, a k ≠ b k → direct k = true ∨ ∃ i, owned k i ∧ changed i)
    (hits : Mark) (includeId : ∀ k i, lo k ≤ i → i ≤ hi k → changed i → hits k = true) :
    redo a b (fun k => direct k || hits k) = b := by
  apply (exact_iff ..).mpr
  intro k diff
  rcases seen k diff with h | ⟨i, owner, event⟩
  · simp [h]
  · obtain ⟨l, r⟩ := bounds k i owner
    simp [includeId k i l r event]

theorem rounds {a b c : Rows α} {d e : Mark} (first : Covers a b d) (second : Covers b c e) :
    redo (redo a b d) c e = c := by
  rw [(exact_iff ..).mpr first, (exact_iff ..).mpr second]

/-- A missing interval invalidates every unaccounted-for row in that scope. -/
theorem expand {a b : Rows α} {d gap : Mark}
    (known : ∀ k, gap k = false → a k ≠ b k → d k = true) :
    redo a b (fun k => d k || gap k) = b := by
  apply (exact_iff ..).mpr
  intro k ne
  cases h : gap k with
  | false => simp [known k h ne]
  | true => simp [h]

/-- Keep the cursor from BEFORE enumeration. An event during the scan
    must be replayed next time, even if that row had already been read. -/
theorem overlap {start sampled finish next : Rows α} {during later : Mark}
    (observed : ∀ k, during k = false → sampled k = start k)
    (changes : Covers start finish during) (after : Covers finish next later) :
    redo sampled next (fun k => during k || later k) = next := by
  apply (exact_iff ..).mpr
  intro k ne
  cases h : during k with
  | true => simp [h]
  | false =>
    have eq : start k = finish k := by
      exact Classical.byContradiction fun bad => Bool.false_ne_true (h.symm.trans (changes k bad))
    have diff : finish k ≠ next k := by rwa [observed k h, eq] at ne
    simp [after k diff]

/-- A rename changes both parent listings and the moved subtree. Omitting
    either endpoint cannot work. Shared file IDs are charged once per scope. -/
theorem move {old live : Tree} {d : Mark} {src dst : Nat}
    (fromChanged : old src ≠ live src) (toChanged : old dst ≠ live dst)
    (covered : Covers old live d) (other : Layer) (sizes : Nat → Nat) (order : List Nat) :
    d src = true ∧ d dst = true ∧
    separate other sizes order (redo old live d) = separate other sizes order live := by
  rw [(exact_iff ..).mpr covered]
  exact ⟨covered src fromChanged, covered dst toChanged, rfl⟩

structure Book (α : Type) where
  cursor : Nat
  rows : Rows α

/-- One writer at a time reads the generation under lock. Interrupted
    replacement leaves either the preceding or the complete new file. -/
def publish (previous ready : Book α) (complete : Bool) :=
  if complete then ready else previous

theorem interrupted (old fresh : Book α) :
    (publish old fresh false).rows = old.rows ∧ (publish old fresh false).cursor = old.cursor ∧
    publish old fresh true = fresh := by simp [publish]

def accept (live base : Nat) (old fresh : Book α) :=
  publish old fresh (decide (live = base))

theorem stale {live base : Nat} (late : base < live) (old fresh : Book α) :
    accept live base old fresh = old := by simp [accept, publish, Nat.ne_of_gt late]

/-- Replaying from the published cursor is sufficient after either outcome
    of a replacement. Coverage is needed from whichever cursor survived. -/
theorem recover (state : Nat → Rows α) (journal : Nat → Nat → Mark)
    (covered : ∀ i j, i ≤ j → Covers (state i) (state j) (journal i j))
    (a : Book α) (ok : a.rows = state a.cursor)
    {mid last : Nat} (first : a.cursor ≤ mid) (later : mid ≤ last) (complete : Bool) :
    let b : Book α := ⟨mid, redo a.rows (state mid) (journal a.cursor mid)⟩
    let kept := publish a b complete
    redo kept.rows (state last) (journal kept.cursor last) = state last := by
  cases complete
  · change redo a.rows _ (journal a.cursor last) = _
    rw [ok, (exact_iff ..).mpr (covered _ _ (Nat.le_trans first later))]
  · change redo (redo a.rows _ _) _ (journal mid last) = _
    rw [ok]
    exact rounds (covered _ _ first) (covered _ _ later)

/-- Even a perfect journal cannot repair advancing the cursor alone.
    With the old cursor, every changed row would have been read. -/
theorem split_book {old fresh : Book α} {journal : Nat → Nat → Mark}
    (different : old.rows ≠ fresh.rows)
    (covered : Covers old.rows fresh.rows (journal old.cursor fresh.cursor))
    (quiet : ∀ k, journal fresh.cursor fresh.cursor k = false) :
    redo old.rows fresh.rows (journal old.cursor fresh.cursor) = fresh.rows ∧
    redo old.rows fresh.rows (journal fresh.cursor fresh.cursor) ≠ fresh.rows := by
  refine ⟨(exact_iff ..).mpr covered, fun eq => different ?_⟩
  funext k
  simpa [redo, quiet] using congrFun eq k

/-- Advancing from 40 to 41 over an unseen write. The following interval
    can be empty even though a complete rescan would see 1 GiB. -/
theorem skipped_write :
    let live : Rows Nat := fun _ => 1073741824
    let old : Rows Nat := fun _ => 0
    redo old live (fun _ => false) 0 ≠ live 0 ∧
    redo old live (fun _ => true) 0 = live 0 := by decide

/-- A sum-only cross-check can miss two compensating changes. -/
theorem same_sum_wrong_rows :
    let a : Rows Nat := fun k => if k = 0 then 1 else 2
    let b : Rows Nat := fun k => if k = 0 then 2 else 1
    a 0 + a 1 = b 0 + b 1 ∧ a 0 ≠ b 0 := by decide

/-- Once roots are known, discovery and the journal can run independently.
    With fixed costs, waiting for both saves at most the shorter job.
    Even perfect overlap cannot pay for a very slow journal. -/
theorem parallel_bound (discover journal full redoCost overhead elapsed : Nat)
    (d : discover ≤ elapsed) (j : journal ≤ elapsed) :
    discover + journal ≤ elapsed + min discover journal ∧
    max discover journal + min discover journal = discover + journal ∧
    (max discover journal + redoCost + overhead < discover + full ↔
      journal - discover + redoCost + overhead < full) := by
  omega

end Cleanup.Incremental
