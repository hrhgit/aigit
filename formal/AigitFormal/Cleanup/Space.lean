/-!
One project snapshot. Each accounting unit occurs once, with all the cache
keys that own it. Bytes with a non-cache owner go in fixed, never in blocks.
The model measures project usage, not the volume's free space.
-/
namespace Cleanup

structure Block (α : Type) where
  bytes : Nat
  owners : List α

structure Project (α : Type) where
  fixed : Nat
  blocks : List (Block α)

variable {α : Type} [DecidableEq α]

def Block.live (b : Block α) (ready : List α) : Bool :=
  b.owners.any fun k => k ∈ ready

def Block.charge (b : Block α) (ready : List α) : Nat :=
  if b.live ready then b.bytes else 0

def Project.used (p : Project α) (ready : List α) : Nat :=
  p.fixed + (p.blocks.map (·.charge ready)).sum

theorem Block.live_mono (b : Block α) {xs ys : List α} (sub : xs ⊆ ys)
    (h : b.live xs) : b.live ys := by
  simp only [live, List.any_eq_true, decide_eq_true_eq] at h ⊢
  obtain ⟨k, owner, present⟩ := h
  exact ⟨k, owner, sub present⟩

namespace Project
variable (p : Project α)

theorem monotone {xs ys : List α} (sub : xs ⊆ ys) : p.used xs ≤ p.used ys := by
  unfold used
  apply Nat.add_le_add_left
  induction p.blocks with
  | nil => exact Nat.le_refl _
  | cons b bs ih =>
    simp only [List.map_cons, List.sum_cons]
    apply Nat.add_le_add _ ih
    by_cases h : b.live xs
    · simp [Block.charge, h, b.live_mono sub h]
    · simp [Block.charge, h]

/-- An upper bound on every permissible deletion, attained by keeping just
    the pinned keys. This includes blocks shared with a pinned key. -/
theorem max_reclaim {ready pinned kept : List α} (safe : pinned ⊆ kept) (sub : kept ⊆ ready) :
    p.used ready - p.used kept ≤ p.used ready - p.used pinned ∧
    (p.used ready - p.used pinned) + p.used pinned = p.used ready := by
  have floor := p.monotone safe
  have upper := p.monotone sub
  omega

/-- If new allocation can reach growth, this is also the necessary reserve.
    At growth = 0 this is exactly the post-cleanup budget test. -/
theorem feasible_iff {ready pinned : List α} (available : pinned ⊆ ready) (limit growth : Nat) :
    (∃ kept, pinned ⊆ kept ∧ kept ⊆ ready ∧
      ∀ extra ≤ growth, p.used kept + extra ≤ limit) ↔ p.used pinned + growth ≤ limit := by
  constructor
  · rintro ⟨kept, safe, _, room⟩
    exact Nat.le_trans (Nat.add_le_add_right (p.monotone safe) _) (room growth (Nat.le_refl _))
  · exact fun h => ⟨pinned, fun _ h => h, available, fun extra bound => by omega⟩

theorem unbounded_writes (kept : List α) (limit : Nat) :
    ∃ extra, limit < p.used kept + extra := by
  exact ⟨limit + 1, by omega⟩

/-- Drop eligible keys in the supplied order. All drops succeed in this
    snapshot. Skips and failures must be moved to pinned before applying it. -/
def sweep (pinned : List α) (limit : Nat) : List α → List α
  | [] => []
  | k :: ks => if p.used (pinned ++ k :: ks) ≤ limit then k :: ks else sweep pinned limit ks

theorem sweep_suffix (pinned : List α) (limit : Nat) (order : List α) :
    (p.sweep pinned limit order).IsSuffix order := by
  induction order with
  | nil => exact ⟨[], rfl⟩
  | cons k ks ih =>
    rw [sweep]
    split
    · exact ⟨[], rfl⟩
    · obtain ⟨before, eq⟩ := ih
      exact ⟨k :: before, by rw [List.cons_append, eq]⟩

/-- Every order attains the same minimum excess. It need not save the same
    amount of rebuild work, or even free the same number of bytes. -/
theorem sweep_excess (pinned : List α) (limit : Nat) (order : List α) :
    p.used (pinned ++ p.sweep pinned limit order) - limit = p.used pinned - limit := by
  induction order with
  | nil => simp [sweep]
  | cons k ks ih =>
    rw [sweep]
    split
    · have := p.monotone (List.subset_append_left pinned (k :: ks))
      omega
    · exact ih

theorem shortest_prefix (pinned : List α) (limit : Nat) (order : List α) (n : Nat)
    (enough : p.used (pinned ++ order.drop n) ≤ limit) :
    order.length ≤ n + (p.sweep pinned limit order).length := by
  induction order generalizing n with
  | nil => simp
  | cons k ks ih =>
    rw [sweep, List.length_cons]
    split
    · simp
    · rename_i over
      cases n with
      | zero => exact False.elim (over enough)
      | succ n =>
        have := ih n enough
        omega

end Project

/-! Account for confirmed removals. A retry may report the same key again.
    A path reused for a new generation needs a new key or a new snapshot. -/

def discard (ready : List α) (k : α) := ready.filter (· != k)

def Block.credit (b : Block α) (ready : List α) (k : α) :=
  if b.live ready && !b.live (discard ready k) then b.bytes else 0

theorem Block.last_owner (b : Block α) (ready : List α) (k : α) :
    b.credit ready k + b.charge (discard ready k) = b.charge ready := by
  by_cases h : b.live (discard ready k)
  · have sub : discard ready k ⊆ ready := fun _ hx => (List.mem_filter.mp hx).1
    have pre := b.live_mono sub h
    simp [credit, charge, h, pre]
  · simp [credit, charge, h]

def Project.credit (p : Project α) (ready : List α) (k : α) :=
  (p.blocks.map (·.credit ready k)).sum

theorem Project.deduct (p : Project α) (ready : List α) (k : α) :
    p.credit ready k + p.used (discard ready k) = p.used ready := by
  unfold credit used
  induction p.blocks with
  | nil => simp
  | cons b bs ih =>
    simp only [List.map_cons, List.sum_cons]
    have := b.last_owner ready k
    omega

def Project.credits (p : Project α) (ready : List α) : List α → Nat
  | [] => 0
  | k :: ks => p.credit ready k + p.credits (discard ready k) ks

theorem Project.conservation (p : Project α) (ready removals : List α) :
    p.credits ready removals + p.used (removals.foldl discard ready) = p.used ready := by
  induction removals generalizing ready with
  | nil => simp [credits]
  | cons k ks ih =>
    rw [credits, List.foldl_cons, Nat.add_assoc, ih, deduct]

theorem shared_and_pinned :
    let p : Project Nat := ⟨80, [⟨5, [1, 2]⟩, ⟨15, [2]⟩]⟩
    p.used [1, 2] = 100 ∧ p.credits [1, 2] [2, 2] = 15 ∧
      p.used ([1] ++ p.sweep [1] 80 [2]) - 80 = 5 := by decide

end Cleanup
