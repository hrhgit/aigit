/-!
One worktree, one nonempty rule set, no cached answers. A query can submit
any sequence of paths to the same matcher. A successful reply echoes every
path in order with its hit flag. Paths are represented by natural numbers.
The caller rejects malformed replies and handles unreadable files separately.
-/
namespace Cleanup.PathGroups

abbrev Groups := List (List Nat)
abbrev Answers := List (Option Nat)
abbrev Rule := Nat → Bool

def expected (groups : Groups) (rule : Rule) : Answers :=
  groups.map (·.find? rule)

/-- A caller can choose each query based on the preceding replies. -/
inductive Plan where
  | done (answers : Answers)
  | ask (paths : List Nat) (next : List (Nat × Bool) → Plan)

def Plan.run (rule : Rule) : Plan → Answers × Nat
  | .done answer => (answer, 0)
  | .ask paths next =>
    let later := run rule (next (paths.map fun p => (p, rule p)))
    (later.1, later.2 + 1)

def split : List Nat → List (Nat × Bool) → Answers
  | [], _ => []
  | n :: ns, replies =>
    ((replies.take n).find? Prod.snd).map Prod.fst :: split ns (replies.drop n)

def batch (groups : Groups) : Plan :=
  let paths := groups.flatten
  let unpack := split (groups.map List.length)
  if paths.isEmpty then .done (unpack []) else .ask paths fun replies => .done (unpack replies)

private theorem first (xs : List Nat) (rule : Rule) :
    ((xs.map fun p => (p, rule p)).find? Prod.snd).map Prod.fst = xs.find? rule := by
  simp [Function.comp_def]

/-- Batch boundaries can be recovered using only the entry counts. Empty
    groups, multiple hits and repeated paths retain their positions. -/
theorem recover (groups : Groups) (rule : Rule) :
    split (groups.map List.length) (groups.flatten.map fun p => (p, rule p)) =
      expected groups rule := by
  induction groups with
  | nil => rfl
  | cons xs rest ih =>
    let rows := xs.map fun p => (p, rule p)
    have same : rows.length = xs.length := List.length_map _
    rw [List.map_cons, List.flatten_cons, List.map_append, split, ← same,
      List.take_left, List.drop_left, first, ih]
    rfl

/-- One call is sufficient, or none if there are no paths. -/
theorem once (groups : Groups) (rule : Rule) :
    (batch groups).run rule = (expected groups rule, if groups.flatten.isEmpty then 0 else 1) := by
  cases h : groups.flatten with
  | nil =>
    have eq := recover groups rule
    rw [h] at eq
    simp [batch, h, Plan.run, ← eq]
  | cons p ps =>
    have eq := recover groups rule
    rw [h] at eq
    simp [batch, h, Plan.run, ← eq]

private theorem no_inputs (groups : Groups)
    (same : expected groups (fun _ => true) = expected groups (fun _ => false)) :
    groups.flatten = [] := by
  induction groups with
  | nil => rfl
  | cons xs rest ih =>
    cases xs with
    | nil => exact ih (List.cons.inj same).2
    | cons x xs =>
      have miss : xs.find? (fun _ => false) = none := List.find?_eq_none.mpr (by simp)
      simp [expected, miss] at same

/-- With at least one path, an algorithm making zero calls cannot distinguish
    a rule matching everything from one matching nothing. -/
theorem least (groups : Groups) (plan : Plan)
    (correct : ∀ rule, (plan.run rule).1 = expected groups rule) (rule : Rule) :
    ((batch groups).run rule).2 ≤ (plan.run rule).2 := by
  rw [once]
  cases plan with
  | done answer =>
    have empty := no_inputs groups (by rw [← correct, ← correct]; rfl)
    simp [empty, Plan.run]
  | ask paths next => simp [Plan.run]; split <;> omega

end Cleanup.PathGroups
