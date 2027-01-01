import AigitFormal.Cleanup.Accounting

/-!
One stable observation, one query per complete directory listing. The caller
supplies the directories in traversal order. A read includes the metadata for
all entries, including the information needed to identify cache boundaries.
Multiple system calls may be needed to implement that one observation.

File identities shared between directories are charged separately in each
reporting scope. Directory storage counts towards the project only. Neither
cached values from earlier rounds nor the final deletion check are in scope.
-/
namespace Cleanup.SinglePass
open Cleanup.Accounting

structure Layer where
  files : Nat := 0
  dirs : Nat := 0
  links : List Nat := []
  tags : List Nat := []

structure Report where
  project : Nat
  center : Nat
  caches : List Nat
  deriving DecidableEq

abbrev Tree := Nat → Layer

def shared (size : Nat → Nat) (ids : List Nat) := (ids.eraseDups.map size).sum

/-- Reference: independent discovery, whole-project accounting and file-only
    accounting for the center. The latter includes links also present outside. -/
def separate (outside : Layer) (size : Nat → Nat) (order : List Nat) (tree : Tree) : Report :=
  let rows := order.map tree
  { project := outside.files + outside.dirs + (rows.map Layer.files).sum +
        (rows.map Layer.dirs).sum + shared size (outside.links ++ rows.flatMap Layer.links)
    center := (rows.map Layer.files).sum + shared size (rows.flatMap Layer.links)
    caches := rows.flatMap Layer.tags }

def add (a b : Layer) : Layer :=
  ⟨a.files + b.files, a.dirs + b.dirs, a.links ++ b.links, a.tags ++ b.tags⟩

def finish (outside : Layer) (size : Nat → Nat) (a : Layer) : Report :=
  ⟨outside.files + outside.dirs + a.files + a.dirs + shared size (outside.links ++ a.links),
    a.files + shared size a.links, a.tags⟩

def visit (outside : Layer) (size : Nat → Nat) (acc : Layer) : List Nat → Query Report Layer
  | [] => .done (finish outside size acc)
  | k :: ks => .read k fun row => visit outside size (add acc row) ks

def summary (rows : List Layer) : Layer :=
  ⟨(rows.map Layer.files).sum, (rows.map Layer.dirs).sum,
    rows.flatMap Layer.links, rows.flatMap Layer.tags⟩

/-- A completed subtree can be folded as one unit, including the identities
    needed to account for links across its boundary. -/
theorem grouped (xs ys : List Layer) :
    add (summary xs) (summary ys) = summary (xs ++ ys) := by
  simp [summary, add]

variable (outside : Layer) (size : Nat → Nat) (order : List Nat) (tree : Tree)

private theorem accumulate (acc : Layer) :
    (visit outside size acc order).run tree =
      (finish outside size (add acc (summary (order.map tree))), order) := by
  induction order generalizing acc with
  | nil => simp [visit, Query.run, summary, add]
  | cons k ks ih => simp [visit, Query.run, ih, summary, add, Nat.add_assoc]

/-- The three answers and the exact observation trace of the fused walk. -/
theorem once : (visit outside size {} order).run tree =
    (separate outside size order tree, order) := by
  simp [accumulate, add, summary, finish, separate]

/-- The lower bound allows adaptive algorithms, even ones that know the
    complete traversal order in advance. An unobserved layer can hide more
    file bytes without changing the path, tags, directory size or link table. -/
theorem required {α : Type} (value : α → Nat) {q : Query α Layer}
    (correct : ∀ t, value (q.run t).1 = (separate outside size order t).project) :
    order ⊆ (q.run tree).2 := by
  intro k member
  by_cases seen : k ∈ (q.run tree).2
  · exact seen
  let before := (separate outside size order tree).project
  let other : Tree := fun i => if i = k then {tree i with files := before + 1} else tree i
  have same : q.run tree = q.run other := by
    apply indistinguishable
    intro i hi
    have ne : i ≠ k := fun eq => seen (eq ▸ hi)
    simp [other, ne]
  have eq : before = (separate outside size order other).project := by
    unfold before
    rw [← correct tree, ← correct other, same]
  have more : before < (separate outside size order other).project := by
    obtain ⟨left, right, rfl⟩ := List.append_of_mem member
    have big : (other k).files = before + 1 := by simp [other]
    simp only [separate, List.map_append, List.map_cons, List.sum_append, List.sum_cons, big]
    omega
  exact False.elim ((Nat.ne_of_lt more) eq)

private theorem cost_mono (cost : Nat → Nat) {xs ys : List Nat} (onceOnly : xs.Nodup)
    (sub : xs ⊆ ys) : (xs.map cost).sum ≤ (ys.map cost).sum := by
  induction xs generalizing ys with
  | nil => simp
  | cons k ks ih =>
    obtain ⟨left, right, rfl⟩ := List.append_of_mem (sub (List.mem_cons_self ..))
    obtain ⟨first, tail⟩ := List.nodup_cons.mp onceOnly
    have bound := ih (ys := left ++ right) tail (by
      intro i member
      have h := sub (List.mem_cons_of_mem k member)
      have ne : i ≠ k := fun eq => first (eq ▸ member)
      simpa [ne] using h)
    simp only [List.map_append, List.map_cons, List.sum_append, List.sum_cons] at bound ⊢
    omega

/-- Least number of complete observations (cost = 1), or least read work for
    any fixed nonnegative per-directory price shared by the algorithms. -/
theorem least (cost : Nat → Nat) (unique : order.Nodup)
    {α : Type} (value : α → Nat) {q : Query α Layer}
    (correct : ∀ t, value (q.run t).1 = (separate outside size order t).project) :
    (((visit outside size {} order).run tree).2.map cost).sum ≤
      ((q.run tree).2.map cost).sum := by
  rw [once]
  exact cost_mono cost unique (required outside size order tree value correct)

/-- Split the old bill into the unavoidable pass and the two overlaps.
    Discovery may have had cheaper, name-only reads. Charge extra work for
    the combined pass, including its bookkeeping, explicitly. -/
theorem saving_iff (full discover recount extra wanted : Nat) :
    full + extra + wanted ≤ discover + full + recount ↔ extra + wanted ≤ discover + recount := by
  omega

/-- A link shared with the outside and two center entries is counted once
    per scope. Summing two independently deduplicated reports including directories would give 26. -/
theorem shared_scopes :
    let outside : Layer := {files := 3, dirs := 2, links := [7]}
    let tree : Tree := fun i => {files := i, dirs := 1, links := [7], tags := [i]}
    (visit outside (fun _ => 8) {} [1, 2]).run tree = (⟨18, 11, [1, 2]⟩, [1, 2]) := by
  decide

end Cleanup.SinglePass
