import AigitFormal.Cleanup.Accounting

/-!
One follow round. Each key names a pure observation with all inputs fixed.
Answers encode complete results. No prior answers are available. Queries
may adapt to earlier answers, but one read returns just one key.
-/
namespace FollowCost
open Cleanup.Accounting (Query indistinguishable)

abbrev Answers := Nat → Nat

/-- Fill a table, then answer every request in caller order, including repeats. -/
def gather (requests : List Nat) (table : Answers) : List Nat → Query (List Nat)
  | [] => .done (requests.map table)
  | k :: ks => .read k fun value =>
      gather requests (fun i => if i = k then value else table i) ks

private theorem gather_run (requests keys : List Nat) (table world : Answers)
    (covered : ∀ i ∈ requests, i ∉ keys → table i = world i) :
    (gather requests table keys).run world = (requests.map world, keys) := by
  induction keys generalizing table with
  | nil =>
    have same : requests.map table = requests.map world :=
      List.map_congr_left fun i hi => covered i hi (by simp)
    simp [gather, Query.run, same]
  | cons k ks ih =>
    simp only [gather, Query.run]
    rw [ih]
    intro i hi missing
    split
    · rename_i eq
      rw [eq]
    · rename_i ne
      exact covered i hi (by simp [ne, missing])

theorem shared (requests keys : List Nat) (world : Answers) (cover : requests ⊆ keys) :
    (gather requests (fun _ => 0) keys).run world = (requests.map world, keys) := by
  exact gather_run _ _ _ _ fun _ hi missing => False.elim (missing (cover hi))

/-- Even on the all-equal input, skipping an independent key would let a
    different answer for that key go undetected. -/
theorem required (requests : List Nat) (world : Answers) (q : Query (List Nat))
    (correct : ∀ w, (q.run w).1 = requests.map w) : requests ⊆ (q.run world).2 := by
  intro k hk
  by_cases seen : k ∈ (q.run world).2
  · exact seen
  let other : Answers := fun i => if i = k then world i + 1 else world i
  have same : q.run world = q.run other := by
    apply indistinguishable
    intro i hi
    have ne : i ≠ k := fun eq => seen (eq ▸ hi)
    simp [other, ne]
  have eq : requests.map world = requests.map other := by
    rw [← correct world, ← correct other, same]
  have bad := List.map_inj_left.mp eq k hk
  simp [other] at bad

theorem least (requests keys : List Nat) (world : Answers) (cover : requests ⊆ keys)
    (used : keys ⊆ requests) (unique : keys.Nodup) (q : Query (List Nat))
    (correct : ∀ w, (q.run w).1 = requests.map w) :
    ((gather requests (fun _ => 0) keys).run world).2.length ≤ (q.run world).2.length := by
  rw [shared requests keys world cover]
  exact unique.length_le_of_subset fun _ hi => required requests world q correct (used hi)

/-- At least one request for this tree pair. One read suffices and no
    complete algorithm can answer even one such round without reading it. -/
theorem one_pair (extra key : Nat) (world : Answers) :
    let requests := List.replicate (extra + 1) key
    (gather requests (fun _ => 0) [key]).run world = (requests.map world, [key]) ∧
      ∀ q : Query (List Nat), (∀ w, (q.run w).1 = requests.map w) →
        1 ≤ (q.run world).2.length := by
  intro requests
  have cover : requests ⊆ [key] := by simp [requests, List.subset_def]
  have once := shared requests [key] world cover
  refine ⟨once, fun q correct => ?_⟩
  have bound := least requests [key] world cover (by simp [requests, List.subset_def])
    (by simp) q correct
  rw [once] at bound
  exact bound

theorem reuse_iff {α β : Type} (first second : α → β) :
    (∀ x, (first x, first x) = (first x, second x)) ↔ ∀ x, first x = second x := by
  simp

/-! One path after add -A. Decide whether to force-add, drop, or avoid
    caching the real index stamp because a missing file may reappear. -/
structure Path where
  real : Bool
  tmp : Bool
  head : Bool
  addable : Bool

inductive Edit where
  | keep | forceAdd | drop | recheck
  deriving DecidableEq

def reconcile (p : Path) (realHit tmpHit : Bool) : Edit :=
  if realHit && !tmpHit then
    if p.addable then .forceAdd else .recheck
  else if tmpHit && !p.head && !realHit then .drop
  else .keep

def byIndex (p : Path) (realRule tmpRule : Bool) :=
  reconcile p (p.real && realRule) (p.tmp && tmpRule)

/-- Equal membership needs no rule lookup if both indexes use the same rule. -/
def candidate (p : Path) : Bool :=
  (p.real && !p.tmp) || (p.tmp && !p.real && !p.head)

def filtered (p : Path) (rule : Bool) : Edit :=
  if candidate p && rule then
    if !p.real then .drop else if p.addable then .forceAdd else .recheck
  else .keep

theorem filter_exact (p : Path) (rule : Bool) :
    filtered p rule = byIndex p rule rule := by
  obtain ⟨r, t, h, a⟩ := p
  cases r <;> cases t <;> cases h <;> cases a <;> cases rule <;> decide

/-- Each remaining rule bit can change the answer, including recheck. -/
theorem rule_needed (p : Path) :
    byIndex p true true ≠ byIndex p false false ↔ candidate p = true := by
  obtain ⟨r, t, h, a⟩ := p
  cases r <;> cases t <;> cases h <;> cases a <;> decide

theorem distinct_indexes :
    let p : Path := ⟨true, false, false, true⟩
    byIndex p true true = .forceAdd ∧ reconcile p true true = .keep := by
  decide

theorem distinct_rules :
    let p : Path := ⟨true, true, false, true⟩
    byIndex p false true = .drop ∧ filtered p true = .keep := by
  decide

/-! The incoming tree difference can be shared. The staging check for
    that same path depends on each worktree's own copy. Ordinary, single
    stage entries only. none represents deletion or absence. -/
inductive Action where
  | skip | applyChange | block
  deriving DecidableEq

def check (before after staged : Option Nat) (protectedEntry : Bool) : Action :=
  if staged != before && staged == after then .skip
  else if staged != before || protectedEntry then .block
  else .applyChange

theorem same_trees_different_decisions :
    check (some 1) (some 2) (some 1) false = .applyChange ∧
    check (some 1) (some 2) (some 3) false = .block ∧
    check (some 1) (some 2) (some 1) true = .block := by
  decide

/-! The successful, ordinary follow trace, one OS launch per external
    operation. Other paths (e.g. split index, recovery) have other traces. -/
inductive Op where
  | add | realIgnored | tmpIgnored | extensions | trees | staged | flags
  | checkout | edit | refresh | moveRef
  deriving DecidableEq

def trace : List Op := [.add, .realIgnored, .tmpIgnored, .extensions, .trees,
  .staged, .flags, .checkout, .edit, .refresh, .moveRef]

abbrev Policy := Op → Bool

/-- Count a launch for each operation not handled in process. -/
def launches (inside : Policy) (ops : List Op) := (ops.filter (fun op => !inside op)).length

/-- One transition includes all observable outcomes, including errors,
    effects on disk and the information left for recovery. -/
theorem replay {State : Type} (external localStep : State → Op → State)
    (inside : Policy) (parity : ∀ s op, inside op = true → localStep s op = external s op)
    (ops : List Op) (start : State) :
    ops.foldl (fun s op => if inside op then localStep s op else external s op) start =
      ops.foldl external start := by
  induction ops generalizing start with
  | nil => rfl
  | cons op ops ih =>
    simp only [List.foldl_cons, ih]
    split
    · rename_i h
      rw [parity start op h]
    · rfl

theorem least_launches (allowed used : Policy) (ok : ∀ op, used op = true → allowed op = true)
    (ops : List Op) : launches allowed ops ≤ launches used ops := by
  induction ops with
  | nil => exact Nat.le_refl _
  | cons op ops ih =>
    have h := ok op
    unfold launches at ih ⊢
    cases a : allowed op <;> cases b : used op <;> simp [a, b] at h ⊢ <;> omega

def readOnly : Policy
  | .trees | .extensions | .staged | .flags | .realIgnored | .tmpIgnored => true
  | _ => false

def indexAndTrees : Policy
  | .extensions | .staged | .flags | .trees => true
  | _ => false

/-- With these five effects still separate, the floor is attained by
    implementing all six reads locally on this trace. -/
theorem read_floor (used : Policy) (ok : ∀ op, used op = true → readOnly op = true)
    (n : Nat) : n * 5 ≤ n * launches used trace := by
  apply Nat.mul_le_mul_left
  exact least_launches readOnly used ok trace

/-- One per distinct external tree query, plus all remaining per-directory
    launches. The cached answer still feeds the staging check in each worktree. -/
def grouped (n distinct : Nat) := n * launches (fun op => op == .trees) trace + distinct

theorem comparison (n : Nat) :
    n * launches (fun _ => false) trace = n * 11 ∧
    grouped n 1 = n * 10 + 1 ∧
    n * launches indexAndTrees trace = n * 7 ∧
    n * launches readOnly trace = n * 5 := by
  exact ⟨rfl, rfl, rfl, rfl⟩

theorem sample :
    26 * launches (fun _ => false) trace = 286 ∧ grouped 26 1 = 261 ∧
    26 * launches indexAndTrees trace = 182 ∧ 26 * launches readOnly trace = 130 := by
  decide

/-- Price each step independently. Extra includes checking eligibility,
    cache management and any retries. All prices are in the same CPU units. -/
def cpu (external localCost : Op → Nat) (inside : Policy) (ops : List Op) :=
  (ops.map fun op => if inside op then localCost op else external op).sum

theorem cpu_saving (external localCost : Op → Nat) (inside : Policy) (ops : List Op)
    (extra wanted : Nat) :
    cpu external localCost inside ops + extra + wanted ≤ (ops.map external).sum ↔
    ((ops.filter inside).map localCost).sum + extra + wanted ≤
      ((ops.filter inside).map external).sum := by
  have balance : cpu external localCost inside ops + ((ops.filter inside).map external).sum =
      (ops.map external).sum + ((ops.filter inside).map localCost).sum := by
    induction ops with
    | nil => rfl
    | cons op ops ih =>
      unfold cpu at ih ⊢
      cases h : inside op <;> simp [h] <;> omega
  omega

theorem fewer_launches_can_cost_more :
    launches readOnly trace < launches (fun _ => false) trace ∧
    cpu (fun _ => 1) (fun _ => 2) readOnly trace >
      cpu (fun _ => 1) (fun _ => 2) (fun _ => false) trace := by
  decide

end FollowCost
