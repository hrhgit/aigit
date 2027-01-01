import Init.Data.List.Perm

/-! A single cache, including its non-followed links and mount boundaries.
    During a stable observation all names of one hard-linked file must give
    the same byte count. A cache report does not depend on directory order.
    This statement excludes order-sensitive tree fingerprints and examples
    of the first file matching a private declaration. -/
namespace Cleanup.Statistics

structure Counts where
  files : Nat := 0
  ordinary : Nat := 0
  directories : Nat := 0
  modified : Nat := 0
  mount : Bool := false
  linked : Nat → Option Nat := fun _ => none

/-- A contribution can be a single entry or an already reduced batch.
    Linked identities stand for device/inode pairs. For a file with more than
    one link, its bytes occur only in linked; files still counts every name. -/
def combine (a b : Counts) : Counts :=
  { files := a.files + b.files
    ordinary := a.ordinary + b.ordinary
    directories := a.directories + b.directories
    modified := max a.modified b.modified
    mount := a.mount || b.mount
    linked := fun k => (b.linked k).or (a.linked k) }

def Stable (xs : List Counts) : Prop :=
  ∀ a ∈ xs, ∀ b ∈ xs, ∀ k x y,
    a.linked k = some x → b.linked k = some y → x = y

private theorem exchange {xs : List Counts} (stable : Stable xs)
    (a : Counts) (ha : a ∈ xs) (b : Counts) (hb : b ∈ xs) (c : Counts) :
    combine (combine c a) b = combine (combine c b) a := by
  simp only [combine, Counts.mk.injEq]
  refine ⟨by omega, by omega, by omega, by omega, ?_, ?_⟩
  · simp [Bool.or_assoc, Bool.or_comm a.mount b.mount]
  · funext k
    cases hx : a.linked k <;> cases hy : b.linked k <;> try rfl
    rw [stable a ha b hb k _ _ hx hy]

theorem unordered {xs ys : List Counts} (stable : Stable xs) (same : xs.Perm ys)
    (initial : Counts) : xs.foldl combine initial = ys.foldl combine initial :=
  same.foldl_eq' (exchange stable) initial

/-- No batch has to retain individual entries after folding them. -/
theorem batches (xs ys : List Counts) (initial : Counts) :
    (xs ++ ys).foldl combine initial = combine (xs.foldl combine initial) (ys.foldl combine {}) := by
  rw [List.foldl_append]
  generalize xs.foldl combine initial = a
  suffices ∀ (b : Counts), ys.foldl combine (combine a b) = combine a (ys.foldl combine b) by
    simpa [combine] using this {}
  induction ys with
  | nil => simp
  | cons y ys ih =>
    intro b
    have assoc : combine (combine a b) y = combine a (combine b y) := by
      simp only [combine, Counts.mk.injEq]
      refine ⟨by omega, by omega, by omega, by omega, Bool.or_assoc .., ?_⟩
      funext k
      cases y.linked k <;> rfl
    rw [List.foldl_cons, List.foldl_cons, assoc, ih]

/-- If the same file grows between visits, changing order can change its last
    measured size. A later use needs a new observation. -/
theorem unstable_link :
    let row (n : Nat) : Counts := { files := 1, linked := fun _ => some n }
    ([row 2, row 5].foldl combine {}).linked 0 ≠ ([row 5, row 2].foldl combine {}).linked 0 := by
  decide

end Cleanup.Statistics
