import AigitFormal.Park.Impact
import AigitFormal.Park.Posterior
import AigitFormal.WarmReuse

/-!
One fixed merge. Every edge denotes a *necessary* prerequisite. The only
reasons for parking are the initial conflicts and these edges. A validation
can report some or all currently violated edges, never a speculative cause.
-/
namespace Park.Routes
open Impact (Forced Closed forced_least)

section Discovery
variable {α : Type} (blocked : α → Prop) (needs : α → α → Prop)

/-- One simultaneous wave. Previously parked edits stay parked. -/
def wave (off : α → Prop) (a : α) := off a ∨ ∃ b, needs a b ∧ off b

def layers : Nat → α → Prop
  | 0 => blocked
  | n + 1 => wave needs (layers n)

theorem layers_mono {m n : Nat} (le : m ≤ n) {a : α} (h : layers blocked needs m a) :
    layers blocked needs n a := by
  induction le with
  | refl => exact h
  | step _ ih => exact Or.inl ih

theorem justified (n : Nat) (a : α) (h : layers blocked needs n a) : Forced blocked needs a := by
  induction n generalizing a with
  | zero => exact .seed h
  | succ n ih =>
    rcases h with parked | ⟨b, edge, prior⟩
    · exact ih a parked
    · exact .step edge (ih b prior)

/-- The first complete layer is the longest *shortest* path to a conflict.
    A single newly reached edit witnesses that no earlier layer sufficed. -/
structure Depth (height : Nat) : Prop where
  complete : Closed blocked needs (layers blocked needs height)
  minimal : ∀ n, Closed blocked needs (layers blocked needs n) → height ≤ n

theorem closed_iff {height : Nat} (h : Depth blocked needs height) (n : Nat) :
    Closed blocked needs (layers blocked needs n) ↔ height ≤ n := by
  refine ⟨h.minimal n, fun le => ?_⟩
  have eq : layers blocked needs n = Forced blocked needs := by
    funext a
    exact propext ⟨justified blocked needs n a, fun ha => layers_mono blocked needs le
      ((forced_least blocked needs).2 _ h.complete a ha)⟩
  rw [eq]
  exact (forced_least blocked needs).1

/-- C starts after d precomputed layers. Each failed check may discover
    only part of a wave. 'failures' excludes the final successful check. -/
inductive Trace : (α → Prop) → Nat → (α → Prop) → Prop where
  | pass {off} (ok : Closed blocked needs off) : Trace off 0 off
  | fail {off next last count}
      (keep : ∀ i, off i → next i)
      (progress : ∃ i, next i ∧ ¬ off i)
      (sound : ∀ i, next i → wave needs off i)
      (rest : Trace next count last) : Trace off (count + 1) last

private theorem trace_facts {start last : α → Prop} {count : Nat}
    (run : Trace blocked needs start count last) (d : Nat)
    (inside : ∀ i, start i → layers blocked needs d i) :
    Closed blocked needs last ∧ ∀ i, last i → layers blocked needs (d + count) i := by
  induction run generalizing d with
  | pass ok => exact ⟨ok, inside⟩
  | @fail off next last k _ _ sound _ ih =>
    rw [show d + (k + 1) = d + 1 + k by omega]
    apply ih (d + 1)
    intro i hi
    rcases sound i hi with old | ⟨b, edge, prior⟩
    · exact Or.inl (inside i old)
    · exact Or.inr ⟨b, edge, inside b prior⟩

/-- Every completed strategy parks exactly A's set, even if it returns
    only one cause per failure. No hypothesis about acyclicity. -/
theorem same_answer {d count : Nat} {last : α → Prop}
    (run : Trace blocked needs (layers blocked needs d) count last) :
    last = Forced blocked needs := by
  obtain ⟨ok, bound⟩ := trace_facts blocked needs run d (fun _ h => h)
  funext i
  exact propext ⟨fun hi => justified blocked needs _ i (bound i hi),
    (forced_least blocked needs).2 _ ok i⟩

theorem minimum_failures {d count height : Nat} {last : α → Prop}
    (depth : Depth blocked needs height)
    (run : Trace blocked needs (layers blocked needs d) count last) : height - d ≤ count := by
  obtain ⟨_, bound⟩ := trace_facts blocked needs run d (fun _ h => h)
  rw [same_answer blocked needs run] at bound
  have eq : layers blocked needs (d + count) = Forced blocked needs := by
    funext i
    exact propext ⟨justified blocked needs _ i, bound i⟩
  have enough := depth.minimal (d + count) (by rw [eq]; exact (forced_least blocked needs).1)
  omega

/-- Returning every exposed cause at each failure attains the lower bound. -/
theorem attainable {height : Nat} (depth : Depth blocked needs height) (d : Nat) :
    Trace blocked needs (layers blocked needs d) (height - d) (Forced blocked needs) := by
  generalize e : height - d = remaining
  induction remaining generalizing d with
  | zero =>
    have done := (closed_iff blocked needs depth d).mpr (by omega)
    have eq : layers blocked needs d = Forced blocked needs :=
      same_answer blocked needs (Trace.pass done)
    rw [← eq]
    exact .pass done
  | succ remaining ih =>
    refine .fail (next := layers blocked needs (d + 1)) (fun _ h => Or.inl h) ?_
      (fun _ h => h) (ih (d + 1) (by omega))
    apply Classical.byContradiction
    intro none
    have done : Closed blocked needs (layers blocked needs d) := by
      refine ⟨fun _ h => layers_mono blocked needs (Nat.zero_le d) h, ?_⟩
      intro a b edge prior
      exact Classical.byContradiction fun absent => none ⟨a, Or.inr ⟨b, edge, prior⟩, absent⟩
    have := depth.minimal d done
    omega

/-- A list covering the remaining forced edits bounds the number of
    failures, even when the diagnostics reveal only one edit per round. -/
theorem maximum_failures {start last : α → Prop} {count : Nat}
    (run : Trace blocked needs start count last) (todo : List α)
    (cover : ∀ i, Forced blocked needs i → ¬ start i → i ∈ todo)
    (sound : ∀ i, start i → Forced blocked needs i) : count ≤ todo.length := by
  induction run generalizing todo with
  | pass => exact Nat.zero_le _
  | @fail off next last k keep progress step _ ih =>
    have nextSound : ∀ i, next i → Forced blocked needs i := by
      intro i hi
      rcases step i hi with old | ⟨b, edge, prior⟩
      · exact sound i old
      · exact .step edge (sound b prior)
    obtain ⟨a, fresh, absent⟩ := progress
    obtain ⟨left, right, rfl⟩ := List.append_of_mem (cover a (nextSound a fresh) absent)
    have rest : k ≤ (left ++ right).length := by
      apply ih _ _ nextSound
      intro i required missing
      have ne : i ≠ a := fun eq => missing (eq ▸ fresh)
      have member := cover i required (fun hi => missing (keep i hi))
      simpa [List.mem_append, ne] using member
    simp only [List.length_append, List.length_cons] at rest ⊢
    omega
end Discovery

section Finite
variable {α : Type} {blocked : α → Prop} {needs : α → α → Prop}

/-- If the initial set is not closed, a full wave consumes at least one
    fresh edit. Induct on the number of remaining edits to get a bound. -/
private theorem eventually_closed (budget d : Nat) (todo : List α) (size : todo.length ≤ budget)
    (cover : ∀ i, Forced blocked needs i → ¬ layers blocked needs d i → i ∈ todo) :
    ∃ n, n ≤ budget ∧ Closed blocked needs (layers blocked needs (d + n)) := by
  induction budget generalizing d todo with
  | zero =>
    refine ⟨0, Nat.le_refl _, fun _ h => layers_mono blocked needs (Nat.zero_le d) h, ?_⟩
    intro a b edge prior
    apply Classical.byContradiction
    intro missing
    have member := cover a (.step edge (justified blocked needs d b prior)) missing
    have := List.length_pos_of_mem member
    omega
  | succ budget ih =>
    by_cases done : Closed blocked needs (layers blocked needs d)
    · exact ⟨0, Nat.zero_le _, done⟩
    have fresh : ∃ i, layers blocked needs (d + 1) i ∧ ¬ layers blocked needs d i := by
      apply Classical.byContradiction
      intro absent
      apply done
      refine ⟨fun _ h => layers_mono blocked needs (Nat.zero_le d) h, ?_⟩
      intro a b edge prior
      exact Classical.byContradiction fun miss => absent ⟨a, Or.inr ⟨b, edge, prior⟩, miss⟩
    obtain ⟨a, new, old⟩ := fresh
    obtain ⟨left, right, rfl⟩ := List.append_of_mem (cover a (justified blocked needs _ _ new) old)
    have next : ∀ i, Forced blocked needs i → ¬ layers blocked needs (d+1) i → i ∈ left ++ right := by
      intro i hi missing
      have ne : i ≠ a := fun eq => missing (eq ▸ new)
      have prior := cover i hi (fun h => missing (Or.inl h))
      simpa [List.mem_append, ne] using prior
    have small : (left ++ right).length ≤ budget := by
      simp only [List.length_append, List.length_cons] at size ⊢
      omega
    obtain ⟨n, le, ok⟩ := ih (d + 1) _ small next
    refine ⟨n + 1, by omega, ?_⟩
    rw [show d + (n + 1) = d + 1 + n by omega]
    exact ok

theorem finite_depth (todo : List α)
    (cover : ∀ i, Forced blocked needs i → ¬ blocked i → i ∈ todo) :
    ∃ h, h ≤ todo.length ∧ Depth blocked needs h := by
  obtain ⟨n, bound, done⟩ := eventually_closed (blocked := blocked) (needs := needs) _ 0 todo
    (Nat.le_refl _) cover
  rw [Nat.zero_add] at done
  have least (k : Nat) (ok : Closed blocked needs (layers blocked needs k)) :
      ∃ h, h ≤ k ∧ Depth blocked needs h := by
    induction k using Nat.strongRecOn with
    | ind k ih =>
      by_cases earlier : ∃ j, j < k ∧ Closed blocked needs (layers blocked needs j)
      · obtain ⟨j, lt, ready⟩ := earlier
        obtain ⟨h, le, depth⟩ := ih j lt ready
        exact ⟨h, by omega, depth⟩
      · exact ⟨k, Nat.le_refl _, ok, fun j hj => Nat.le_of_not_gt fun lt => earlier ⟨j, lt, hj⟩⟩
  obtain ⟨h, le, depth⟩ := least n done
  exact ⟨h, Nat.le_trans le bound, depth⟩
end Finite

/-! Independent edges from each edit to one blocked prerequisite. A reader
    learns exactly one edge bit per query. A flip always changes the minimum
    parked set. Identical keys across agents identify identical facts. -/
section Reads
open Cleanup.Accounting (Query indistinguishable)
open WarmCost (Key)
open WarmReuse (work Covers keepNew kept_cost kept_least kept_covers)

abbrev Reader := Query (Nat → Bool) Bool

def Accurate (jobs : List Nat) (reader : Reader) :=
  ∀ bits i, i ∈ jobs → (reader.run bits).1 i = bits i

theorem required_reads {jobs : List Nat} {reader : Reader} (exactRead : Accurate jobs reader)
    (bits : Nat → Bool) : jobs ⊆ (reader.run bits).2 := by
  intro i hi
  apply Classical.byContradiction
  intro absent
  let other := fun j => if j = i then !bits i else bits j
  have same : reader.run bits = reader.run other := by
    apply indistinguishable
    intro j hj
    have ne : j ≠ i := fun eq => absent (eq ▸ hj)
    simp [other, ne]
  have clash := exactRead bits i hi
  rw [same, exactRead other i hi] at clash
  cases h : bits i <;> simp [other, h] at clash

def readAll (known : Nat → Bool) : List Nat → Reader
  | [] => .done known
  | i :: tail => .read i fun bit => readAll (fun j => if j = i then bit else known j) tail

theorem read_all_spec (jobs : List Nat) (known bits : Nat → Bool) :
    ((readAll known jobs).run bits).2 = jobs ∧
    ∀ i, ((readAll known jobs).run bits).1 i = if i ∈ jobs then bits i else known i := by
  induction jobs generalizing known with
  | nil => simp [readAll, Query.run]
  | cons j tail ih =>
    obtain ⟨trace, result⟩ := ih (fun k => if k = j then bits j else known k)
    simp only [readAll, Query.run, trace, result, List.mem_cons]
    refine ⟨trivial, ?_⟩
    intro i
    by_cases eq : i = j <;> simp [eq]

/-- Full-input keys include the merge version, dependencies and environment.
    Concatenate the demands of all agents. One completed computation per new
    key, no eviction, fixed prices and coalesced simultaneous requests. -/
theorem shared_minimum (price : Key → Nat) (ready jobs : List Key) :
    Covers ready (keepNew ready jobs) jobs ∧
    ((keepNew ready jobs).map price).sum = work price ready jobs ∧
    ∀ actual, Covers ready actual jobs → work price ready jobs ≤ (actual.map price).sum :=
  ⟨kept_covers ready jobs, kept_cost price ready jobs, fun actual => kept_least price ready actual jobs⟩

theorem reuse_iff (price : Key → Nat) (ready jobs : List Key) (overhead : Nat) :
    work price ready jobs + overhead ≤ (jobs.map price).sum ↔
      overhead ≤ (jobs.map price).sum - work price ready jobs := by
  have := kept_least price ready jobs jobs (fun _ member => Or.inr member)
  omega
end Reads
end Park.Routes
